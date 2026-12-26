use super::camera::{Matrix, dot, inverse};
use super::geometry::transform;
use anyhow::{Context, Result, ensure};
use serde::de::DeserializeOwned;
use serde_json::Value;
use std::array::from_fn;
use std::collections::BTreeMap;

pub(super) fn metadata(data: &str) -> Result<Vec<Value>> {
    let mut entities = Vec::new();
    let mut fields = BTreeMap::new();
    let mut active = false;
    for line in data
        .trim_start_matches('\u{feff}')
        .lines()
        .chain(["====0===="])
    {
        let line = line.trim();
        if let Some(id) = line
            .strip_prefix("====")
            .and_then(|s| s.strip_suffix("===="))
            && !id.is_empty()
            && id.bytes().all(|n| n.is_ascii_digit())
        {
            if active
                && fields.get("StartDisabled") == Some(&"false")
                && matches!(
                    fields.get("classname").copied(),
                    Some(
                        "\"env_sky\""
                            | "\"env_combined_light_probe_volume\""
                            | "\"env_cubemap_box\""
                            | "\"env_cubemap_fog\""
                    )
                )
            {
                let mut row = serde_json::Map::new();
                for (&k, &v) in &fields {
                    if matches!(
                        k,
                        "brightnessscale"
                            | "tint_color"
                            | "skyname"
                            | "targetname"
                            | "array_index"
                            | "edge_fade_dists"
                            | "handshake"
                            | "classname"
                            | "origin"
                            | "angles"
                            | "box_mins"
                            | "box_maxs"
                            | "lightprobetexture"
                            | "lightprobetexture_dlshd"
                            | "cubemaptexture"
                            | "indoor_outdoor_level"
                            | "diffuse_scale"
                            | "default_env_map"
                            | "default_spec_env_map"
                            | "edge_fade_dist"
                            | "render_depth_map"
                            | "cubemapfogsource"
                            | "cubemapfogskyentity"
                            | "cubemapfogheightexponent"
                            | "cubemapfogheightstart"
                            | "cubemapfogheightwidth"
                            | "cubemapfogfalloffexponent"
                            | "cubemapfogenddistance"
                            | "cubemapfogstartdistance"
                            | "cubemapfoglodbiase"
                    ) || k.starts_with("light_probe_size_")
                        || k.starts_with("light_probe_atlas_")
                    {
                        let value =
                            serde_json::from_str(v.strip_prefix("resource_name:").unwrap_or(v))
                                .with_context(|| format!("Invalid environment value {k}"))?;
                        row.insert(k.to_ascii_lowercase(), value);
                    }
                }
                entities.push(Value::Object(row));
            }
            active = true;
            fields.clear();
        } else if let Some((key, value)) = line.split_once(char::is_whitespace) {
            fields.insert(key, value.trim());
        }
    }
    Ok(entities)
}

pub(super) fn field<T: DeserializeOwned>(row: &Value, key: &str) -> Result<T> {
    serde_json::from_value(row[key].clone()).with_context(|| format!("Missing or invalid {key}"))
}

pub(super) fn winter(sky: &str) -> bool {
    sky.strip_prefix("materials/skybox/dl_midtown_winter_")
        .and_then(|s| s.strip_suffix(".vmat"))
        .is_some_and(|s| !s.is_empty() && s.bytes().all(|c| c.is_ascii_digit()))
}

pub(super) struct Fog {
    pub texture: String,
    start: f64,
    end: f64,
    falloff: f64,
    height: f64,
    width: f64,
    exponent: f64,
    bias: f64,
}

