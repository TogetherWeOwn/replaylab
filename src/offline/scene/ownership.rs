use crate::engine::display::Display;
use anyhow::{Result, ensure};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

pub(super) fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

pub(super) fn channels(hdr: &[u8]) -> Result<[String; 4]> {
    ensure!(hdr.len().is_multiple_of(8), "Invalid RGBA16F stride");
    Ok(std::array::from_fn(|c| {
        let mut h = Sha256::new();
        for p in hdr.as_chunks::<8>().0 {
            h.update(&p[2 * c..2 * c + 2]);
        }
        format!("{:x}", h.finalize())
    }))
}

pub(super) fn depth(raw: &[u8], pixels: usize) -> Result<Vec<u32>> {
    ensure!(raw.len() == pixels * 8, "Invalid depth stride");
    let values = raw
        .as_chunks::<8>()
        .0
        .iter()
        .map(|p| u32::from_le_bytes(p[..4].try_into().unwrap()))
        .collect::<Vec<_>>();
    ensure!(
        values.iter().all(|&d| d <= 0x3f800000),
        "Invalid reverse depth"
    );
    Ok(values)
}

pub(super) struct Groups<'a> {
    codes: &'a [u32],
    map: BTreeMap<u32, u16>,
    pub passes: usize,
}

impl<'a> Groups<'a> {
    pub fn new(actors: usize, codes: &'a [u32]) -> Result<Self> {
        ensure!((1..65535).contains(&actors), "Invalid actor count");
        let mut map = BTreeMap::new();
        let passes = if codes.is_empty() {
            actors
        } else {
            ensure!(actors == codes.len(), "Missing actor signatures");
            for (i, &word) in codes.iter().enumerate() {
                ensure!(
                    (1..1 << 20).contains(&word)
                        && word.count_ones() == codes[0].count_ones()
                        && map.insert(word, (i + 1) as u16).is_none(),
                    "Invalid actor signatures"
                );
            }
            map.last_key_value().unwrap().0.ilog2() as usize + 1
        };
        Ok(Self { codes, map, passes })
    }
    pub fn excludes(&self, pass: usize, actor: usize) -> bool {
        if self.codes.is_empty() {
            actor == pass
        } else {
            self.codes[actor] & (1 << pass) != 0
        }
    }
    fn lookup(&self, word: u32) -> Option<u16> {
        if self.codes.is_empty() {
            u16::try_from(word).ok()
        } else {
            self.map.get(&word).copied()
        }
    }
}

#[derive(Default, Serialize, Debug)]
pub(super) struct Checks {
    nearer: usize,
    overlaps: usize,
    unowned: usize,
    outside: usize,
    foreground: usize,
    pub restored_depth: bool,
    pub restored_color: bool,
}

pub(super) struct Masks {
    pub color: Vec<u16>,
    pub depth: Vec<u16>,
    pub checks: Checks,
    pub ambiguous_color: usize,
    pub nonfinite: usize,
    pub hashes: Vec<String>,
}

pub(super) struct Omissions<'a> {
    full: &'a [u32],
    empty: &'a [u32],
    colors: &'a [u8],
    table: &'a Display,
    groups: &'a Groups<'a>,
    owners: Vec<u32>,
    visible: Vec<u32>,
    checks: Checks,
    hashes: Vec<String>,
    nonfinite: usize,
}

impl<'a> Omissions<'a> {
    pub fn new(
        full: &'a [u32],
        empty: &'a [u32],
        colors: &'a [u8],
        table: &'a Display,
        groups: &'a Groups<'a>,
    ) -> Result<Self> {
        let len = full.len();
        ensure!(
            len > 0 && len == empty.len() && len == table.pixels() && colors.len() == len * 8,
            "Mismatch in scene surface dimensions"
        );
        Ok(Self {
            full,
            empty,
            colors,
            table,
            groups,
            owners: vec![0; len],
            visible: vec![0; len],
            checks: Checks::default(),
            hashes: vec![],
            nonfinite: 0,
        })
    }

    pub fn observe(&mut self, hdr: &[u8], depth: &[u32]) -> Result<()> {
        let pass = self.hashes.len();
        ensure!(
            pass < self.groups.passes
                && hdr.len() == self.colors.len()
                && depth.len() == self.full.len(),
            "Invalid omission"
        );
        self.hashes.push(digest(hdr));
        let grouped = !self.groups.codes.is_empty();
        let stamp = if grouped { 1 << pass } else { pass as u32 + 1 };
        if depth != self.full {
            for (i, (&value, &original)) in depth.iter().zip(self.full).enumerate() {
                if value == original {
                    continue;
                }
                if value > original || (value < self.empty[i] && self.empty[i] < original) {
                    self.checks.nearer += 1;
                } else if grouped {
                    self.owners[i] |= stamp;
                } else {
                    self.checks.overlaps += usize::from(self.owners[i] != 0);
                    self.owners[i] = stamp;
                }
            }
        }
        if hdr != self.colors {
            for (i, (a, b)) in self
                .colors
                .as_chunks::<8>()
                .0
                .iter()
                .zip(hdr.as_chunks::<8>().0)
                .enumerate()
            {
                if a == b {
                    continue;
                }
                let hidden = self.table.rgb(b, i);
                self.nonfinite += usize::from(hidden.contains(&256));
                if hidden != self.table.rgb(a, i) {
                    let word = &mut self.visible[i];
                    if grouped {
                        *word |= stamp;
                    } else {
                        *word = if *word == 0 { stamp } else { u32::MAX };
                    }
                }
            }
        }
        Ok(())
    }

