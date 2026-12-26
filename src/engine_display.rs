//! Use the installed map's master post-process for both the stills and the omission masks.
//! The parent and child share one table of channel thresholds and per-pixel exposure.
use crate::install;
use anyhow::{Context, Result, ensure};
use serde::Serialize;
use serde_json::Value;
use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::Write,
    path::Path,
    process::Command,
};

#[derive(Serialize, serde::Deserialize)]
pub(crate) struct Receipt {
    pub asset: String,
    pub asset_sha256: String,
    pub display_sha256: String,
}

struct Tone {
    a: f64,
    b: f64,
    c: f64,
    d: f64,
    e: f64,
    f: f64,
    white: f64,
    gain: f64,
}

struct Vignette {
    center: [f64; 2],
    radius: f64,
    feather: f64,
    power: f64,
    strength: f64,
}

pub(crate) struct Display {
    cuts: [f64; 255],
    linear: Vec<f64>,
    exposure: Vec<f64>,
}

fn master(entities: &str) -> Result<String> {
    let mut selected = None;
    for block in entities.split("\n====") {
        let fields = block
            .lines()
            .filter_map(|s| s.trim().split_once(char::is_whitespace))
            .map(|(k, v)| (k, v.trim()))
            .collect::<BTreeMap<_, _>>();
        if fields.get("classname") != Some(&"\"post_processing_volume\"")
            || fields.get("StartDisabled") != Some(&"false")
            || fields.get("master") != Some(&"true")
        {
            continue;
        }
        ensure!(
            selected.is_none(),
            "Multiple active master post-process volumes"
        );
        let value = fields
            .get("postprocessing")
            .and_then(|v| v.strip_prefix("resource_name:"))
            .context("Missing post-process file")?;
        let path = serde_json::from_str::<String>(value)?.to_lowercase();
        ensure!(
            path.starts_with("postprocessing/")
                && path.ends_with(".vpost")
                && !path.contains("..")
                && path
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"/_-.".contains(&c)),
            "Invalid post-process name"
        );
        selected = Some(format!("{path}_c"));
    }
    selected.context("No active master post-process")
}

fn identity_volume(data: &str, dim: usize) -> Result<()> {
    if dim == 0 {
        return Ok(());
    }
    ensure!((2..=64).contains(&dim), "Unexpected color volume size");
    let (_, volume) = data
        .split_once("m_colorCorrectionVolumeData =")
        .context("Missing color volume")?;
    let (_, volume) = volume
        .split_once("#[")
        .context("Missing color volume bytes")?;
    let (bytes, _) = volume.split_once(']').context("Incomplete color volume")?;
    let mut entries = bytes.split_ascii_whitespace();
    for b in 0..dim {
        for g in 0..dim {
            for r in 0..dim {
                for channel in [r, g, b, dim - 1] {
                    let byte =
                        u8::from_str_radix(entries.next().context("Truncated color volume")?, 16)?;
                    ensure!(
                        byte as usize == channel * 255 / (dim - 1),
                        "Active color correction needs a supported display transform"
                    );
                }
            }
        }
    }
    ensure!(entries.next().is_none(), "Oversized color volume");
    Ok(())
}