impl Fog {
    pub fn from_entities(
        rows: &[Value],
        sky: &Value,
        textures: impl IntoIterator<Item = String>,
    ) -> Result<Option<Self>> {
        let mut fog = rows.iter().filter(|v| v["classname"] == "env_cubemap_fog");
        let Some(e) = fog.next() else { return Ok(None) };
        ensure!(fog.next().is_none(), "Multiple active fog controllers");
        ensure!(
            e["cubemapfogsource"] == "1"
                && e["cubemapfogskyentity"]
                    .as_str()
                    .is_some_and(|s| !s.is_empty())
                && e["cubemapfogskyentity"] == sky["targetname"]
                && field::<[f64; 3]>(e, "angles")? == [0.; 3]
                && field::<[f64; 3]>(sky, "angles")? == [0.; 3]
                && field::<[f64; 3]>(sky, "tint_color")? == [255.; 3]
                && field::<f64>(sky, "brightnessscale")? == 1.,
            "Unsupported cubemap fog source"
        );
        let mut choices = textures.into_iter().filter(|s| s.ends_with(".vtex_c"));
        let tex = choices.next().context("Missing verified sky texture")?;
        ensure!(choices.next().is_none(), "Ambiguous sky texture");
        let params = Self {
            texture: tex[..tex.len() - 2].to_owned(),
            start: field(e, "cubemapfogstartdistance")?,
            end: field(e, "cubemapfogenddistance")?,
            falloff: field(e, "cubemapfogfalloffexponent")?,
            height: field(e, "cubemapfogheightstart")?,
            width: field(e, "cubemapfogheightwidth")?,
            exponent: field(e, "cubemapfogheightexponent")?,
            bias: field(e, "cubemapfoglodbiase")?,
        };
        ensure!(
            params.start >= 0.
                && params.start < params.end
                && params.width > 0.
                && params.exponent > 0.
                && params.falloff > 0.,
            "Invalid cubemap fog settings"
        );
        Ok(Some(params))
    }
}

pub(super) fn view_constants(fog: Option<&Fog>, levels: u8) -> Result<[f32; 1216]> {
    let mut v = [0f32; 1216];
    v[56..58].fill(1.);
    v[64..66].copy_from_slice(&[1e30, -1e30]);
    if let Some(f) = fog {
        ensure!(levels > 0, "Missing sky mip levels");
        let span = f.end - f.start;
        v[72..76]
            .copy_from_slice(&[-f.start / span, 1. / span, f.bias, f.falloff].map(|n| n as f32));
        v[76..80].copy_from_slice(
            &[
                -f.height / f.width,
                1. / f.width,
                f.exponent,
                f64::from(levels - 1),
            ]
            .map(|n| n as f32),
        );
        v[96..98].copy_from_slice(&[(f.start * f.start) as f32, f.height as f32]);
        v[100..104].fill(1.);
    } else {
        v[72..76].copy_from_slice(&[1., 0., 0., 1.]);
        v[76..80].copy_from_slice(&[1., 0., 1., 0.]);
        v[96..98].fill(1e30);
    }
    for i in 0..4 {
        v[80 + i * 5] = 1.;
    }
    v[104..112].fill(1.);
    ensure!(
        v.iter().all(|x| x.is_finite()),
        "Invalid lighting constants"
    );
    v[171] = f32::from_bits(1);
    Ok(v)
}