    pub fn decode(mut self) -> Result<Masks> {
        ensure!(
            self.hashes.len() == self.groups.passes,
            "Missing omission group"
        );
        let mut depth = vec![0; self.owners.len()];
        let mut color = vec![0; self.visible.len()];
        let mut ambiguous_color = 0;
        for (i, word) in self.owners.into_iter().enumerate() {
            let (a, b) = (self.full[i], self.empty[i]);
            self.checks.nearer += usize::from(a < b);
            if a > b {
                self.checks.foreground += 1;
                if word == 0 {
                    self.checks.unowned += 1;
                } else if let Some(id) = self.groups.lookup(word) {
                    depth[i] = id;
                } else {
                    self.checks.overlaps += 1;
                }
            } else if word != 0 {
                self.checks.outside += 1;
                if self.groups.codes.is_empty() {
                    depth[i] = word as u16;
                }
            }
            if self.visible[i] != 0 {
                if let Some(id) = self.groups.lookup(self.visible[i]) {
                    color[i] = id;
                } else {
                    ambiguous_color += 1;
                }
            }
        }
        Ok(Masks {
            color,
            depth,
            checks: self.checks,
            ambiguous_color,
            nonfinite: self.nonfinite,
            hashes: self.hashes,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn table(exposure: &[f64]) -> Result<Display> {
        let mut values = (0..255).map(|c| c as f64 + 0.5).collect::<Vec<_>>();
        let mut levels = vec![0.; 65536];
        levels[2] = 127.;
        levels[3] = -1.;
        values.extend(levels);
        values.extend_from_slice(exposure);
        Display::restore(bytemuck::cast_slice(&values), exposure.len())
    }
    fn surface(red: [u16; 8]) -> Vec<u8> {
        red.into_iter()
            .enumerate()
            .flat_map(|(i, r)| [r, 0, 0, i as u16 + 1])
            .flat_map(u16::to_le_bytes)
            .collect()
    }
    #[test]
    fn separate_depth_and_visible_color_votes_hold_ties_and_nonfinite_omissions() -> Result<()> {
        let table = table(&[1.; 8])?;
        let hdr = surface([2, 2, 2, 0, 2, 1, 0, 0]);
        let groups = Groups::new(3, &[3, 5, 6])?;
        assert!(groups.excludes(1, 2) && !groups.excludes(1, 1));
        let full = [5, 5, 5, 0, 5, 0, 0, 0];
        let mut obs = Omissions::new(&full, &[0; 8], &hdr, &table, &groups)?;
        obs.observe(
            &surface([0, 0, 2, 0, 0, 0, 0, 3]),
            &[0, 0, 5, 0, 0, 0, 0, 0],
        )?;
        obs.observe(
            &surface([0, 2, 0, 0, 0, 1, 0, 0]),
            &[0, 5, 0, 0, 0, 0, 0, 0],
        )?;
        obs.observe(
            &surface([2, 0, 0, 0, 0, 0, 0, 0]),
            &[5, 0, 0, 0, 0, 0, 0, 0],
        )?;
        let masks = obs.decode()?;
        assert_eq!(masks.color, [1, 2, 3, 0, 0, 0, 0, 0]);
        assert_eq!(masks.depth, masks.color);
        assert_eq!(
            (
                masks.ambiguous_color,
                masks.nonfinite,
                masks.checks.overlaps
            ),
            (2, 1, 1)
        );
        let groups = Groups::new(3, &[])?;
        let mut obs = Omissions::new(&full, &[0; 8], &hdr, &table, &groups)?;
        obs.observe(
            &surface([0, 2, 2, 0, 0, 0, 0, 0]),
            &[0, 5, 5, 0, 5, 0, 0, 0],
        )?;
        obs.observe(
            &surface([2, 0, 2, 0, 0, 0, 0, 0]),
            &[5, 0, 5, 0, 5, 0, 0, 0],
        )?;
        let mut third = surface([2, 2, 0, 0, 2, 1, 0, 0]);
        third[62..].copy_from_slice(&[17, 18]);
        obs.observe(&third, &[5, 5, 0, 0, 5, 0, 0, 0])?;
        let single = obs.decode()?;
        assert_eq!(single.color, masks.color);
        assert_eq!(single.ambiguous_color, 1);
        assert_eq!(single.checks.unowned, 1);
        Ok(())
    }

    #[test]
    fn reject_invalid_signatures_and_surfaces() {
        for words in [vec![0, 1], vec![3, 3], vec![2, 3], vec![1, 1 << 20]] {
            assert!(Groups::new(2, &words).is_err());
        }
        assert!(depth(&[255; 8], 1).is_err());
        assert!(depth(&[0; 8], 2).is_err());
        assert!(channels(&[0; 6]).is_err());
        assert!(Display::restore(&[0; 8], 1).is_err());
    }
}
