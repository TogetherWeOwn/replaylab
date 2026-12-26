use super::super::{
    ffi::*,
    host::{GPU, Host, SCENE},
};
use super::{
    atmosphere::{self, Fog, Volume, field},
    geometry::transform,
    ledger::{Inventory, SNOW},
    resources::{Resources, wait_resident},
    store,
};
use anyhow::{Context, Result, ensure};
use serde_json::Value;
use std::array::from_fn;
use std::collections::BTreeMap;

pub(super) fn signal(host: &Host, key: I) -> Result<P> {
    let mut slot = 0usize;
    let addr = out(&mut slot);
    ensure!(
        core_call!(host, SCENE, 53, P, P=>addr,I=>key) == addr && slot != 0,
        "Missing fallback texture"
    );
    Ok(slot)
}

fn allow(host: &Host, obj: P) -> Result<()> {
    let flags = read::<u64>(obj + 0x98);
    if flags & (1 << 60) != 0 {
        store(obj + 0x98, flags & !(1 << 60));
        core_call!(host,SCENE,141,(),P=>obj);
    }
    Ok(())
}

enum Fixture {
    Sky,
    Probe([P; 5]),
    Reflection([P; 2]),
}
pub(super) struct Environment {
    resources: Resources,
    fixtures: Vec<(P, Fixture)>,
    pub bindings: BTreeMap<&'static str, P>,
    pub snow: Option<P>,
    pub fog: Option<Fog>,
    pub levels: u8,
}

impl Environment {
    pub fn load(host: &'static Host, rows: &[Value], files: &Inventory) -> Result<Self> {
        let mut env = Self {
            resources: Resources::new(host),
            fixtures: vec![],
            bindings: BTreeMap::new(),
            snow: None,
            fog: None,
            levels: 0,
        };
        env.bind("BRDFLookup", "textures/dev/brdf_lut.vtex")?;
        env.bind("BlueNoise", "textures/dev/blue_noise_256.vtex")?;
        let mut skies = rows.iter().filter(|v| v["classname"] == "env_sky");
        let sky = skies.next().context("No active sky")?;
        let volumes = rows
            .iter()
            .filter(|v| v["classname"] == "env_combined_light_probe_volume")
            .collect::<Vec<_>>();
        let cubes = rows
            .iter()
            .filter(|v| v.get("cubemaptexture").is_some())
            .collect::<Vec<_>>();
        ensure!(
            skies.next().is_none() && !volumes.is_empty() && !cubes.is_empty(),
            "Unsupported map environment"
        );
        for key in [
            "lightprobetexture",
            "lightprobetexture_dlshd",
            "cubemaptexture",
        ] {
            let group = if key == "cubemaptexture" {
                &cubes
            } else {
                &volumes
            };
            let path = volumes[0][key].as_str().context("No probe atlas")?;
            ensure!(group.iter().all(|v| v[key] == path), "Mixed probe atlases");
            env.bind(key, path)?;
        }
        let name = sky["skyname"].as_str().context("Invalid sky name")?;
        if atmosphere::winter(name) {
            let snow = ptr(env.bind("Snow", SNOW)?);
            let label = scene_call!(host, snow, "material", 0, S);
            ensure!(cstring(label as P)? == SNOW, "Unexpected snow material");
            env.snow = Some(snow);
        }
        let textures = files
            .files
            .get(&format!("{name}_c"))
            .into_iter()
            .flat_map(|f| f.references.iter())
            .filter(|k| files.files.contains_key(*k))
            .cloned();
        if let Some(fog) = Fog::from_entities(rows, sky, textures)? {
            let cube = env.bind("CubeMapFogTexture", &fog.texture)?;
            let info = texture_info(host, cube)?;
            let [w, h, d] = read::<[u16; 3]>(info);
            let levels = byte(info + 6);
            ensure!(
                w == h
                    && d == 1
                    && levels > 0
                    && u32::from(levels) <= u16::BITS - w.leading_zeros(),
                "Invalid sky texture layout"
            );
            env.fog = Some(fog);
            env.levels = levels;
        }
        let b = env.bind("sky", name)?;
        let tr = transform(field(sky, "origin")?, field(sky, "angles")?, 1.)?;
        let brightness: f32 = field(sky, "brightnessscale")?;
        let obj = core_call!(host,SCENE,39,P,P=>b,P=>host.get("sw")?);
        ensure!(obj != 0, "No sky object");
        env.fixtures.push((obj, Fixture::Sky));
        store(obj + 0x30, tr);
        store(obj + 0x108, [1., 1., 1., brightness]);
        allow(host, obj)?;
        for v in volumes {
            env.probe(v)?;
        }
        for v in cubes {
            env.reflection(v)?;
        }
        if let Some(&cube) = env.bindings.get("CubeMapFogTexture") {
            wait_resident(host, [cube])?;
        }
        Ok(env)
    }

