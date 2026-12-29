//! Measure dependencies by withdrawing disjoint groups of actors while the camera is fixed.
use super::{
    actors::{self, Selection},
    capture::{digest, save},
    color,
    display::{Display, GLOW},
    files::Component,
    frames::Samples,
    history::Trial,
    player::Player,
    view::require_view,
};
use crate::{
    client_receipt::Actor,
    install::sha,
    render_filter::{Filter, Hits, Item},
};
use anyhow::{Context, Result, ensure};
use flate2::{Compression, write::ZlibEncoder};
use serde_json::{Value, json};
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};

const STRIDE: u32 = 8;
fn omissions(n: usize) -> Result<Vec<Vec<u16>>> {
    ensure!((1..=1024).contains(&n), "No measurable cast");
    let all: Vec<_> = (1..=n as u16).collect();
    let mut result = vec![vec![], all.clone()];
    for bit in 0..=n.ilog2() {
        let (yes, no) = all.iter().copied().partition(|id| id >> bit & 1 == 1);
        result.push(yes);
        result.push(no);
    }
    result.push(all);
    result.push(vec![]);
    Ok(result)
}
#[derive(Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
enum Study {
    Unchanged,
    Swap,
    Forward,
    Reverse,
    Watch,
    Shift,
    Only,
    Steady,
    Free,
}

impl Study {
    fn every(self) -> bool {
        matches!(
            self,
            Self::Watch | Self::Shift | Self::Only | Self::Steady | Self::Free
        )
    }
    fn passes(self, n: usize) -> Result<Vec<Vec<u16>>> {
        ensure!((1..=248).contains(&n), "Unexpected study population");
        match self {
            Self::Swap => {
                ensure!(n >= 4, "Need three pairs of omission groups");
                let mut sets = omissions(n)?;
                sets.swap(2, 6);
                sets.swap(3, 7);
                Ok(sets)
            }
            Self::Unchanged => Ok(vec![vec![]; 4 + 2 * (n.ilog2() as usize + 1)]),
            Self::Watch | Self::Shift | Self::Only | Self::Steady | Self::Free => {
                ensure!(n == 153, "Unexpected control size");
                let mut sets = vec![vec![]; 153];
                let actors: &[(usize, u16)] = match self {
                    Self::Only => &[(48, 3)],
                    Self::Steady => &[],
                    Self::Free => &[(16, 1), (32, 2)],
                    _ => &[(16, 1), (32, 2), (48, 3), (64, 4), (96, 7)],
                };
                for &(step, id) in actors {
                    let pos = if self == Self::Shift { step + 21 } else { step };
                    sets[pos].push(id);
                }
                Ok(sets)
            }
            Self::Forward | Self::Reverse => {
                let mut sets = vec![vec![], vec![]];
                for i in 1..=n {
                    let member = if self == Self::Forward { i } else { n + 1 - i };
                    sets.push(vec![member as u16]);
                    sets.push(vec![]);
                }
                sets.extend([vec![], vec![]]);
                Ok(sets)
            }
        }
    }
}

fn background_sample(study: Option<Study>, passes: usize) -> usize {
    if study.is_some_and(Study::every) {
        (passes - 2) % STRIDE as usize
    } else {
        1
    }
}

