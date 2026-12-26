use anyhow::{Context, Result, anyhow, ensure};
use glam::{DQuat, DVec3};
use serde::{Deserialize, Serialize};
use std::str::FromStr;

pub(crate) struct Key {
    pub translation: DVec3,
    pub rotation: DQuat,
    pub scale: f64,
}

pub(crate) struct Keyframes {
    frames: u32,
    tracks: Vec<Track>,
    bytes_per_frame: usize,
    data: Vec<u8>,
}

// A constant quaternion or a sampled one, plus XYZ and scale range starts.
// Only sampled translations and scales need range lengths in the cache.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Track {
    #[serde(rename = "r")]
    constant: Option<[f32; 4]>,
    #[serde(rename = "o")]
    starts: [f32; 4],
    #[serde(rename = "t")]
    translation: Option<[f32; 3]>,
    #[serde(rename = "s")]
    scale: Option<f32>,
}

// The three primary fields in a VRF DATA listing have a fixed order. Stop at
// the last offset so secondary animations cannot supply or override a track.
struct Listing<'a>(&'a str);

impl Listing<'_> {
    fn take(&mut self, token: &str) -> bool {
        if let Some(tail) = self.0.trim_start().strip_prefix(token) {
            self.0 = tail;
            true
        } else {
            false
        }
    }

    fn expect(&mut self, token: &str) -> Result<()> {
        ensure!(self.take(token), "Expected {token} in clip data");
        Ok(())
    }

    fn field(&mut self, key: &str) -> Result<()> {
        self.0 = self
            .0
            .trim_start_matches([' ', '\r', '\n'])
            .strip_prefix('\t')
            .and_then(|s| s.strip_prefix(key))
            .with_context(|| format!("Missing top-level {key}"))?;
        self.expect("=")
    }

    fn value<T: FromStr>(&mut self) -> Result<T> {
        let text = self.0.trim_start();
        let n = text
            .find(|c: char| c.is_whitespace() || ",]}".contains(c))
            .unwrap_or(text.len());
        let (raw, tail) = text.split_at(n);
        self.0 = tail;
        raw.parse()
            .map_err(|_| anyhow!("Invalid value in clip data"))
    }

    fn track(&mut self) -> Result<Track> {
        self.expect("{")?;
        let mut starts = [0.0f32; 4];
        let mut lengths = [0.0f32; 4];
        for (i, key) in [
            "m_translationRangeX",
            "m_translationRangeY",
            "m_translationRangeZ",
            "m_scaleRange",
        ]
        .into_iter()
        .enumerate()
        {
            self.expect(key)?;
            self.expect("=")?;
            self.expect("{")?;
            self.expect("m_flRangeStart =")?;
            starts[i] = self.value()?;
            self.expect("m_flRangeLength =")?;
            lengths[i] = self.value()?;
            ensure!(
                lengths[i].is_finite() && lengths[i] >= 0.0,
                "Invalid {key} length"
            );
            self.expect("}")?;
        }
        if self.take("m_nTrackReadOffset =") {
            self.value::<u32>()?;
        }
        self.expect("m_constantRotation =")?;
        self.expect("[")?;
        let mut q = [0.0f32; 4];
        for (i, component) in q.iter_mut().enumerate() {
            if i != 0 {
                self.expect(",")?;
            }
            *component = self.value()?;
        }
        ensure!(q.iter().all(|v| v.is_finite()), "Invalid clip rotation");
        self.take(",");
        self.expect("]")?;
        self.expect("m_bIsRotationStatic =")?;
        let rotation_static = self.value::<bool>()?;
        self.expect("m_bIsTranslationStatic =")?;
        let translation_static = self.value::<bool>()?;
        self.expect("m_bIsScaleStatic =")?;
        let scale_static = self.value::<bool>()?;
        self.expect("}")?;
        let [x, y, z, s] = lengths;
        Ok(Track {
            constant: rotation_static.then_some(q),
            starts,
            translation: (!translation_static).then_some([x, y, z]),
            scale: (!scale_static).then_some(s),
        })
    }
}