fn settings(data: &str) -> Result<(Tone, Option<Vignette>)> {
    let mut fields = BTreeMap::new();
    for line in data.lines() {
        if let Some((name, value)) = line.trim().split_once(" = ")
            && name.starts_with("m_")
        {
            ensure!(
                fields.insert(name, value.trim()).is_none(),
                "Repeated post-process field {name}"
            );
        }
    }
    let get = |key: &str| {
        fields
            .get(key)
            .copied()
            .with_context(|| format!("Missing {key} in post-process"))
    };
    let number = |key: &str| -> Result<f64> {
        let v = get(key)?.parse::<f64>()?;
        ensure!(v.is_finite(), "Invalid {key} in post-process");
        Ok(v)
    };
    ensure!(
        get("m_bHasTonemapParams")? == "true"
            && get("m_bHasLocalContrastParams")? == "false"
            && number("m_flLuminanceSource")? == 0.
            && number("m_flExposureBiasShadows")? == 0.
            && number("m_flExposureBiasHighlights")? == 0.,
        "Unsupported local or adaptive post-process"
    );
    identity_volume(data, get("m_nColorCorrectionVolumeDim")?.parse()?)?;
    let tone = Tone {
        a: number("m_flShoulderStrength")?,
        b: number("m_flLinearStrength")?,
        c: number("m_flLinearAngle")?,
        d: number("m_flToeStrength")?,
        e: number("m_flToeNum")?,
        f: number("m_flToeDenom")?,
        white: 2f64.powf(number("m_flWhitePoint")?),
        // The Citadel post-process pass multiplies the exposed HDR sample by 2.8.
        gain: 2.8 * 2f64.powf(number("m_flExposureBias")?),
    };
    let vignette = match get("m_bHasVignetteParams")? {
        "false" => None,
        "true" => {
            let tint: [f64; 3] = serde_json::from_str(get("m_vColorTint")?)?;
            let center = serde_json::from_str(get("m_vCenter")?)?;
            let strength = number("m_flVignetteStrength")?;
            ensure!(
                tint == [1.; 3] && (-1.0..=0.).contains(&strength),
                "Unsupported tinted or additive vignette"
            );
            let curve = number("m_flRoundness")?.clamp(0., 1.);
            Some(Vignette {
                center,
                strength,
                radius: number("m_flRadius")?.max(0.01),
                feather: (2. * number("m_flFeather")?).max(0.001),
                power: 2. / (0.25 + 0.75 * curve),
            })
        }
        _ => anyhow::bail!("Invalid vignette state"),
    };
    Ok((tone, vignette))
}

fn half(bits: u16) -> f64 {
    let e = (bits >> 10) & 31;
    if e == 31 {
        return -1.;
    }
    if bits >> 15 != 0 {
        return 0.;
    }
    let f = (bits & 1023) as f64 / 1024.;
    if e == 0 {
        f * 2f64.powi(-14)
    } else {
        (1. + f) * 2f64.powi(e as i32 - 15)
    }
}

impl Tone {
    fn film(&self, x: f64) -> f64 {
        ((self.a * x + self.b * self.c) * x + self.d * self.e)
            / ((self.a * x + self.b) * x + self.d * self.f)
            - self.e / self.f
    }

    fn thresholds(&self) -> Result<[f64; 255]> {
        let white = self.film(self.white);
        ensure!(
            self.a >= 0.
                && self.b >= 0.
                && self.d > 0.
                && self.f > 0.
                && self.e >= 0.
                && self.e / self.f <= self.c
                && self.c <= 1.
                && self.white > 0.
                && white.is_finite()
                && white > 0.
                && self.gain.is_finite()
                && self.gain > 0.,
            "Non-monotone or empty tone curve"
        );
        // Invert the 255 rounding boundaries once. Depth and RGB attribution use
        // the same thresholds even when two half floats look identical on screen.
        let cuts = std::array::from_fn(|i| {
            let p = (i as f64 + 0.5) / 255.;
            let threshold = white
                * if p <= 0.04045 {
                    p / 12.92
                } else {
                    ((p + 0.055) / 1.055).powf(2.4)
                };
            let (mut lo, mut hi) = (0., self.white);
            for _ in 0..52 {
                let m = (hi + lo) / 2.;
                if self.film(m) < threshold {
                    lo = m;
                } else {
                    hi = m;
                }
            }
            hi
        });
        ensure!(
            cuts.windows(2).all(|p| p[0] < p[1]),
            "Degenerate display levels"
        );
        Ok(cuts)
    }
}

impl Vignette {
    fn scale(&self, x: usize, y: usize, w: usize, h: usize) -> f64 {
        let axis = |v: usize, n: usize, c: f64| (2. * (v as f64 + 0.5) / n as f64 - 1. - c).abs();
        let norm = (axis(x, w, self.center[0]).powf(self.power)
            + axis(y, h, -self.center[1]).powf(self.power))
        .powf(1. / self.power);
        let t = ((norm - self.radius) / self.feather).clamp(0., 1.);
        1. + self.strength * t * t * (3. - 2. * t)
    }
}