    fn bind(&mut self, key: &'static str, path: &str) -> Result<P> {
        let h = self.resources.open(path)?;
        self.bindings.insert(key, h);
        Ok(h)
    }

    fn probe(&mut self, row: &Value) -> Result<()> {
        let host = self.resources.host;
        let v = Volume::new(row)?;
        let atlas = self.bindings["lightprobetexture"];
        let empty = signal(host, 6)?;
        let textures = [
            atlas,
            empty,
            empty,
            signal(host, 22)?,
            self.bindings["lightprobetexture_dlshd"],
        ];
        let dims = read::<[u16; 3]>(texture_info(host, atlas)?).map(i32::from);
        let mut size = [0i32; 3];
        let mut offsets = [0i32; 3];
        let factor = [1, 1, 6];
        for (i, key) in ["x", "y", "z"].into_iter().enumerate() {
            size[i] = field(row, &format!("light_probe_size_{key}"))?;
            offsets[i] = field(row, &format!("light_probe_atlas_{key}"))?;
            ensure!(
                size[i] > 0 && offsets[i] >= 0 && size[i] <= dims[i] / factor[i] - offsets[i],
                "Volume outside atlas"
            );
        }
        let uv = v.uv()?;
        let alpha = dims.map(|n| 0.5 / n as f32);
        let scale =
            |a: [I; 3]| -> [f32; 3] { from_fn(|i| (a[i] * factor[i]) as f32 / dims[i] as f32) };
        let mut ids = [0u32; 5];
        for (id, t) in ids.iter_mut().zip(textures) {
            *id = core_call!(host,GPU,204,u32,P=>t,I=>0,I=>3);
        }
        let obj = core_call!(host,SCENE,40,P,P=>host.get("sw")?);
        ensure!(obj != 0, "No probe object");
        self.fixtures.push((obj, Fixture::Probe(read(obj + 0x128))));
        store(obj + 0x30, v.raw);
        store(obj + 0xf0, v.bounds());
        store(obj + 0x108, v.fade);
        store(obj + 0x114, v.handshake);
        store(obj + 0x118, v.indoor);
        store(obj + 0x11c, 0u8);
        core_call!(host,SCENE,28,(),P=>obj,P=>at(&v.min),P=>at(&v.max));
        store(obj + 0x150, uv);
        store(obj + 0x180, alpha);
        store(obj + 0x18c, 1u32);
        store(
            obj + 0x190,
            [1. - alpha[0], 1. - alpha[1], 1. / 6. - alpha[2]],
        );
        store(obj + 0x19c, ids[0]);
        store(obj + 0x1a0, [1f32; 4]);
        store(obj + 0x1b0, scale(size));
        store(obj + 0x1bc, ids[4]);
        store(obj + 0x1c0, scale(offsets));
        store(obj + 0x1cc, ids[1]);
        store(obj + 0x1d0, [0.5f32; 2]);
        store(obj + 0x1d8, [ids[2], ids[3]]);
        store(obj + 0x1e0, size);
        store(obj + 0x128, textures);
        allow(host, obj)?;
        core_call!(host,SCENE,44,(),P=>obj);
        Ok(())
    }