impl Keyframes {
    pub(crate) fn parse(text: &str, frames: u32) -> Result<Self> {
        let body = text
            .strip_prefix("\tm_compressedPoseData =")
            .or_else(|| {
                text.split_once("\n\tm_compressedPoseData =")
                    .map(|(_, tail)| tail)
            })
            .context("Missing primary compressed pose")?;
        let (hex, tail) = body
            .trim_start()
            .strip_prefix("#[")
            .and_then(|s| s.split_once(']'))
            .context("Malformed compressed pose bytes")?;
        let mut data = Vec::with_capacity(hex.len() / 3);
        for token in hex
            .split(|c: char| c.is_ascii_whitespace() || c == ',')
            .filter(|s| !s.is_empty())
        {
            ensure!(
                token.len() == 2 && token.as_bytes()[0].is_ascii_hexdigit(),
                "Invalid pose byte"
            );
            data.push(u8::from_str_radix(token, 16)?);
        }
        let mut input = Listing(tail);
        input.field("m_trackCompressionSettings")?;
        input.expect("[")?;
        let mut tracks = Vec::new();
        while !input.take("]") {
            if !tracks.is_empty() {
                input.expect(",")?;
                if input.take("]") {
                    break;
                }
            }
            tracks.push(
                input
                    .track()
                    .with_context(|| format!("Read track {}", tracks.len()))?,
            );
        }
        let result = Self::new(frames, tracks, data)?;
        input.field("m_compressedPoseOffsets")?;
        input.expect("[")?;
        for i in 0..frames as usize {
            if i != 0 {
                input.expect(",")?;
            }
            let offset = input.value::<usize>()?;
            ensure!(
                offset == i * (result.bytes_per_frame / 2),
                "Invalid pose offset at frame {i}"
            );
        }
        input.take(",");
        input.expect("]")?;
        Ok(result)
    }

    fn new(frames: u32, tracks: Vec<Track>, data: Vec<u8>) -> Result<Self> {
        ensure!(frames > 0 && !tracks.is_empty(), "Empty clip");
        let mut bytes_per_frame = 0usize;
        for track in &tracks {
            ensure!(
                track.starts.iter().all(|v| v.is_finite()),
                "Invalid range start"
            );
            if let Some(q) = track.constant {
                ensure!(
                    q.iter().all(|v| v.is_finite()) && q != [0.0; 4],
                    "Invalid constant rotation"
                );
            } else {
                bytes_per_frame += 6;
            }
            if let Some(lengths) = track.translation {
                ensure!(
                    lengths.iter().all(|v| v.is_finite() && *v > 0.0),
                    "Invalid translation lengths"
                );
                bytes_per_frame += 6;
            }
            if let Some(length) = track.scale {
                ensure!(length.is_finite() && length > 0.0, "Invalid scale length");
                bytes_per_frame += 2;
            }
        }
        ensure!(
            bytes_per_frame.checked_mul(frames as usize) == Some(data.len()),
            "Pose data length does not match clip layout"
        );
        Ok(Self {
            frames,
            tracks,
            bytes_per_frame,
            data,
        })
    }

    pub(crate) fn encode(&self) -> Result<Vec<u8>> {
        let mut bytes = serde_json::to_vec(&(self.frames, &self.tracks))?;
        bytes.push(b'\n');
        bytes.extend_from_slice(&self.data);
        Ok(bytes)
    }

    pub(crate) fn decode(bytes: &[u8], frames: u32) -> Result<Self> {
        let n = bytes
            .iter()
            .position(|&b| b == b'\n')
            .context("Missing pose cache header")?;
        let (count, tracks): (u32, Vec<Track>) = serde_json::from_slice(&bytes[..n])?;
        ensure!(count == frames, "Pose cache frame count mismatch");
        Self::new(frames, tracks, bytes[n + 1..].to_vec())
    }

    pub(crate) fn len(&self) -> usize {
        self.tracks.len()
    }

    fn words(&self, frame: usize) -> impl Iterator<Item = u16> + '_ {
        let pos = frame * self.bytes_per_frame;
        self.data[pos..pos + self.bytes_per_frame]
            .chunks_exact(2)
            .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
    }

    pub(crate) fn sample(&self, phase: u16) -> Result<Vec<Key>> {
        let ticks = u64::from(phase) * u64::from(self.frames - 1);
        let frame = (ticks / 65535) as usize;
        let t = (ticks % 65535) as f64 / 65535.0;
        let mut left = self.words(frame);
        let mut right = self.words((frame + 1).min(self.frames as usize - 1));
        let mut keys = Vec::with_capacity(self.len());
        for track in &self.tracks {
            let mut key = track.read(&mut left)?;
            if t > 0.0 {
                let end = track.read(&mut right)?;
                key.translation = key.translation.lerp(end.translation, t);
                key.rotation = key.rotation.slerp(end.rotation, t).normalize();
                key.scale += (end.scale - key.scale) * t;
            }
            keys.push(key);
        }
        Ok(keys)
    }
}

