use super::super::{
    ffi::*,
    host::{GPU, Host, instance},
};
use super::{
    ledger::{CHANNELS, FOG, LIGHT, NPR},
    resources::{Resources, wait_resident},
    store,
};
use anyhow::{Context, Result, ensure};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

pub(super) const FORWARD_ONLY: u32 = 1 << 20;
pub(super) const LEGACY_BLACK: u32 = 1 << 21;
pub(super) const EXCLUDE_SNOW: u32 = 1 << 26;

pub(super) const fn token(name: &str) -> u32 {
    let s = name.as_bytes();
    let mut h = (s.len() as u32) ^ 0x31415926;
    let mut word = 0u32;
    let mut i = 0;
    while i < s.len() {
        let c = s[i];
        assert!(c.is_ascii());
        word |= (c.to_ascii_lowercase() as u32) << (8 * (i % 4));
        i += 1;
        if i % 4 == 0 {
            let a = word.wrapping_mul(0x5bd1e995);
            h = h.wrapping_mul(0x5bd1e995) ^ (a ^ (a >> 24)).wrapping_mul(0x5bd1e995);
            word = 0;
        }
    }
    if i % 4 != 0 {
        h = (h ^ word).wrapping_mul(0x5bd1e995);
    }
    h = (h ^ (h >> 13)).wrapping_mul(0x5bd1e995);
    h ^ (h >> 15)
}

static FAILED: AtomicBool = AtomicBool::new(false);
static FORWARD: AtomicBool = AtomicBool::new(false);
static BLACK: AtomicBool = AtomicBool::new(false);

fn classify(material: P, mut flags: u32) -> Result<u32> {
    let host = instance();
    ensure!(flags & LEGACY_BLACK == 0, "Backdrop flag already in use");
    let name = scene_call!(host, material, "material", 0, S);
    if cstring(name as P)? == "materials/dev/black_cheap.vmat" {
        BLACK.store(true, Relaxed);
        return Ok(flags | LEGACY_BLACK);
    }
    for (attr, bit) in [
        (token("NoSnowOcclusion"), EXCLUDE_SNOW),
        (token("ForwardLayerOnly"), FORWARD_ONLY),
    ] {
        let mut value = false;
        if scene_call!(host,material,"material",9,B,P=>out(&mut value),u32=>attr) && value {
            flags |= bit;
            if bit == FORWARD_ONLY {
                FORWARD.store(true, Relaxed);
            }
        }
    }
    Ok(flags)
}

unsafe extern "system" fn draw_flags(material: P, flags: u32) -> u32 {
    if FAILED.load(Relaxed) {
        return flags;
    }
    match std::panic::catch_unwind(|| classify(material, flags)) {
        Ok(Ok(new)) => new,
        _ => {
            FAILED.store(true, Relaxed);
            flags
        }
    }
}
pub(super) fn observe_materials(host: &Host) -> Result<()> {
    core_call!(host,"MeshSystem001",37,(),P=>draw_flags as *const () as P);
    Ok(())
}
pub(super) fn verify() -> Result<()> {
    ensure!(!FAILED.load(Relaxed), "Material classification failed");
    ensure!(FORWARD.load(Relaxed), "No forward materials classified");
    Ok(())
}
pub(super) fn black() -> bool {
    BLACK.load(Relaxed)
}

struct Slots {
    address: P,
    count: usize,
    link: P,
    seen: BTreeSet<P>,
}
impl Slots {
    fn new(base: P) -> Result<Self> {
        ensure!(
            base != 0 && base.is_multiple_of(8),
            "No material attributes"
        );
        Ok(Self {
            address: base,
            count: 8,
            link: base + 0xa8,
            seen: BTreeSet::from([base]),
        })
    }

    fn next_page(&mut self, alloc: Option<P>) -> Result<bool> {
        let mut node = ptr(self.link);
        if node == 0 {
            let Some(alloc) = alloc else { return Ok(false) };
            node = call!(alloc,P,P=>0x60);
            ensure!(
                node != 0 && node.is_multiple_of(16),
                "No view attribute allocation"
            );
            store(node, [0u8; 0x60]);
            store(self.link, node);
        }
        ensure!(
            node.is_multiple_of(16) && self.seen.insert(node) && self.seen.len() <= 10,
            "Invalid attribute chain"
        );
        self.address = node + 16;
        self.count = 4;
        self.link = node;
        Ok(true)
    }
    fn slots(&self) -> impl Iterator<Item = (P, P)> + '_ {
        (0..self.count).map(|i| (self.address + i * 4, self.address + 4 * self.count + 16 * i))
    }
}

