#[cfg(test)]
use crate::install::sha;
use anyhow::{Context, Result, ensure};
use flate2::{Decompress, FlushDecompress, Status};
use image::ImageBuffer;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::fs;
use std::path::Path;

pub(super) type Mask = ImageBuffer<image::Luma<u16>, Vec<u16>>;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Pass {
    step: usize,
    pub removed: Vec<u16>,
    z_sha256: String,
    d24s8_sha256: String,
}

pub(super) fn check_timeline(schema: u32, passes: &[Pass], checks: usize) -> Result<()> {
    let first = match schema {
        1 => 16,
        2..=6 => 40,
        7..=9 => 72,
        _ => anyhow::bail!("Unknown visibility schema"),
    };
    ensure!(
        (6..=26).contains(&passes.len())
            && passes
                .iter()
                .enumerate()
                .all(|(i, p)| p.step == first + 8 * i)
            && checks == 4 + 2 * (first + 1 + (passes.len() - 1) * 8),
        "Mismatched measurement timeline or offline checks"
    );
    Ok(())
}

impl Pass {
    pub(super) fn compressed(&self, path: &Path, size: usize) -> Result<Vec<u8>> {
        let file = path.symlink_metadata()?;
        ensure!(
            file.is_file() && file.len() <= size as u64 + 65536,
            "Unexpected compressed depth file"
        );
        let z = fs::read(path)?;
        ensure!(
            format!("{:x}", Sha256::digest(&z)) == self.z_sha256,
            "Unexpected compressed depth file"
        );
        Ok(z)
    }
}

fn sample(path: &Path, record: &Pass, size: usize, base: Option<&[u8]>) -> Result<Vec<u8>> {
    let z = record.compressed(path, size)?;
    let mut raw = vec![0; size];
    let mut decoder = Decompress::new(true);
    let status = decoder.decompress(&z, &mut raw, FlushDecompress::Finish)?;
    ensure!(
        status == Status::StreamEnd
            && decoder.total_in() == z.len() as u64
            && decoder.total_out() == size as u64,
        "Corrupt depth stream"
    );
    if let Some(first) = base {
        for (x, y) in raw.iter_mut().zip(first) {
            *x ^= y;
        }
    }
    ensure!(
        format!("{:x}", Sha256::digest(&raw)) == record.d24s8_sha256,
        "Wrong depth digest"
    );
    Ok(raw)
}

fn d24(p: &[u8]) -> u32 {
    u32::from_le_bytes([p[0], p[1], p[2], 0])
}

fn probe(first: &[u8], removed: &[u8]) -> Result<Vec<bool>> {
    ensure!(
        first.len() == removed.len() && first.len().is_multiple_of(4),
        "Wrong depth size"
    );
    first
        .as_chunks::<4>()
        .0
        .iter()
        .zip(removed.as_chunks::<4>().0.iter())
        .map(|(a, b)| {
            let (a, b) = (d24(a), d24(b));
            ensure!(a >= b, "Closer geometry appeared during an omission");
            Ok(a != b)
        })
        .collect()
}

fn merge(output: &mut [u16], bit: u32, visible: &[bool], yes: &[bool], no: &[bool]) -> Result<()> {
    ensure!(
        [visible, yes, no].iter().all(|v| v.len() == output.len()),
        "Wrong membership size"
    );
    for (i, pixel) in output.iter_mut().enumerate() {
        ensure!(
            if visible[i] {
                yes[i] != no[i]
            } else {
                !yes[i] && !no[i]
            },
            "Conflicting depth membership at pixel {i}, bit {bit}"
        );
        if yes[i] {
            *pixel |= 1 << bit;
        }
    }
    Ok(())
}