    fn reflection(&mut self, row: &Value) -> Result<()> {
        let host = self.resources.host;
        let v = Volume::new(row)?;
        let lut = self.bindings["cubemaptexture"];
        let light = v.lighting(coefficients(host, lut, v.index)?)?;
        let radius = v.radius();
        let mut desc = [0u8; 0x120];
        write(&mut desc, 0, 5i32);
        write(&mut desc, 4, [1f32; 6]);
        write(&mut desc, 0x1c, radius);
        write(&mut desc, 0x38, [u32::MAX, 0xff010000]);
        write(&mut desc, 0x98, field::<[f32; 3]>(row, "origin")?);
        write(&mut desc, 0xd4, v.min);
        write(&mut desc, 0xe0, v.max);
        let obj = core_call!(host,SCENE,38,P,P=>at(&desc),P=>host.get("sw")?);
        ensure!(obj != 0, "No environment map");
        self.fixtures
            .push((obj, Fixture::Reflection(read(obj + 0x290))));
        store(obj + 0x30, v.raw);
        store(obj + 0x2a0, 1i32);
        store(obj + 0x2a4, radius);
        store(obj + 0x2a8, v.bounds());
        store(obj + 0x2c0, [1f32; 3]);
        store(obj + 0x2cc, v.handshake);
        store(obj + 0x2d0, v.index);
        store(obj + 0x2d4, v.indoor);
        let get = |key: &str, f: f32| -> Result<f32> {
            Ok(row
                .get(key)
                .map(|_| field(row, key))
                .transpose()?
                .unwrap_or(f))
        };
        store(obj + 0x2d8, get("edge_fade_dist", 0.)?);
        store(obj + 0x2dc, v.fade);
        store(obj + 0x2e8, get("diffuse_scale", 1.)?);
        let mut bits = u8::from(field::<[f64; 3]>(row, "angles")? != [0.; 3]);
        for (bit, key) in [
            (2, "default_env_map"),
            (4, "default_spec_env_map"),
            (8, "render_depth_map"),
        ] {
            if row[key] == true || row[key] == 1 {
                bits |= bit;
            }
        }
        store(obj + 0x2ec, bits);
        store(obj + 0x2f0, light);
        store(obj + 0x290, [lut, signal(host, 6)?]);
        allow(host, obj)?;
        if bits & 6 != 0 {
            core_call!(host,SCENE,29,(),P=>obj);
        } else {
            core_call!(host,SCENE,28,(),P=>obj,P=>at(&v.min),P=>at(&v.max));
        }
        core_call!(host,SCENE,45,(),P=>obj);
        Ok(())
    }
    pub fn close(&mut self) -> Result<()> {
        let host = self.resources.host;
        while let Some((obj, kind)) = self.fixtures.pop() {
            match kind {
                Fixture::Probe(handles) => store(obj + 0x128, handles),
                Fixture::Reflection(handles) => store(obj + 0x290, handles),
                Fixture::Sky => {}
            }
            core_call!(host,SCENE,16,(),P=>obj);
        }
        self.resources.close()
    }
}
impl Drop for Environment {
    fn drop(&mut self) {
        let _ = self.close();
    }
}

fn texture_info(host: &Host, binding: P) -> Result<P> {
    let info = core_call!(host,GPU,90,P,P=>binding);
    ensure!(info != 0, "Missing texture information");
    Ok(info)
}

fn coefficients(host: &Host, lut: P, index: i32) -> Result<[f32; 27]> {
    let info = texture_info(host, lut)?;
    let depth = read::<u16>(info + 4);
    ensure!(
        (0..i32::from(depth)).contains(&index) && read::<u32>(info + 0x60) == 27 * u32::from(depth),
        "Cubemap coefficients"
    );
    #[repr(C)]
    struct Harmonics {
        count: I,
        data: P,
        capacity: I,
        storage: u32,
    }
    let mut coeff = [0f32; 27];
    let mut sh = Harmonics {
        count: 0,
        data: out(&mut coeff),
        capacity: 27,
        storage: 0x80000000,
    };
    ensure!(
        core_call!(host,GPU,94,B,P=>lut,I=>index,P=>out(&mut sh))
            && sh.count == 27
            && sh.data == at(&coeff),
        "Invalid cubemap"
    );
    Ok(coeff)
}