pub(super) struct Probes<'a> {
    root: PathBuf,
    component: Component,
    display: Option<&'a Display>,
    selection: Option<&'a Selection>,
    filter: Option<Filter<'a>>,
    items: Vec<Item>,
    states: Hits,
    camera: Option<&'a [f64; 6]>,
    first: u32,
    extended: bool,
    practice: bool,
    study: Option<Study>,
    seen_textures: Vec<usize>,
    pub inventory: Vec<Actor>,
    enabled: Vec<Actor>,
    hidden: Vec<Actor>,
    excluded: Vec<u16>,
    plan: Vec<Vec<u16>>,
    passes: Vec<Value>,
    colors: Vec<Vec<u8>>,
    primary: Option<Value>,
    depth: Vec<u8>,
    background: Vec<u8>,
}
impl<'a> Probes<'a> {
    pub fn new(
        p: &Player,
        folder: &Path,
        display: Option<&'a Display>,
        selection: Option<&'a Selection>,
        camera: Option<&'a [f64; 6]>,
        practice: bool,
        trial: Trial,
    ) -> Result<Self> {
        let study = match trial {
            Trial::HoldSwap => Some(Study::Swap),
            Trial::HoldWatch => Some(Study::Watch),
            Trial::HoldShift => Some(Study::Shift),
            Trial::HoldOnly => Some(Study::Only),
            Trial::HoldSteady => Some(Study::Steady),
            Trial::HoldFree => Some(Study::Free),
            Trial::HoldRepeat => Some(Study::Unchanged),
            Trial::HoldSingles => Some(Study::Forward),
            Trial::HoldReverse => Some(Study::Reverse),
            _ => None,
        };
        ensure!(
            study.is_none()
                || (selection.is_none()
                    && !practice
                    && camera.is_some()
                    && std::env::var_os("REPLAYLAB_DIAGNOSTICS").is_some()),
            "Expected a standalone scene control"
        );
        let component = actors::layout(p)?;
        let first = if camera.is_some() || practice && display.is_some() {
            72
        } else {
            40
        };
        fs::create_dir(folder.join("depth"))?;
        Ok(Self {
            root: folder.to_owned(),
            component,
            display,
            selection,
            filter: selection.map(Selection::filter),
            items: vec![],
            states: Hits::new(),
            camera,
            first,
            extended: p.rt.host.files.extended,
            practice,
            study,
            seen_textures: vec![],
            inventory: vec![],
            enabled: vec![],
            hidden: vec![],
            excluded: vec![],
            plan: vec![],
            passes: vec![],
            colors: vec![],
            primary: None,
            depth: vec![],
            background: vec![],
        })
    }
    fn stride(&self) -> u32 {
        if self.study.is_some_and(Study::every) {
            1
        } else {
            STRIDE
        }
    }
    fn check(&self) -> Result<()> {
        if let Some(display) = self.display {
            display.check()?;
        }
        Ok(())
    }
    pub fn source_pixels(&self) -> Option<&[u8]> {
        self.colors.first().map(Vec::as_slice)
    }
    pub fn write(&self, width: usize) -> Result<String> {
        self.check()?;
        ensure!(
            self.study.is_none()
                && self.primary.is_some()
                && self.hidden.is_empty()
                && self.plan.len() == self.passes.len(),
            "Incomplete visibility measurement"
        );
        let patches = color::patches(width, &self.colors, &self.background, &self.enabled)?;
        let mut record = json!({"schema":4,"actors":self.inventory,"passes":self.passes,"color_patches":patches});
        if self.display.is_some() {
            record["schema"] = json!(5);
            record["display"] = json!({(GLOW[0]):true,(GLOW[1]):true});
        }
        if let Some(selected) = self.selection {
            record["selection"] = json!({"classes":selected.classes,"excluded":self.excluded,"items":self.items,"states":self.states});
        }
        if self.extended {
            let glass = color::glass(&self.root, width, &self.colors, &self.enabled, &patches)?;
            if !glass.is_empty() {
                record["glass"] = json!(glass);
                record["schema"] = json!(6);
            }
        }
        if self.camera.is_some() {
            record["schema"] = json!(if self.display.is_some() { 8 } else { 7 });
        } else if self.practice && self.display.is_some() {
            record["schema"] = json!(9);
        }
        let path = self.root.join("visibility.json");
        save(&path, &record)?;
        sha(&path)
    }
}
impl Samples for Probes<'_> {
    fn last_step(&self) -> u32 {
        self.first + self.stride() * self.plan.len().saturating_sub(1) as u32
    }
    fn sampled(&self, step: u32) -> bool {
        step >= self.first && (step - self.first).is_multiple_of(self.stride())
    }
    fn is_hidden(&self, id: u16) -> bool {
        self.hidden.iter().any(|a| a.entity == id)
            || self.items.iter().any(|m| m.entity == id && m.excluded)
    }
    fn begin(&mut self, p: &Player, step: u32) -> Result<()> {
        ensure!(self.hidden.is_empty(), "Unrestored render components");
        let hits = self.selection.map(|s| s.hits(p.relative()));
        if let (Some(filter), Some(hits)) = (&self.filter, hits) {
            let items = actors::observe_items(p, filter, hits, &self.component)?;
            if step <= self.first {
                self.items = items;
                if step == self.first {
                    self.states = hits.clone();
                }
            } else {
                require_view(
                    items == self.items && *hits == self.states,
                    "Props changed during measurement",
                )?;
            }
        }
        if !self.sampled(step) {
            if let (Some(filter), Some(hits)) = (&self.filter, hits) {
                self.hidden = actors::cast(p, self.camera, false)?
                    .into_iter()
                    .filter(|a| a.drawable && !filter.actor(a, hits))
                    .collect();
            }
        } else {
            self.check()?;
            let items = actors::cast(p, self.camera, true)?;
            if step == self.first {
                self.inventory = items;
                self.enabled = self
                    .inventory
                    .iter()
                    .filter(|a| a.drawable)
                    .cloned()
                    .collect();
                self.plan = match self.study {
                    Some(study) => study.passes(self.enabled.len())?,
                    None => omissions(self.enabled.len())?,
                };
                if let (Some(filter), Some(hits)) = (&self.filter, hits) {
                    self.excluded = self
                        .enabled
                        .iter()
                        .filter(|a| !filter.actor(a, hits))
                        .map(|a| a.entity)
                        .collect();
                }
            } else {
                ensure!(items == self.inventory, "Actor state changed");
            }
            let omitted = self
                .plan
                .get(self.passes.len())
                .context("Excess visibility pass")?;
            self.hidden = self
                .enabled
                .iter()
                .enumerate()
                .filter(|(i, a)| {
                    omitted.binary_search(&(*i as u16 + 1)).is_ok()
                        || self.excluded.binary_search(&a.entity).is_ok()
                })
                .map(|(_, a)| a.clone())
                .collect();
        }
        actors::show_items(p, &self.items, &self.component, false)?;
        actors::show(p, &self.hidden, &self.component, false)
    }
    fn restore(&mut self, p: &Player) -> Result<()> {
        actors::show(p, &self.hidden, &self.component, true)?;
        actors::show_items(p, &self.items, &self.component, true)?;
        self.hidden.clear();
        Ok(())
    }
    fn measure(&mut self, p: &Player, step: u32, frame: &Value, pixels: &[u8]) -> Result<()> {
        let i = self.passes.len();
        ensure!(
            self.sampled(step)
                && step == self.first + i as u32 * self.stride()
                && self.hidden.is_empty()
                && actors::cast(p, self.camera, true)? == self.inventory,
            "Probe identity changed"
        );
        let raw = p.rt.target()?.depth(p.rt.host)?;
        self.check()?;
        let data = if i == 0 {
            self.primary = Some(frame.clone());
            self.depth = raw.clone();
            raw.clone()
        } else {
            ensure!(
                self.primary.as_ref() == Some(frame) && raw.len() == self.depth.len(),
                "Camera, replay tick or history changed"
            );
            raw.iter()
                .zip(&self.depth)
                .map(|(x, y)| x ^ y)
                .collect::<Vec<_>>()
        };
        if i == background_sample(self.study, self.plan.len()) {
            self.background = data.clone();
        }
        if i == 0 || self.study.is_none() {
            self.colors.push(pixels.to_vec());
        }
        let view = if self.study.is_some_and(Study::every) {
            let id = p.rt.target()?.depth_handle(p.rt.host)?;
            let index = if let Some(i) = self.seen_textures.iter().position(|v| *v == id) {
                i
            } else {
                self.seen_textures.push(id);
                self.seen_textures.len() - 1
            };
            let initial = &self.colors[0];
            ensure!(
                initial.len() == pixels.len() && pixels.len() == raw.len(),
                "Unexpected readback size"
            );
            let mut buckets = [[0u64; 4]; 2];
            for (((base, next), d), f) in initial
                .chunks_exact(4)
                .zip(pixels.chunks_exact(4))
                .zip(raw.chunks_exact(4))
                .zip(self.depth.chunks_exact(4))
            {
                let k = usize::from(d[..3] != f[..3]);
                let strongest = (0..3).map(|i| base[i].abs_diff(next[i])).max().unwrap();
                buckets[k][0] += 1;
                buckets[k][1] += u64::from(strongest > 0);
                buckets[k][2] += u64::from(strongest > 16);
                buckets[k][3] += u64::from(strongest);
            }
            Some(json!({"surface":index,"color":digest(pixels),"groups":buckets}))
        } else {
            None
        };
        if i >= self.plan.len() - 2 {
            let same = if i + 1 == self.plan.len() {
                data.chunks_exact(4).all(|d| d[..3] == [0; 3])
            } else {
                data.len() == self.background.len()
                    && data
                        .chunks_exact(4)
                        .zip(self.background.chunks_exact(4))
                        .all(|(a, b)| a[..3] == b[..3])
            };
            if !same && std::env::var_os("REPLAYLAB_DIAGNOSTICS").is_some() {
                let path = self.root.join("depth").join(format!("{i}.z"));
                let mut compressor =
                    ZlibEncoder::new(File::create_new(&path)?, Compression::fast());
                compressor.write_all(&data)?;
                compressor.finish()?;
                save(
                    &self.root.join("unstable.json"),
                    &json!({
                        "status":"held","frame":frame,"passes":self.passes,"step":step,"actors":self.enabled,
                        "study":self.study,"last":{"view":view,"step":step,"removed":self.plan[i],"z_sha256":sha(&path)?,"d24s8_sha256":digest(&raw)},
                        "labels_produced":false
                    }),
                )?;
            }
            require_view(same, "Scene depth did not repeat")?;
        }
        let path = self.root.join("depth").join(format!("{i}.z"));
        let mut compressor = ZlibEncoder::new(File::create_new(&path)?, Compression::fast());
        compressor.write_all(&data)?;
        compressor.finish()?;
        let mut sample = json!({"step":step,"removed":self.plan[i],"z_sha256":sha(&path)?,"d24s8_sha256":digest(&raw)});
        if self.study.is_some() {
            if let Some(view) = view {
                sample["view"] = view;
            } else {
                sample["color_sha256"] = json!(digest(pixels));
            }
        }
        self.passes.push(sample);
        if let Some(study) = self.study
            && self.passes.len() == self.plan.len()
        {
            ensure!(
                self.plan == study.passes(self.enabled.len())?,
                "Changed study sequence"
            );
            save(
                &self.root.join("unstable.json"),
                &json!({"status":"held","frame":frame,"passes":self.passes,"step":step,"actors":self.enabled,"labels_produced":false,"study":study}),
            )?;
            require_view(false, "Repeated scene control only")?;
        }
        Ok(())
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn moved_pair_preserves_all_other_measurements() -> Result<()> {
        assert!(Study::Swap.passes(3).is_err());
        let ordinary = omissions(153)?;
        let swapped = Study::Swap.passes(153)?;
        assert_eq!(swapped.len(), ordinary.len());
        for (i, group) in swapped.iter().enumerate() {
            let expected = match i {
                2 | 3 => i + 4,
                6 | 7 => i - 4,
                _ => i,
            };
            assert_eq!(group, &ordinary[expected]);
        }
        Ok(())
    }

    #[test]
    fn every_draw_control_repeats_the_same_phase_without_omissions() -> Result<()> {
        for study in [
            Study::Watch,
            Study::Shift,
            Study::Only,
            Study::Steady,
            Study::Free,
        ] {
            let plan = study.passes(153)?;
            let reference = background_sample(Some(study), plan.len());
            for (start, end) in [(reference, plan.len() - 2), (0, plan.len() - 1)] {
                assert!(start < 8 && start < end);
                assert_eq!(start % 8, end % 8);
                assert!(plan[start].is_empty() && plan[end].is_empty());
            }
        }
        for study in [Study::Unchanged, Study::Forward, Study::Reverse] {
            assert_eq!(background_sample(Some(study), study.passes(153)?.len()), 1);
        }
        Ok(())
    }

    #[test]
    fn every_drawable_body_gets_one_code_and_two_controls() -> Result<()> {
        for n in [1usize, 2, 3, 4, 5, 12, 16, 63, 64, 127, 254, 1024] {
            let plan = omissions(n)?;
            assert_eq!(plan[0], plan[plan.len() - 1]);
            assert_eq!(background_sample(None, plan.len()), 1);
            assert_eq!(plan[1], plan[plan.len() - 2]);
            for id in 1..=n as u16 {
                let mut code = 0;
                for (bit, pair) in plan[2..plan.len() - 2].chunks_exact(2).enumerate() {
                    assert_ne!(pair[0].contains(&id), pair[1].contains(&id));
                    if pair[0].contains(&id) {
                        code |= 1 << bit;
                    }
                }
                assert_eq!(id, code);
            }
        }
        assert!(omissions(0).is_err());
        assert!(omissions(1025).is_err());
        Ok(())
    }
}