pub(super) struct Volume {
    pub raw: [f32; 12],
    matrix: Matrix,
    lo: [f64; 3],
    hi: [f64; 3],
    pub fade: [f32; 3],
    pub min: [f32; 3],
    pub max: [f32; 3],
    pub index: i32,
    pub handshake: u32,
    pub indoor: i32,
}
impl Volume {
    pub fn new(e: &Value) -> Result<Self> {
        let raw = transform(field(e, "origin")?, field(e, "angles")?, 1.)?;
        let mut m = [[0.; 4]; 4];
        for i in 0..3 {
            m[i] = from_fn(|j| f64::from(raw[i * 4 + j]));
        }
        m[3][3] = 1.;
        let fade: [f64; 3] = field(e, "edge_fade_dists")?;
        let low: [f64; 3] = field(e, "box_mins")?;
        let high: [f64; 3] = field(e, "box_maxs")?;
        let lo = from_fn(|i| low[i] - fade[i]);
        let hi = from_fn(|i| high[i] + fade[i]);
        ensure!((0..3).all(|i| lo[i] < hi[i]), "Invalid probe bounds");
        let center: [f64; 4] = from_fn(|i| if i == 3 { 1. } else { (lo[i] + hi[i]) * 0.5 });
        let radius: [f64; 4] = from_fn(|i| if i == 3 { 0. } else { (hi[i] - lo[i]) * 0.5 });
        let world = |index: usize, sign: f64| {
            (dot(m[index], center) + sign * dot(m[index].map(f64::abs), radius)) as f32
        };
        let handshake = e["handshake"]
            .as_u64()
            .or_else(|| e["handshake"].as_i64().map(|n| n as u64))
            .context("Missing probe identifier")? as u32;
        Ok(Self {
            raw,
            matrix: m,
            lo,
            hi,
            fade: fade.map(|v| v as f32),
            min: from_fn(|i| world(i, -1.)),
            max: from_fn(|i| world(i, 1.)),
            index: field(e, "array_index")?,
            handshake,
            indoor: serde_json::from_value(
                e.get("indoor_outdoor_level")
                    .cloned()
                    .unwrap_or(Value::from(0)),
            )?,
        })
    }
    pub fn bounds(&self) -> [f32; 6] {
        from_fn(|i| {
            if i < 3 {
                self.lo[i] as f32
            } else {
                self.hi[i - 3] as f32
            }
        })
    }
    pub fn uv(&self) -> Result<[f32; 12]> {
        let inv = inverse(self.matrix)?;
        Ok(from_fn(|i| {
            let (r, j) = (i / 4, i % 4);
            ((inv[r][j] - if j == 3 { self.lo[r] } else { 0. }) / (self.hi[r] - self.lo[r])) as f32
        }))
    }
    pub fn radius(&self) -> f32 {
        dot(self.lo, self.lo).max(dot(self.hi, self.hi)).sqrt() as f32
    }
    pub fn lighting(&self, coeff: [f32; 27]) -> Result<[f32; 4]> {
        ensure!(
            coeff.iter().all(|x| x.is_finite()),
            "Invalid cubemap coefficient"
        );
        let [y, a, b, c] = from_fn(|k| {
            dot(
                from_fn(|i| f64::from(coeff[9 * i + k])),
                [0.2126, 0.7152, 0.0722],
            )
        });
        let y = 0.282095 * y;
        let xyz: [f64; 3] = from_fn(|i| {
            let r = self.matrix[i];
            0.325735 * (-c * r[0] - a * r[1] + b * r[2])
        });
        let length = dot(xyz, xyz).sqrt();
        let k = if y <= 0. {
            0.
        } else if length > 0.99 * y {
            0.99 * y / length
        } else {
            1.
        };
        Ok([xyz[0] * k, xyz[1] * k, xyz[2] * k, y].map(|n| n as f32))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn use_only_active_installed_sky_and_authored_fog() -> Result<()> {
        let s = metadata(
            "====1====\nclassname \"light_environment\"\nenabled true\n====2====\nclassname \"env_sky\"\nStartDisabled false\nskyname resource_name:\"materials/skybox/dl_midtown_winter_01.vmat\"\nbrightnessscale 1.0\nangles [0,0,0]\ntint_color [255,255,255]\ntargetname \"winter\"\n====3====\nclassname \"env_sky\"\nStartDisabled true\n",
        )?;
        assert_eq!(s.len(), 1);
        assert!(winter(s[0]["skyname"].as_str().unwrap()));
        assert!(!winter("materials/skybox/dl_midtown_winter_01_off.vmat"));
        let mut e = json!({"classname":"env_cubemap_fog","cubemapfogsource":"1","cubemapfogskyentity":"winter","angles":[0,0,0],
            "cubemapfogstartdistance":1000,"cubemapfogenddistance":26000,"cubemapfogfalloffexponent":1,
            "cubemapfogheightstart":240,"cubemapfogheightwidth":480,"cubemapfogheightexponent":0.5,"cubemapfoglodbiase":1});
        let from = |r: &[Value]| Fog::from_entities(r, &s[0], ["sky.vtex_c".to_string()]);
        let fog = from(std::slice::from_ref(&e))?.unwrap();
        let v = view_constants(Some(&fog), 9)?;
        assert_eq!(v[96..98], [1000000., 240.]);
        assert_eq!(v[78..80], [0.5, 8.]);
        assert!(view_constants(Some(&fog), 0).is_err());
        assert!(from(&[e.clone(), e.clone()]).is_err());
        e["cubemapfogskyentity"] = json!("summer");
        assert!(from(&[e]).is_err());
        assert_eq!(view_constants(None, 0)?[96..98], [1e30; 2]);
        Ok(())
    }
}
