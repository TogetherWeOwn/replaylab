use crate::{
    client_depth::Mask,
    client_pairs::UnusableView,
    client_receipt::{Actor, ColorPatch, Proof},
    dataset,
};
use anyhow::{Result, ensure};
use image::RgbaImage;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

type Point = (u32, u32);
type Region = BTreeSet<Point>;

const WEAK: u32 = 377425891;
const NORMAL: u32 = 1747206880;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Clip {
    entity: u16,
    sha256: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Addition {
    pub entity: u16,
    opaque_bbox: [u32; 4],
    added_pixels: usize,
}

pub(crate) fn specimen(a: &Actor) -> bool {
    a.drawable
        && a.kind == "CNPC_TrooperNeutral"
        && a.team == 4
        && matches!(a.token, Some(WEAK | NORMAL))
        && a.model.as_deref() == Some("models/npc_units/neutral_specimens/neutral_specimen_01.vmdl")
}

fn neighbours((x, y): Point) -> [Point; 4] {
    [
        (x.wrapping_sub(1), y),
        (x + 1, y),
        (x, y.wrapping_sub(1)),
        (x, y + 1),
    ]
}

pub(crate) fn components(mut points: Region, minimum: usize) -> Vec<Region> {
    let mut result = Vec::new();
    while let Some(first) = points.pop_first() {
        let mut group = Region::from([first]);
        let mut stack = vec![first];
        while let Some(point) = stack.pop() {
            for next in neighbours(point) {
                if points.remove(&next) {
                    group.insert(next);
                    stack.push(next);
                }
            }
        }
        if group.len() >= minimum {
            result.push(group);
        }
    }
    result
}

fn follows(frames: &[&[u8]], omitted: &[bool], offset: usize) -> bool {
    let mut channel = offset;
    let mut contrast = 0;
    for k in [offset, offset + 1, offset + 2] {
        let delta = frames[0][k].saturating_sub(frames[1][k]);
        if delta > contrast {
            contrast = delta;
            channel = k;
        }
    }
    if contrast < 12 {
        return false;
    }
    let (mut included, mut hidden) = (u8::MAX, 0);
    for (frame, &absent) in frames.iter().zip(omitted) {
        if absent {
            hidden = hidden.max(frame[channel]);
        } else {
            included = included.min(frame[channel]);
        }
    }
    included.saturating_sub(hidden) >= 12
}

fn track(
    path: &Path,
    sample: &Clip,
    patch: &ColorPatch,
    omitted: &[bool],
    photo: &RgbaImage,
    ids: &Mask,
) -> Result<Region> {
    let [l, t, r, b] = patch.bbox;
    let pad = photo.width() / 320;
    let (left, top) = (l.saturating_sub(pad), t.saturating_sub(pad));
    let right = (r + pad).min(photo.width());
    let bottom = (b + pad).min(photo.height());
    let stride = ((right - left) * (bottom - top) * 4) as usize;
    let meta = path.symlink_metadata()?;
    ensure!(
        meta.is_file() && meta.len() == (stride * omitted.len()) as u64,
        "Wrong glass sample size"
    );
    let bytes = fs::read(path)?;
    ensure!(
        bytes.len() == stride * omitted.len()
            && format!("{:x}", Sha256::digest(&bytes)) == sample.sha256,
        "Changed glass sample"
    );
    let frames: Vec<_> = bytes.chunks_exact(stride).collect();
    let mut tracked = Region::new();
    for y in top..bottom {
        for x in left..right {
            let at = (4 * ((y - top) * (right - left) + x - left)) as usize;
            ensure!(
                frames[0][at..at + 4] == photo[(x, y)].0,
                "Glass sample belongs to another frame"
            );
            if ids[(x, y)][0] == 0 && follows(&frames, omitted, at) {
                tracked.insert((x, y));
            }
        }
    }
    Ok(tracked)
}

struct Measurement {
    surfaces: Vec<Region>,
    all_attached: bool,
    contact_count: usize,
    neighbours: BTreeSet<u16>,
}

fn measure(
    tracked: Region,
    patch: &ColorPatch,
    ids: &Mask,
    opaque_pixels: u64,
) -> Result<Measurement> {
    let pad = ids.width() / 320;
    let minimum = (pad * pad) as usize;
    let surfaces = components(tracked, minimum);
    let mut core = Region::new();
    let mut contacts = Region::new();
    let mut all_attached = true;
    let mut adjacent = BTreeSet::new();
    for surface in &surfaces {
        let mut contact = Region::new();
        for &(x, y) in surface {
            for (u, v) in neighbours((x, y)) {
                if let Some(pixel) = ids.get_pixel_checked(u, v).filter(|pixel| pixel[0] != 0) {
                    if pixel[0] == patch.entity {
                        contact.insert((u, v));
                    } else {
                        adjacent.insert(pixel[0]);
                    }
                }
            }
            let clear = (y.saturating_sub(pad - 1)..(y + pad).min(ids.height())).all(|v| {
                (x.saturating_sub(pad - 1)..(x + pad).min(ids.width())).all(|u| ids[(u, v)][0] == 0)
            });
            if clear {
                core.insert((x, y));
            }
        }
        all_attached &= contact.len() >= pad as usize;
        contacts.extend(contact);
    }
    let mut pixels = 0;
    let mut bounds = [ids.width(), ids.height(), 0, 0];
    for (x, y) in components(core, minimum).into_iter().flatten() {
        pixels += 1;
        bounds = [
            bounds[0].min(x),
            bounds[1].min(y),
            bounds[2].max(x + 1),
            bounds[3].max(y + 1),
        ];
    }
    ensure!(
        pixels > 0 && pixels == patch.pixels && bounds == patch.bbox,
        "Glass did not reproduce the measured color patch"
    );
    ensure!(
        opaque_pixels < u64::from(pad) || !contacts.is_empty(),
        "Detached glass"
    );
    Ok(Measurement {
        surfaces,
        all_attached,
        contact_count: contacts.len(),
        neighbours: adjacent,
    })
}

pub(crate) fn restore(
    folder: &Path,
    proof: &Proof,
    photo: &RgbaImage,
    ids: &mut Mask,
) -> Result<Vec<Addition>> {
    let samples = proof.glass.as_deref().unwrap_or_default();
    let files = fs::read_dir(folder)?.try_fold(0, |count, entry| {
        let name = entry?.file_name();
        let name = name.to_string_lossy();
        Ok::<_, std::io::Error>(
            count + usize::from(name.starts_with("glass-") && name.ends_with(".rgba")),
        )
    })?;
    ensure!(files == samples.len(), "Wrong number of glass samples");
    if samples.is_empty() {
        return Ok(vec![]);
    }
    let active: Vec<_> = proof.actors.iter().filter(|a| a.drawable).collect();
    let mut expected: Vec<_> = proof
        .color_patches
        .as_deref()
        .unwrap_or_default()
        .iter()
        .filter_map(|patch| {
            active
                .iter()
                .position(|a| a.entity == patch.entity && specimen(a))
                .map(|i| (patch, i))
        })
        .collect();
    if expected.len() != samples.len() {
        expected.retain(|&(_, i)| active[i].token == Some(WEAK));
    }
    ensure!(
        expected.len() == samples.len(),
        "Unmatched Specimen evidence"
    );
    let opaque = dataset::bounds(ids);
    let mut measurements = Vec::with_capacity(samples.len());
    let mut pending = BTreeMap::new();
    for (sample, (patch, i)) in samples.iter().zip(expected) {
        let entity = patch.entity;
        ensure!(sample.entity == entity, "Mismatched glass actor");
        let ordinal = (i + 1) as u16;
        let omitted: Vec<_> = proof
            .passes
            .iter()
            .map(|p| p.removed.contains(&ordinal))
            .collect();
        let tracked = track(
            &folder.join(format!("glass-{entity}.rgba")),
            sample,
            patch,
            &omitted,
            photo,
            ids,
        )?;
        let opaque_pixels = opaque.get(&entity).map_or(0, |&(_, n)| n);
        let measurement = measure(tracked, patch, ids, opaque_pixels)?;
        for &point in measurement.surfaces.iter().flatten() {
            ensure!(
                pending.insert(point, entity).is_none(),
                "Overlapping glass samples"
            );
        }
        measurements.push((patch, measurement));
    }

    let mut shared_edge = false;
    let mut other_actor = None;
    for (_, measurement) in &measurements {
        for &other in &measurement.neighbours {
            ensure!(
                active.iter().any(|actor| actor.entity == other),
                "Glass touches an unverified actor"
            );
            if !measurements.iter().any(|(patch, _)| patch.entity == other) {
                other_actor = Some(other);
            }
            shared_edge = true;
        }
    }
    let mut additions = Vec::new();
    for (patch, measurement) in measurements {
        let entity = patch.entity;
        let &(opaque_bbox, opaque_pixels) = opaque.get(&entity).ok_or_else(|| {
            UnusableView(format!("Specimen {entity} has color but no visible body"))
        })?;
        ensure!(
            opaque_pixels >= u64::from(ids.width() / 320),
            UnusableView(format!(
                "Specimen {entity} has too few visible pixels to verify glass"
            ))
        );
        ensure!(
            measurement.contact_count >= (ids.width() / 320) as usize,
            UnusableView(format!(
                "Specimen {entity} has too little contact with its glass"
            ))
        );
        let [left, top, right, bottom] = opaque_bbox;
        let [l, t, r, b] = patch.bbox;
        let upper = l < right && r > left && b > top && t < bottom && b - top <= (bottom - top) / 2;
        if measurement.surfaces.len() > 1 {
            let rims = measurement
                .surfaces
                .iter()
                .filter(|surface| {
                    surface
                        .iter()
                        .any(|&(x, y)| x < left || x >= right || y < top || y >= bottom)
                })
                .count();
            ensure!(
                upper && measurement.all_attached && rims == 1,
                UnusableView(format!("Specimen {entity} has disconnected glass"))
            );
        } else {
            ensure!(
                upper,
                UnusableView(format!(
                    "Specimen {entity} has glass outside the upper body"
                ))
            );
        }
        additions.push(Addition {
            entity,
            opaque_bbox,
            added_pixels: measurement.surfaces.iter().map(Region::len).sum(),
        });
    }
    if let Some(other) = other_actor {
        return Err(UnusableView(format!("Glass touches measured actor {other}")).into());
    }
    ensure!(
        !shared_edge,
        UnusableView("Glass touches another measured Specimen".into())
    );
    for (point, entity) in pending {
        ids[point][0] = entity;
    }
    Ok(additions)
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{Luma, Rgba};
    use serde_json::json;

    #[test]
    fn a_hidden_specimen_holds_only_a_view_with_intact_samples() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let mut photo = RgbaImage::new(320, 180);
        let mut ids = Mask::new(320, 180);
        for y in 21..30 {
            ids[(40, y)] = Luma([43]);
            ids[(41, y)] = Luma([43]);
        }
        let omitted = [
            vec![],
            vec![1, 2],
            vec![1],
            vec![2],
            vec![2],
            vec![1],
            vec![1, 2],
            vec![],
        ];
        let mut passes = vec![];
        for (i, removed) in omitted.iter().enumerate() {
            passes.push(json!({"step":72+i*8,"removed":removed,"z_sha256":"a","d24s8_sha256":"b"}));
        }
        let mut actors = vec![];
        let mut patches = vec![];
        let mut samples = vec![];
        for (i, x) in [20, 40].into_iter().enumerate() {
            let entity = 42 + i;
            actors.push(json!({"entity":entity,"kind":"CNPC_TrooperNeutral",
                "team":4,"serial":7,"token":377425891,"origin":[0.,0.,0.],"drawable":true,
                "model":"models/npc_units/neutral_specimens/neutral_specimen_01.vmdl"}));
            patches.push(json!({"entity":entity,"pixels":4,"bbox":[x,19,x+2,21]}));
            for y in 19..21 {
                for u in x..x + 2 {
                    photo[(u, y)] = Rgba([80, 20, 0, 255]);
                }
            }
            let mut colors = vec![];
            for removed in &omitted {
                for y in 18..22 {
                    for u in x - 1..x + 3 {
                        colors.extend(if removed.contains(&(i + 1)) {
                            [0; 4]
                        } else {
                            photo[(u, y)].0
                        });
                    }
                }
            }
            fs::write(temp.path().join(format!("glass-{entity}.rgba")), &colors)?;
            samples.push(json!({"entity":entity,"sha256":format!("{:x}",Sha256::digest(&colors))}));
        }
        let mut record = json!({"schema":7,"passes":passes,"actors":actors,"color_patches":patches,"glass":samples});
        let held = |input: &serde_json::Value| -> Result<bool> {
            let proof: Proof = serde_json::from_value(input.clone())?;
            let mut mask = ids.clone();
            let err = restore(temp.path(), &proof, &photo, &mut mask)
                .err()
                .expect("view rejected");
            assert_eq!(mask, ids);
            Ok(err.is::<crate::client_pairs::UnusableView>())
        };
        assert!(held(&record)?);
        let mut adjacent = ids.clone();
        for y in 21..30 {
            adjacent[(20, y)] = Luma([42]);
            adjacent[(21, y)] = Luma([42]);
        }
        adjacent[(19, 20)] = Luma([42]);
        adjacent[(39, 20)] = Luma([43]);
        let check = |input: &serde_json::Value, neighbour: u16| -> Result<bool> {
            let proof: Proof = serde_json::from_value(input.clone())?;
            let mut mask = adjacent.clone();
            mask[(22, 20)] = Luma([neighbour]);
            let original = mask.clone();
            let err = restore(temp.path(), &proof, &photo, &mut mask)
                .err()
                .expect("shared edge rejected");
            assert_eq!(mask, original);
            if err.is::<UnusableView>() && neighbour == 43 {
                assert_eq!(err.to_string(), "Glass touches another measured Specimen");
            } else if err.is::<UnusableView>() {
                assert_eq!(err.to_string(), "Glass touches measured actor 54");
            }
            Ok(err.is::<UnusableView>())
        };
        assert!(check(&record, 43)?);
        assert!(!check(&record, 54)?);
        let mut known = record.clone();
        known["actors"].as_array_mut().unwrap().push(json!({
            "entity":54,"kind":"CNPC_FamiliarHelper","team":2,"serial":5,
            "origin":[0.,0.,0.],"drawable":true,
            "model":"models/abilities/familiar/familiar_helper_npc.vmdl"
        }));
        assert!(check(&known, 54)?);
        known["actors"][2]["drawable"] = json!(false);
        assert!(!check(&known, 54)?);
        known["actors"][2]["drawable"] = json!(true);
        known["glass"][1]["sha256"] = json!("broken");
        assert!(!check(&known, 54)?);
        let mut bad_later = record.clone();
        bad_later["glass"][1]["sha256"] = json!("broken");
        assert!(!check(&bad_later, 43)?);
        bad_later = record.clone();
        bad_later["color_patches"][1]["pixels"] = json!(3);
        assert!(!check(&bad_later, 43)?);
        let mut mixed = record.clone();
        mixed["actors"][1]["token"] = json!(1747206880);
        assert!(held(&mixed)?);
        let mut wrong_count = mixed.clone();
        wrong_count["color_patches"][1]["pixels"] = json!(3);
        assert!(!held(&wrong_count)?);
        let mut swapped = record.clone();
        swapped["glass"][1]["entity"] = json!(42);
        assert!(!held(&swapped)?);
        let path = temp.path().join("glass-43.rgba");
        let saved = temp.path().join("saved");
        fs::rename(&path, &saved)?;
        mixed["glass"].as_array_mut().unwrap().pop();
        assert!(held(&mixed)?);
        mixed["actors"][0]["token"] = json!(1747206880);
        assert!(!held(&mixed)?);
        fs::rename(&saved, &path)?;
        let mut damaged = fs::read(&path)?;
        damaged[0] ^= 1;
        fs::write(path, &damaged)?;
        assert!(!held(&record)?);
        record["glass"][1]["sha256"] = json!(format!("{:x}", Sha256::digest(&damaged)));
        assert!(!held(&record)?);
        Ok(())
    }

    #[test]
    fn one_rim_can_extend_the_body_with_an_attached_inner_reflection() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let mut photo = RgbaImage::new(640, 360);
        let mut opaque = Mask::new(640, 360);
        opaque[(120, 50)] = Luma([42]);
        opaque[(139, 67)] = Luma([42]);
        for x in 124..128 {
            for y in 46..53 {
                photo[(x, y)] = Rgba([80, 20, 0, 255]);
            }
            opaque[(x, 53)] = Luma([42]);
        }
        for x in 131..134 {
            for y in 56..61 {
                photo[(x, y)] = Rgba([80, 20, 0, 255]);
            }
        }
        opaque[(131, 60)] = Luma([42]);
        opaque[(132, 60)] = Luma([42]);
        let mut colors = vec![];
        let mut passes = vec![];
        for (i, hidden) in [false, true, true, false, true, false]
            .into_iter()
            .enumerate()
        {
            for y in 44..61 {
                for x in 122..136 {
                    colors.extend(if hidden { [0; 4] } else { photo[(x, y)].0 });
                }
            }
            let removed: Vec<_> = if hidden { vec![1] } else { vec![] };
            passes.push(json!({"step":72+i*8,"removed":removed,"z_sha256":"a","d24s8_sha256":"b"}));
        }
        fs::write(temp.path().join("glass-42.rgba"), &colors)?;
        let mut record = json!({
            "schema":7, "passes":passes,
            "actors":[{"entity":42,"kind":"CNPC_TrooperNeutral","token":1747206880,"team":4,"serial":7,
            "model":"models/npc_units/neutral_specimens/neutral_specimen_01.vmdl","origin":[0.,0.,0.],"drawable":true}],
            "color_patches":[{"entity":42,"pixels":33,"bbox":[124,46,134,59]}],
            "glass":[{"entity":42,"sha256":format!("{:x}",Sha256::digest(&colors))}]
        });
        let run = |value: &serde_json::Value, base: &Mask| -> Result<Mask> {
            let proof: Proof = serde_json::from_value(value.clone())?;
            let mut ids = base.clone();
            let result = restore(temp.path(), &proof, &photo, &mut ids);
            if result.is_err() {
                assert_eq!(&ids, base);
            }
            let additions = result?;
            assert_eq!(additions[0].opaque_bbox, [120, 50, 140, 68]);
            assert_eq!(additions[0].added_pixels, 41);
            Ok(ids)
        };
        let merged = run(&record, &opaque)?;
        assert_eq!(dataset::bounds(&merged)[&42].0, [120, 46, 140, 68]);
        assert_eq!(merged[(133, 60)][0], 42);
        assert_eq!(merged[(129, 55)][0], 0);
        let mut two_edges = opaque.clone();
        two_edges[(139, 67)] = Luma([0]);
        two_edges[(132, 67)] = Luma([42]);
        assert!(run(&record, &two_edges).unwrap_err().is::<UnusableView>());
        let mut low = opaque.clone();
        low[(139, 67)] = Luma([0]);
        low[(139, 66)] = Luma([42]);
        assert!(run(&record, &low).unwrap_err().is::<UnusableView>());
        let mut one_contact = opaque.clone();
        one_contact[(131, 60)] = Luma([0]);
        assert!(run(&record, &one_contact).unwrap_err().is::<UnusableView>());
        one_contact[(131, 60)] = Luma([54]);
        assert!(!run(&record, &one_contact).unwrap_err().is::<UnusableView>());
        for (key, value) in [
            ("kind", json!("CNPC_Trooper")),
            ("team", json!(2)),
            ("model", json!("other.vmdl")),
            ("token", json!(2124493431)),
        ] {
            let mut changed = record.clone();
            changed["actors"][0][key] = value;
            assert!(!run(&changed, &opaque).unwrap_err().is::<UnusableView>());
        }
        record["actors"][0]["token"] = json!(377425891);
        assert_eq!(run(&record, &opaque)?, merged);
        record["color_patches"][0]["pixels"] = json!(24);
        assert!(!run(&record, &two_edges).unwrap_err().is::<UnusableView>());
        Ok(())
    }

    #[test]
    fn only_a_repeated_surface_attached_to_the_correct_body_extends_the_mask() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let path = temp.path().join("glass-42.rgba");
        let mut photo = RgbaImage::new(640, 360);
        let mut opaque = Mask::new(640, 360);
        for y in 50..90 {
            for x in 120..132 {
                if y >= 55 || x == 120 || x == 131 {
                    opaque[(x, y)] = Luma([42]);
                }
            }
        }
        for y in 45..55 {
            for x in 123..if y == 54 { 126 } else { 129 } {
                photo[(x, y)] = Rgba([80, 20, 0, 255]);
            }
        }
        let mut colors = vec![];
        let mut passes = vec![];
        for (i, hidden) in [false, true, true, false, true, false]
            .into_iter()
            .enumerate()
        {
            for y in 43..56 {
                for x in 121..131 {
                    let mut pixel = photo[(x, y)].0;
                    if hidden {
                        pixel[0] = 0;
                    }
                    colors.extend(pixel);
                }
            }
            let removed: Vec<_> = if hidden { vec![1] } else { vec![] };
            passes.push(json!({"step":40+i*8,"removed":removed,"z_sha256":"a","d24s8_sha256":"b"}));
        }
        fs::write(&path, &colors)?;
        let mut record = json!({
            "schema":6, "passes":passes,
            "actors":[{"entity":42,"kind":"CNPC_TrooperNeutral","token":377425891,"team":4,"serial":7,
            "model":"models/npc_units/neutral_specimens/neutral_specimen_01.vmdl","origin":[0.,0.,0.],"drawable":true}],
            "color_patches":[{"entity":42,"pixels":54,"bbox":[123,45,129,54]}],
            "glass":[{"entity":42,"sha256":format!("{:x}",Sha256::digest(&colors))}]
        });
        let run = |value: &serde_json::Value, base: &Mask| -> Result<Mask> {
            let proof: Proof = serde_json::from_value(value.clone())?;
            let mut ids = base.clone();
            let parts = restore(temp.path(), &proof, &photo, &mut ids)?;
            assert_eq!(parts.len(), 1);
            assert_eq!(parts[0].added_pixels, 57);
            Ok(ids)
        };
        let merged = run(&record, &opaque)?;
        assert_eq!(dataset::bounds(&merged)[&42].0, [120, 45, 132, 90]);
        assert_eq!(merged[(122, 45)][0], 0);
        let mut cropped = opaque.clone();
        for y in 56..90 {
            for x in 120..132 {
                cropped[(x, y)] = Luma([0]);
            }
        }
        let held = run(&record, &cropped).unwrap_err();
        assert!(held.is::<UnusableView>());
        assert_eq!(
            held.to_string(),
            "Specimen 42 has glass outside the upper body"
        );
        let mut bad = record.clone();
        bad["color_patches"][0]["pixels"] = json!(53);
        assert!(!run(&bad, &cropped).unwrap_err().is::<UnusableView>());
        let mut split = opaque.clone();
        for y in 45..54 {
            split[(126, y)] = Luma([42]);
        }
        let mut pieces = record.clone();
        pieces["color_patches"][0]["pixels"] = json!(27);
        assert!(run(&pieces, &split).unwrap_err().is::<UnusableView>());
        assert!(!run(&record, &split).unwrap_err().is::<UnusableView>());
        let mut wrong_actor = split.clone();
        wrong_actor[(126, 53)] = Luma([54]);
        assert!(!run(&pieces, &wrong_actor).unwrap_err().is::<UnusableView>());
        let mut sliver = Mask::new(640, 360);
        sliver[(124, 55)] = Luma([42]);
        assert!(run(&record, &sliver).unwrap_err().is::<UnusableView>());
        let mut wrong_count = record.clone();
        wrong_count["color_patches"][0]["pixels"] = json!(53);
        assert!(!run(&wrong_count, &sliver).unwrap_err().is::<UnusableView>());
        let mut other = opaque.clone();
        other[(124, 55)] = Luma([54]);
        assert!(run(&record, &other).is_err());
        let mut detached = opaque.clone();
        for x in 122..130 {
            detached[(x, 55)] = Luma([0]);
        }
        assert!(!run(&record, &detached).unwrap_err().is::<UnusableView>());
        let mut thin = detached.clone();
        thin[(124, 55)] = Luma([42]);
        let held = run(&record, &thin).unwrap_err();
        assert!(held.is::<UnusableView>());
        assert_eq!(
            held.to_string(),
            "Specimen 42 has too little contact with its glass"
        );
        assert!(!run(&bad, &thin).unwrap_err().is::<UnusableView>());
        for (pointer, value) in [
            ("/actors/0/token", json!(77)),
            ("/color_patches/0/pixels", json!(53)),
            ("/glass/0/entity", json!(41)),
            ("/glass/0/sha256", json!("different")),
        ] {
            let mut changed = record.clone();
            *changed.pointer_mut(pointer).unwrap() = value;
            assert!(run(&changed, &opaque).is_err());
        }
        let stride = colors.len() / 6;
        colors.copy_within(0..stride, stride * 4);
        fs::write(path, &colors)?;
        assert!(!run(&record, &cropped).unwrap_err().is::<UnusableView>());
        assert!(!run(&pieces, &split).unwrap_err().is::<UnusableView>());
        assert!(!run(&record, &sliver).unwrap_err().is::<UnusableView>());
        assert!(run(&record, &opaque).is_err());
        record["glass"][0]["sha256"] = json!(format!("{:x}", Sha256::digest(&colors)));
        assert!(run(&record, &opaque).is_err());
        Ok(())
    }
}