pub(super) fn restore(
    folder: &Path,
    passes: &[Pass],
    entities: &[u16],
    width: u32,
    height: u32,
) -> Result<Mask> {
    let count = u16::try_from(entities.len())?;
    ensure!(
        (1..=1024).contains(&count)
            && entities.iter().all(|&id| id != 0)
            && entities.windows(2).all(|p| p[0] < p[1]),
        "Invalid actor sequence"
    );
    let bits = count.ilog2() + 1;
    let size = width as usize * height as usize * 4;
    ensure!(
        passes.len() == 4 + 2 * bits as usize && fs::read_dir(folder)?.count() == passes.len(),
        "Incomplete probe set"
    );
    let read = |i: usize, removed: &[u16], base: Option<&[u8]>| -> Result<Vec<u8>> {
        let record = &passes[i];
        ensure!(
            record.removed == removed,
            "Unexpected omitted group for pass {i}"
        );
        sample(&folder.join(format!("{i}.z")), record, size, base)
            .with_context(|| format!("Probe {i}"))
    };
    let base = read(0, &[], None)?;
    let group = |i: usize, removed: &[u16]| read(i, removed, Some(&base));
    let all = (1..=count).collect::<Vec<_>>();
    let background = group(1, &all)?;
    let visible = probe(&base, &background)?;
    let mut pixels = vec![0_u16; size / 4];
    for bit in 0..bits {
        let pos = 2 + 2 * bit as usize;
        let (left, right): (Vec<_>, Vec<_>) =
            all.iter().copied().partition(|id| id >> bit & 1 == 1);
        let yes = probe(&base, &group(pos, &left)?)?;
        let no = probe(&base, &group(pos + 1, &right)?)?;
        merge(&mut pixels, bit, &visible, &yes, &no)?;
    }
    for (v, id) in visible.iter().zip(&mut pixels) {
        if *v {
            ensure!((1..=count).contains(id), "Pixel has no recorded owner");
            *id = entities[usize::from(*id) - 1];
        }
    }
    for (original, actual) in [
        (&background, group(passes.len() - 2, &all)?),
        (&base, group(passes.len() - 1, &[])?),
    ] {
        ensure!(
            original
                .as_chunks::<4>()
                .0
                .iter()
                .zip(actual.as_chunks::<4>().0.iter())
                .all(|(a, b)| d24(a) == d24(b)),
            "Scene depth did not repeat"
        );
    }
    Mask::from_raw(width, height, pixels).context("Invalid instance image dimensions")
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::{Compression, write::ZlibEncoder};
    use std::io::Write;

    fn fixture(folder: &Path, change: Option<usize>) -> Result<Vec<Pass>> {
        let mut passes = vec![];
        for (i, ids) in [
            vec![],
            vec![1, 2],
            vec![1],
            vec![2],
            vec![2],
            vec![1],
            vec![1, 2],
            vec![],
        ]
        .into_iter()
        .enumerate()
        {
            let base = [14u8, 0, 0, 6, 9, 0, 0, 6, 37, 0, 0, 0];
            let mut raw = base;
            if ids.contains(&1) {
                raw[0] = 6;
            }
            if ids.contains(&2) {
                raw[4] = 7;
            }
            if change == Some(i) {
                raw[8] = 10;
            }
            raw[3] = if i == 0 { 6 } else { 0 };
            let mut data = raw;
            if i != 0 {
                for (v, a) in data.iter_mut().zip(base) {
                    *v ^= a;
                }
            }
            let mut enc = ZlibEncoder::new(vec![], Compression::fast());
            enc.write_all(&data)?;
            let p = folder.join(format!("{i}.z"));
            fs::write(&p, enc.finish()?)?;
            passes.push(Pass {
                step: 16 + i * 8,
                removed: ids,
                z_sha256: sha(&p)?,
                d24s8_sha256: format!("{:x}", Sha256::digest(raw)),
            });
        }
        Ok(passes)
    }

    #[test]
    fn only_a_depth_change_claims_a_pixel_and_masks_use_actual_entities() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let passes = fixture(dir.path(), None)?;
        assert_eq!(
            restore(dir.path(), &passes, &[181, 205], 3, 1)?.as_raw(),
            &vec![181, 205, 0]
        );
        assert!(restore(dir.path(), &passes, &[205, 181], 3, 1).is_err());
        assert!(restore(dir.path(), &passes, &[181, 181], 3, 1).is_err());
        Ok(())
    }

    #[test]
    fn each_foreground_background_and_control_pass_matters() -> Result<()> {
        let dir = tempfile::tempdir()?;
        for i in 0..8 {
            let passes = fixture(dir.path(), Some(i))?;
            assert!(
                restore(dir.path(), &passes, &[181, 205], 3, 1).is_err(),
                "changed pass {i}"
            );
        }
        Ok(())
    }

    #[test]
    fn phase_membership_and_compressed_inputs_are_bound() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut passes = fixture(dir.path(), None)?;
        passes[2].removed = vec![2];
        assert!(restore(dir.path(), &passes, &[181, 205], 3, 1).is_err());
        passes[2].removed = vec![1];
        passes[1].step += 1;
        assert!(check_timeline(1, &passes, 150).is_err());
        passes[1].step -= 1;
        let p = dir.path().join("3.z");
        let mut z = fs::read(&p)?;
        z.push(12);
        fs::write(&p, z)?;
        assert!(restore(dir.path(), &passes, &[181, 205], 3, 1).is_err());
        passes[3].z_sha256 = sha(&p)?;
        assert!(restore(dir.path(), &passes, &[181, 205], 3, 1).is_err());
        Ok(())
    }

    #[test]
    fn current_and_archived_captures_require_their_own_draw_schedule() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut passes = fixture(dir.path(), None)?;
        check_timeline(1, &passes, 150)?;
        assert!(check_timeline(1, &passes, 149).is_err());
        assert!(check_timeline(1, &passes, 151).is_err());
        assert!(check_timeline(2, &passes, 198).is_err());
        for p in &mut passes {
            p.step += 24;
        }
        check_timeline(2, &passes, 198)?;
        assert!(check_timeline(2, &passes, 197).is_err());
        assert!(check_timeline(2, &passes, 199).is_err());
        assert!(check_timeline(1, &passes, 150).is_err());
        check_timeline(3, &passes, 198)?;
        assert!(check_timeline(3, &passes, 197).is_err());
        check_timeline(4, &passes, 198)?;
        assert!(check_timeline(4, &passes, 197).is_err());
        check_timeline(5, &passes, 198)?;
        assert!(check_timeline(5, &passes, 197).is_err());
        check_timeline(6, &passes, 198)?;
        assert!(check_timeline(6, &passes, 197).is_err());
        assert!(check_timeline(7, &passes, 198).is_err());
        assert!(check_timeline(8, &passes, 198).is_err());
        assert!(check_timeline(9, &passes, 198).is_err());
        assert!(check_timeline(2, &[], 198).is_err());
        passes[2].step += 1;
        assert!(check_timeline(2, &passes, 198).is_err());
        assert!(check_timeline(3, &passes, 198).is_err());
        assert!(check_timeline(4, &passes, 198).is_err());
        assert!(check_timeline(5, &passes, 198).is_err());
        assert!(check_timeline(6, &passes, 198).is_err());
        passes[2].step -= 1;
        for pass in &mut passes {
            pass.step += 32;
        }
        check_timeline(7, &passes, 262)?;
        check_timeline(8, &passes, 262)?;
        check_timeline(9, &passes, 262)?;
        assert!(check_timeline(10, &passes, 262).is_err());
        assert!(check_timeline(9, &passes, 261).is_err());
        assert!(check_timeline(9, &passes, 263).is_err());
        assert!(check_timeline(7, &passes, 261).is_err());
        assert!(check_timeline(6, &passes, 262).is_err());
        passes[2].step += 1;
        assert!(check_timeline(7, &passes, 262).is_err());
        assert!(check_timeline(8, &passes, 262).is_err());
        assert!(check_timeline(9, &passes, 262).is_err());
        Ok(())
    }

    #[test]
    fn ambiguous_pixels_and_closer_surfaces_are_refused() {
        assert!(probe(&[4, 0, 0, 6], &[7, 0, 0, 0]).is_err());
        for (visible, left, right) in [
            (true, true, true),
            (true, false, false),
            (false, true, false),
            (false, false, true),
            (false, true, true),
        ] {
            assert!(merge(&mut [0], 0, &[visible], &[left], &[right]).is_err());
        }
    }
}