const WEIGHT: u32 = token("g_flNPRPrimaryLightCameraWeight");
const DIR: u32 = token("g_vNPRPrimaryLightDirection");
struct Style {
    vectors: Vec<(u32, [f32; 4])>,
    flags: Vec<(u32, u32)>,
    weight: f64,
}
impl Style {
    fn read(base: P) -> Result<Self> {
        let mut vectors = vec![];
        let mut flags = vec![];
        let mut pages = Slots::new(base)?;
        let mut seen = BTreeSet::new();
        loop {
            for (p, q) in pages.slots() {
                let key = read::<u32>(p);
                if key != 0 {
                    let v = read::<[f32; 4]>(q);
                    ensure!(
                        seen.insert(key) && v.iter().all(|n| n.is_finite()),
                        "Invalid actor lighting vector"
                    );
                    vectors.push((key, v));
                }
            }
            if !pages.next_page(None)? {
                break;
            }
        }
        let weight = vectors
            .iter()
            .find(|(k, _)| *k == WEIGHT)
            .context("Missing light direction weight")?
            .1[0];
        ensure!(
            (0.0..=1.0).contains(&weight) && seen.contains(&token("g_vNPRExposureTargets")),
            "Incomplete actor lighting material"
        );
        ensure!(ptr(base + 0x178) == 0, "Unsupported actor lighting flags");
        seen.clear();
        for i in 0..12 {
            let key = read::<u32>(base + 0x110 + i * 4);
            if key != 0 {
                ensure!(seen.insert(key), "Repeated actor lighting flag");
                flags.push((key, read::<u32>(base + 0x140 + i * 4)));
            }
        }
        ensure!(
            [
                "g_bNPRBounceDiffuse",
                "g_bNPRExposureControl",
                "g_bNPRRimLighting"
            ]
            .iter()
            .all(|name| seen.contains(&token(name))),
            "Incomplete actor flags"
        );
        Ok(Self {
            vectors,
            flags,
            weight: weight as f64,
        })
    }
    fn apply(&self, base: P, yaw: f64, alloc: P) -> Result<()> {
        let (s, c) = yaw.to_radians().sin_cos();
        let k = self.weight;
        let len = k.hypot(1. - k);
        let sun = [-c * k / len, -s * k / len, (1. - k) / len, 0.].map(|x| x as f32);
        let mut vectors = self.vectors.clone();
        if let Some((_, v)) = vectors.iter_mut().find(|(k, _)| *k == DIR) {
            *v = sun;
        } else {
            vectors.push((DIR, sun));
        }
        let mut pages = Slots::new(base)?;
        let mut values = vectors.into_iter().peekable();
        while values.peek().is_some() {
            for (p, q) in pages.slots() {
                if read::<u32>(p) == 0
                    && let Some((key, value)) = values.next()
                {
                    store(p, key);
                    store(q, value);
                }
            }
            if values.peek().is_some() {
                pages.next_page(Some(alloc))?;
            }
        }
        for &(name, val) in &self.flags {
            let i = (0..12)
                .find(|i| {
                    let tag = read::<u32>(base + 0x110 + i * 4);
                    tag == 0 || tag == name
                })
                .context("No actor flag slot")?;
            store(base + 0x110 + i * 4, name);
            store(base + 0x140 + i * 4, val);
        }
        Ok(())
    }
}

fn baked(level: P, textures: &[(&str, P)]) -> Result<P> {
    let data = level + 0x150;
    let count = int(data + 8);
    ensure!(
        byte(data) == 1 && (3..=8).contains(&count) && int(data + 0x50) == count,
        "Missing or invalid world lightmap table"
    );
    let channels = (0..count as usize)
        .map(|i| (read::<u32>(data + 0x54 + i * 4), ptr(data + 0x10 + i * 8)))
        .collect::<BTreeMap<_, _>>();
    ensure!(
        channels.len() == count as usize
            && textures
                .iter()
                .all(|(k, v)| *v != 0 && channels.get(&token(k)) == Some(v)),
        "World lightmap disagrees with mounted textures"
    );
    let buf = ptr(data + 0x78);
    ensure!(buf != 0, "No baked lighting constants");
    Ok(buf)
}