impl Display {
    pub(crate) fn restore(bytes: &[u8], pixels: usize) -> Result<Self> {
        ensure!(
            bytes.len() == (255 + 65536 + pixels) * 8,
            "Missing presentation data"
        );
        let mut words = bytes
            .as_chunks::<8>()
            .0
            .iter()
            .copied()
            .map(f64::from_le_bytes);
        let cuts = std::array::from_fn(|_| words.next().unwrap());
        let linear: Vec<_> = words.by_ref().take(65536).collect();
        let exposure: Vec<_> = words.collect();
        ensure!(
            cuts.is_sorted()
                && cuts.iter().all(|v| !v.is_nan())
                && linear.iter().all(|v| v.is_finite())
                && exposure.iter().all(|&v| v.is_finite() && v >= 0.),
            "Invalid presentation data"
        );
        Ok(Self {
            cuts,
            linear,
            exposure,
        })
    }
    pub(crate) fn pixels(&self) -> usize {
        self.exposure.len()
    }
    pub(crate) fn rgb(&self, pixel: &[u8], i: usize) -> [u16; 3] {
        std::array::from_fn(|c| {
            let v = self.linear[u16::from_le_bytes([pixel[c * 2], pixel[c * 2 + 1]]) as usize];
            if v < 0. {
                256
            } else {
                self.cuts.partition_point(|t| *t <= v * self.exposure[i]) as u16
            }
        })
    }

    fn new(tone: Tone, vignette: Option<Vignette>, w: u32, h: u32) -> Result<Self> {
        let cuts = tone.thresholds()?;
        let linear = (0..=u16::MAX).map(half).collect();
        let (w, h) = (w as usize, h as usize);
        let exposure = match vignette {
            None => vec![tone.gain; w * h],
            Some(v) => (0..(w * h))
                .map(|i| v.scale(i % w, i / w, w, h) * tone.gain)
                .collect(),
        };
        ensure!(
            exposure.iter().all(|v| v.is_finite() && *v >= 0.),
            "Invalid per-pixel exposure"
        );
        Ok(Self {
            cuts,
            linear,
            exposure,
        })
    }

    pub(super) fn prepare(
        work: &Path,
        game: &Path,
        world: &Value,
        width: u32,
    ) -> Result<(Self, Receipt)> {
        let asset = master(&fs::read_to_string(work.join("entities.txt"))?)?;
        let file = &world["world"]["files"][&asset];
        let package = file["package"]
            .as_str()
            .context("Unverified post-process package")?;
        ensure!(
            matches!(
                package,
                "citadel/pak01_dir.vpk" | "citadel/maps/dl_midtown.vpk" | "core/pak01_dir.vpk"
            ),
            "Unexpected post-process package"
        );
        let asset_sha256 = file["sha256"]
            .as_str()
            .context("Unverified tone data")?
            .to_owned();
        let raw = Command::new(install::vrf()?)
            .arg("-i")
            .arg(game.join(package))
            .args(["-f", &asset, "-b", "DATA"])
            .current_dir(work)
            .output()?;
        ensure!(raw.status.success(), "Could not inspect {asset}");
        let (tone, vignette) = settings(std::str::from_utf8(&raw.stdout)?)?;
        let this = Self::new(tone, vignette, width, width * 9 / 16)?;
        let path = work.join("display.bin");
        let mut writer = File::create_new(&path)?;
        for data in [this.cuts.as_slice(), &this.linear, &this.exposure] {
            writer.write_all(bytemuck::cast_slice(data))?;
        }
        drop(writer);
        let display_sha256 = install::sha(&path)?;
        Ok((
            this,
            Receipt {
                asset,
                asset_sha256,
                display_sha256,
            },
        ))
    }