impl Track {
    fn read(&self, words: &mut impl Iterator<Item = u16>) -> Result<Key> {
        let mut read = || words.next().context("Incomplete bone sample");
        let rotation = if let Some(q) = self.constant {
            DQuat::from_array(q.map(f64::from)).normalize()
        } else {
            unpack_rotation([read()?, read()?, read()?])?
        };
        let [x, y, z, mut scale] = self.starts.map(f64::from);
        let mut translation = DVec3::new(x, y, z);
        if let Some(lengths) = self.translation {
            let xyz = DVec3::new(read()? as f64, read()? as f64, read()? as f64);
            translation += DVec3::from_array(lengths.map(f64::from)) * (xyz / 65535.0);
        }
        if let Some(length) = self.scale {
            scale += f64::from(length) * (read()? as f64 / 65535.0);
        }
        Ok(Key {
            translation,
            rotation,
            scale,
        })
    }
}

fn unpack_rotation([a, b, c]: [u16; 3]) -> Result<DQuat> {
    // The high bits of the first two words select the omitted XYZW component.
    let omitted = ((a >> 15) * 2 + (b >> 15)) as usize;
    ensure!(c <= 0x7fff, "Invalid packed quaternion");
    let mut q = [0.0; 4];
    let mut remainder = 1.0;
    for (i, n) in [a & 0x7fff, b & 0x7fff, c].into_iter().enumerate() {
        let v = (f64::from(n) / 32767.0 - 0.5) * std::f64::consts::SQRT_2;
        q[i + usize::from(i >= omitted)] = v;
        remainder -= v * v;
    }
    ensure!(remainder >= 0.0, "Packed quaternion outside unit sphere");
    q[omitted] = remainder.sqrt();
    Ok(DQuat::from_array(q).normalize())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn track([r, t, s]: [bool; 3]) -> String {
        format!(
            "{{
            m_translationRangeX = {{ m_flRangeStart = -2 m_flRangeLength = 6 }}
            m_translationRangeY = {{ m_flRangeStart = 3 m_flRangeLength = 9 }}
            m_translationRangeZ =
            {{
                m_flRangeStart = 7
                m_flRangeLength = 12
            }}
            m_scaleRange = {{ m_flRangeStart = 0 m_flRangeLength = 3 }}
            m_nTrackReadOffset = 0
            m_constantRotation = [ 0, 0, 0, 2, ]
            m_bIsRotationStatic = {r}
            m_bIsTranslationStatic = {t}
            m_bIsScaleStatic = {s}
        }}"
        )
    }

    fn clip(hex: &str, tracks: &[String], offsets: &str) -> String {
        format!(
            "preamble\n[1/1] example.vnmclip_c\n{{\n\tm_compressedPoseData = #[ {hex} ]
\tm_trackCompressionSettings =
\t[
\t\t{},
\t]
\tm_compressedPoseOffsets = [ {offsets} ]
\tm_secondaryAnimations = [
\t\t{{
\t\t\tm_compressedPoseData = #[ invalid ]
\t\t}}
\t]
}}",
            tracks.join(",\n\t\t")
        )
    }

    #[test]
    fn mixed_tracks_interpolate_in_bone_order_and_follow_the_short_arc() -> Result<()> {
        let tracks = [
            track([true; 3]),
            track([false, false, true]),
            track([true, true, false]),
            track([false; 3]),
        ];
        let raw = clip(
            "FF BF FF BF FF 3F 00 00 FF FF 55 55 00 00
             FF BF FF BF FF 3F FF FF 00 00 FF FF FF FF
             FF BF FF 3F 00 20 FF FF 00 00 FF FF FF FF
             FF BF FF BF FF 3F 00 00 FF FF 00 00 00 00",
            &tracks,
            "0,\n\t\t14,",
        );
        let src = Keyframes::parse(&raw.replace('\n', "\r\n"), 2)?;
        let cached = Keyframes::decode(&src.encode()?, 2)?;
        for clip in [src, cached] {
            assert_eq!(clip.len(), 4);
            let first = clip.sample(0)?;
            let last = clip.sample(65535)?;
            assert_eq!(first[1].translation, DVec3::new(-2.0, 12.0, 11.0));
            assert_eq!(last[1].translation, DVec3::new(4.0, 3.0, 19.0));
            assert_eq!(first[3].scale, 3.0);
            assert_eq!(last[3].scale, 0.0);
            let keys = clip.sample(21845)?;
            assert_eq!(keys[0].translation, DVec3::new(-2.0, 3.0, 7.0));
            assert_eq!(keys[0].scale, 0.0);
            assert_eq!(keys[0].rotation, DQuat::IDENTITY);
            assert!(
                keys[1]
                    .translation
                    .abs_diff_eq(DVec3::new(0.0, 9.0, 41.0 / 3.0), 1e-12)
            );
            let expected = DQuat::from_rotation_z(-2.0 * 0.35355339f64.acos() / 3.0);
            assert!(keys[1].rotation.abs_diff_eq(expected, 1e-4));
            assert!(keys[1].rotation.is_normalized());
            assert_eq!(keys[2].scale, 1.0);
            assert_eq!(keys[3].scale, 2.0);
            assert!(
                keys[3]
                    .translation
                    .abs_diff_eq(DVec3::new(2.0, 6.0, 15.0), 1e-12)
            );
        }
        Ok(())
    }

    #[test]
    fn static_bones_keep_zero_delta_scale_without_frame_bytes() -> Result<()> {
        let raw = clip("", &[track([true; 3]), track([true; 3])], "0,")
            .replace("m_flRangeLength = 3", "m_flRangeLength = 0");
        let bytes = Keyframes::parse(&raw, 1)?.encode()?;
        assert!(Keyframes::decode(&bytes, 2).is_err());
        let clip = Keyframes::decode(&bytes, 1)?;
        for key in clip.sample(65535)? {
            assert_eq!(key.scale, 0.0);
            assert_eq!(key.rotation, DQuat::IDENTITY);
            assert_eq!(key.translation, DVec3::new(-2.0, 3.0, 7.0));
        }
        Ok(())
    }

    #[test]
    fn restores_each_omitted_quaternion_component() -> Result<()> {
        let raw = clip(
            "00 60 00 50 00 30  00 60 00 D0 00 30
             00 E0 00 50 00 30  00 E0 00 D0 00 30",
            &[track([false, true, true])],
            "0, 3, 6, 9",
        );
        let clip = Keyframes::parse(&raw, 4)?;
        for (i, phase) in [0, 21845, 43690, 65535].into_iter().enumerate() {
            let mut expected = [0.35355, 0.17678, -0.17678, 0.90139];
            expected[i..].rotate_right(1);
            let q = clip.sample(phase)?[0].rotation;
            assert!(q.abs_diff_eq(DQuat::from_array(expected), 5e-5));
        }
        Ok(())
    }

    #[test]
    fn rejects_bad_layouts_metadata_and_truncated_caches() -> Result<()> {
        let raw = clip("00 00 FF FF", &[track([true, true, false])], "0, 1");
        let bytes = Keyframes::parse(&raw, 2)?.encode()?;
        for cut in 0..bytes.len() {
            assert!(Keyframes::decode(&bytes[..cut], 2).is_err());
        }
        assert!(Keyframes::parse(&raw, 0).is_err());
        assert!(Keyframes::parse(&raw, u32::MAX).is_err());
        assert!(Keyframes::parse(&raw, 1).is_err());
        for (from, to) in [
            ("00 00 FF FF", "00 00 FF"),
            ("00 00 FF FF", "00 00 FF FF 00"),
            ("00 00 FF FF", "00 00 FF QQ"),
            ("0, 1", "0, 2"),
            ("0, 1", "0, 1, 2"),
            ("0, 1", "0,"),
            ("m_flRangeStart = -2", "m_flRangeStart = NaN"),
            ("m_flRangeLength = 3", "m_flRangeLength = 0"),
            ("m_flRangeLength = 6", "m_flRangeLength = inf"),
            ("0, 0, 0, 2", "0, 0, 0, 0"),
            ("m_bIsRotationStatic = true", "m_bIsRotationStatic = false"),
            ("m_bIsScaleStatic = false", "m_bIsScaleStatic = true"),
            ("m_bIsScaleStatic = false", "m_bIsScaleStatic = 0"),
            ("\tm_compressedPoseOffsets", "\t\tm_compressedPoseOffsets"),
            ("\tm_compressedPoseData", "\t\tm_compressedPoseData"),
            ("m_translationRangeY", "m_translationRangeX"),
        ] {
            assert!(
                Keyframes::parse(&raw.replace(from, to), 2).is_err(),
                "{from}"
            );
        }
        Ok(())
    }
}