pub(super) struct Lighting {
    resources: Resources,
    style: Style,
    pub channels: [(&'static str, P); 3],
    pub baked: P,
    pub shader: P,
    pub fog: P,
    buffers: Vec<P>,
}
impl Lighting {
    pub fn new(host: &'static Host) -> Result<Self> {
        let mut res = Resources::new(host);
        let mut channels = CHANNELS.map(|key| (key, 0usize));
        for (key, t) in &mut channels {
            *t = res.open(&format!("maps/dl_midtown/lightmaps/{key}.vtex"))?;
        }
        let baked = baked(host.get("level")?, &channels)?;
        let mut material = |key: &str| -> Result<P> {
            let obj = ptr(res.open(key)?);
            ensure!(
                cstring(scene_call!(host, obj, "material", 0, S) as P)? == key,
                "Unexpected material"
            );
            Ok(obj)
        };
        let style = Style::read(scene_call!(host, material(NPR)?, "material", 7, P))?;
        let mut compute = |name: &str, mut mode: u32| -> Result<P> {
            let shader = scene_call!(host,material(name)?,"material",5,P,P=>out(&mut mode));
            ensure!(shader != 0, "No compute shader for {name}");
            Ok(shader)
        };
        let shader = compute(LIGHT, token("Deferred"))?;
        let fog = compute(FOG, 0)?;
        Ok(Self {
            resources: res,
            style,
            channels,
            baked,
            shader,
            fog,
            buffers: vec![],
        })
    }
    pub fn ready(&self) -> Result<()> {
        wait_resident(self.resources.host, self.channels.map(|(_, v)| v))
    }
    pub fn project(&self, target: P, yaw: f64) -> Result<()> {
        self.style.apply(
            target,
            yaw,
            self.resources
                .host
                .module("tier0")?
                .symbol(c"MemAlloc_AllocFunc")?,
        )
    }
    pub fn constant(&mut self, settings: &[f32; 1216]) -> Result<P> {
        let cb = core_call!(self.resources.host,GPU,67,P,I=>0,I=>size_of_val(settings) as I,P=>at(settings),S=>c"ReplayLab".as_ptr());
        ensure!(cb != 0, "No constant settings");
        self.buffers.push(cb);
        Ok(cb)
    }
    pub fn close(&mut self) -> Result<()> {
        while let Some(cb) = self.buffers.pop() {
            core_call!(self.resources.host,GPU,69,(),P=>cb);
        }
        self.resources.close()
    }
}
impl Drop for Lighting {
    fn drop(&mut self) {
        let _ = self.close();
    }
}

pub(super) fn settings(
    option: &str,
    surface: P,
    textures: &[(&str, P)],
    constants: Option<P>,
) -> [u8; 0x3a0] {
    let mut data = [0u8; 0x3a0];
    for i in 0..8 {
        write(&mut data, 0x1a8 + i * 16, -1i32);
    }
    for i in 0..4 {
        write(&mut data, 0x2a8 + i * 24, [u64::MAX; 2]);
    }
    write(&mut data, 0x390, 1i32);
    let key = token(option);
    let mut variant = (u64::from(key) << 32) | 1;
    variant = (variant ^ (variant >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
    variant = (variant ^ (variant >> 27)).wrapping_mul(0x94d049bb133111eb);
    write(&mut data, 0x388, variant ^ (variant >> 31));
    write(&mut data, 0x110, key);
    write(&mut data, 0x140, 1u32);
    write(&mut data, 0x180, 0xfbb845f0u32);
    write(&mut data, 0x1a0, surface);
    for (i, &(name, ptr)) in textures.iter().enumerate() {
        write(&mut data, 0x184 + i * 4, token(name));
        write(&mut data, 0x1b0 + i * 16, ptr);
    }
    if let Some(buf) = constants {
        write(&mut data, 0x230, token("BakedLightingConstantBuffer_t"));
        write(&mut data, 0x240, buf);
    }
    data
}