    pub(super) fn raster(&self, hdr: &[u8], w: u32, h: u32) -> Result<(image::RgbImage, usize)> {
        ensure!(
            hdr.len() == w as usize * h as usize * 8 && self.exposure.len() == hdr.len() / 8,
            "Incomplete RGBA16F surface"
        );
        let mut image = image::RgbImage::new(w, h);
        let mut invalid = 0;
        for (i, (rgb, pixel)) in image.pixels_mut().zip(hdr.as_chunks::<8>().0).enumerate() {
            for (out, value) in rgb.0.iter_mut().zip(self.rgb(pixel, i)) {
                if let Ok(v) = u8::try_from(value) {
                    *out = v;
                } else {
                    invalid += 1;
                }
            }
        }
        Ok((image, invalid))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const TONE: &str = r#"
    m_bHasTonemapParams = true
    m_bHasLocalContrastParams = false
    m_flLuminanceSource = 0.0
    m_flExposureBiasShadows = 0.0
    m_flExposureBiasHighlights = 0.0
    m_nColorCorrectionVolumeDim = 0
    m_flShoulderStrength = 0
    m_flLinearStrength = 1
    m_flLinearAngle = 1
    m_flToeStrength = 0.5
    m_flToeNum = 0
    m_flToeDenom = 1
    m_flWhitePoint = 0
    m_flExposureBias = 0
    m_bHasVignetteParams = false
    "#;

    #[test]
    fn only_a_single_enabled_master_selects_the_display() -> Result<()> {
        let volume = "====0====\nclassname \"post_processing_volume\"\nmaster true\nStartDisabled false\npostprocessing resource_name:\"postprocessing/test.vpost\"\n";
        let disabled = volume.replace("StartDisabled false", "StartDisabled true");
        assert_eq!(
            master(&format!("{disabled}{volume}"))?,
            "postprocessing/test.vpost_c"
        );
        assert!(master(&disabled).is_err());
        assert!(master(&volume.repeat(2)).is_err());
        assert!(master(&volume.replace("test.vpost", "../test.vpost")).is_err());
        Ok(())
    }

    #[test]
    fn half_float_channels_are_rgb_and_invalid_channels_trigger_review() -> Result<()> {
        let (tone, v) = settings(TONE)?;
        let display = Display::new(tone, v, 256, 256)?;
        let raw = (0..=u16::MAX)
            .flat_map(|x| [x, 0, 0x3c00, 0x7e01])
            .flat_map(u16::to_le_bytes)
            .collect::<Vec<_>>();
        let (image, bad) = display.raster(&raw, 256, 256)?;
        assert_eq!(bad, 2048);
        for (bits, pixel) in (0..=u16::MAX).zip(image.pixels()) {
            let x = (half(bits) * 2.8).clamp(0., 1.);
            let y = 1.5 * x / (x + 0.5);
            let srgb = if y <= 0.0031308 {
                12.92 * y
            } else {
                1.055 * y.powf(1. / 2.4) - 0.055
            };
            assert_eq!(pixel.0, [(srgb * 255.).round() as u8, 0, 255]);
        }
        assert_eq!(half(0x0001), 2f64.powi(-24));
        assert_eq!(half(0x3800), 0.5);
        assert!(display.raster(&raw[..raw.len() - 1], 256, 256).is_err());
        Ok(())
    }

    #[test]
    fn changes_to_the_authored_vignette_affect_only_edge_colors() -> Result<()> {
        let data = TONE.replace(
            "m_bHasVignetteParams = false",
            r#"m_bHasVignetteParams = true
            m_vCenter = [ 0.0, 0.0 ]
            m_vColorTint = [ 1.0, 1.0, 1.0 ]
            m_flVignetteStrength = -0.5
            m_flRadius = 0.4
            m_flFeather = 0.1
            m_flRoundness = 1"#,
        );
        let sample = |text: &str| -> Result<_> {
            let (tone, v) = settings(text)?;
            let display = Display::new(tone, v, 5, 3)?;
            let raw = 0x2c00u16.to_le_bytes().repeat(5 * 3 * 4);
            Ok(display.raster(&raw, 5, 3)?.0)
        };
        let plain = sample(TONE)?;
        let dark = sample(&data)?;
        assert_eq!(dark.get_pixel(2, 1), plain.get_pixel(2, 1));
        assert!(dark.get_pixel(0, 0)[0] < plain.get_pixel(0, 0)[0]);
        assert_eq!(dark.get_pixel(0, 0), dark.get_pixel(4, 2));
        assert!(sample(&data.replace("-0.5", "0.1")).is_err());
        assert!(sample(&data.replace("m_flWhitePoint = 0", "m_flWhitePoint = inf")).is_err());
        assert!(sample(&TONE.replace("m_flToeDenom = 1", "m_flToeDenom = 0")).is_err());
        assert!(sample(&TONE.repeat(2)).is_err());
        Ok(())
    }

    #[test]
    fn an_active_or_incomplete_color_volume_cannot_pass_as_neutral() {
        let ramp = "m_colorCorrectionVolumeData = #[00 00 00 ff ff 00 00 ff 00 ff 00 ff ff ff 00 ff 00 00 ff ff ff 00 ff ff 00 ff ff ff ff ff ff ff]";
        assert!(identity_volume(ramp, 2).is_ok());
        assert!(identity_volume(&ramp.replacen("ff", "fe", 1), 2).is_err());
        assert!(identity_volume(ramp, 3).is_err());
    }
}
