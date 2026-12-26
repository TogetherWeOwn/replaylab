//! Associate transparent pixels with an actor only if they follow every omission pair.
use crate::{
    client_glass::{components, specimen},
    client_receipt::{Actor, ColorPatch},
    install::sha,
};
use anyhow::{Result, ensure};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::Path;

const CONTRAST: u8 = 12;
fn owner(frames: &[Vec<u8>], i: usize) -> usize {
    let mut channel = i;
    let mut best = 0;
    for (offset, sample) in frames[0][i..i + 3].iter().enumerate() {
        let c = i + offset;
        let d = sample.saturating_sub(frames[1][c]);
        if d > best {
            channel = c;
            best = d;
        }
    }
    if best < CONTRAST {
        return 0;
    }
    let end = frames.len() - 1;
    let mut included = frames[0][channel].min(frames[end][channel]);
    let mut omitted = frames[1][channel].max(frames[end - 1][channel]);
    let mut id = 0;
    for (bit, pair) in frames[2..end - 1].chunks_exact(2).enumerate() {
        let (a, b) = (pair[0][channel], pair[1][channel]);
        if a < b {
            id |= 1 << bit;
        }
        included = included.min(a.max(b));
        omitted = omitted.max(a.min(b));
        if included.saturating_sub(omitted) < CONTRAST {
            return 0;
        }
    }
    id
}
pub(super) fn patches(
    width: usize,
    frames: &[Vec<u8>],
    delta: &[u8],
    actors: &[Actor],
) -> Result<Vec<ColorPatch>> {
    let len = delta.len();
    ensure!(
        width >= 320
            && width.is_multiple_of(320)
            && len > 0
            && len.is_multiple_of(width * 4)
            && !actors.is_empty()
            && frames.len() == 4 + 2 * (actors.len().ilog2() as usize + 1)
            && frames.iter().all(|f| f.len() == len),
        "Incomplete color measurement"
    );
    let height = len / (width * 4);
    let scale = width / 320;
    let changed = |i: usize| delta[4 * i..4 * i + 3] != [0; 3];
    let mut pixels: BTreeMap<u16, BTreeSet<(u32, u32)>> = BTreeMap::new();
    for i in 0..len / 4 {
        if changed(i) {
            continue;
        }
        let id = owner(frames, i * 4);
        if id == 0 || id > actors.len() {
            continue;
        }
        let (x, y) = (i % width, i / width);
        let rows = y.saturating_sub(scale - 1)..height.min(y + scale);
        let cols = x.saturating_sub(scale - 1)..width.min(x + scale);
        if rows
            .into_iter()
            .any(|r| cols.clone().any(|c| changed(r * width + c)))
        {
            continue;
        }
        pixels
            .entry(actors[id - 1].entity)
            .or_default()
            .insert((x as u32, y as u32));
    }
    let mut result = Vec::new();
    for (entity, points) in pixels {
        let mut count = 0;
        let mut bbox = [width as u32, height as u32, 0, 0];
        for point in components(points, scale * scale).into_iter().flatten() {
            count += 1;
            bbox = [
                bbox[0].min(point.0),
                bbox[1].min(point.1),
                bbox[2].max(point.0 + 1),
                bbox[3].max(point.1 + 1),
            ];
        }
        if count > 0 {
            result.push(ColorPatch {
                entity,
                pixels: count,
                bbox,
            });
        }
    }
    Ok(result)
}
pub(super) fn glass(
    folder: &Path,
    width: usize,
    frames: &[Vec<u8>],
    actors: &[Actor],
    patches: &[ColorPatch],
) -> Result<Vec<Value>> {
    let height = frames[0].len() / (width * 4);
    let pad = width / 320;
    let mut clips = vec![];
    for patch in patches {
        let id = patch.entity;
        if !actors.iter().any(|a| a.entity == id && specimen(a)) {
            continue;
        }
        let [x0, y0, x1, y1] = patch.bbox.map(|n| n as usize);
        ensure!(
            x0 < x1 && x1 <= width && y0 < y1 && y1 <= height,
            "Invalid glass window"
        );
        let path = folder.join(format!("glass-{id}.rgba"));
        let mut out = BufWriter::new(File::create_new(&path)?);
        for frame in frames {
            for y in y0.saturating_sub(pad)..height.min(y1 + pad) {
                let left = 4 * (y * width + x0.saturating_sub(pad));
                let right = 4 * (y * width + width.min(x1 + pad));
                out.write_all(&frame[left..right])?;
            }
        }
        out.flush()?;
        drop(out);
        clips.push(json!({"entity":id,"sha256":sha(&path)?}));
    }
    Ok(clips)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_patch_must_repeat_in_both_controls() {
        let mut frames = vec![
            vec![16, 20, 20],
            vec![8, 8, 8],
            vec![8, 8, 8],
            vec![21, 24, 24],
            vec![8, 8, 8],
            vec![20, 20, 20],
        ];
        assert_eq!(owner(&frames, 0), 1);
        frames[4][1] = 9;
        assert_eq!(owner(&frames, 0), 0);
    }
}
