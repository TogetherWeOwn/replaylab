//! Select numeric free-camera requests for review, without starting the game.
use super::{BTreeMap, BTreeSet, FightView, Motion, Projection, Value, json};
use crate::{
    readout::Reading,
    replay::rear_camps::Positions,
    viewport::{StudyFrame, Viewport},
};
use anyhow::{Context, Result, ensure};
use std::{
    cmp::Reverse,
    path::{Path, PathBuf},
};

#[path = "client_selection.rs"]
mod client_selection;

#[derive(clap::Args)]
pub(crate) struct Options {
    /// Completed fight-study directory made with aligned poses and bystanders.
    study: PathBuf,
    /// New queue file for sequence or readout.
    out: PathBuf,
    #[command(flatten)]
    criteria: Criteria,
}

#[derive(clap::Args, serde::Deserialize)]
pub(super) struct Criteria {
    /// Maximum number of different encounters in each screen zone.
    #[arg(long,default_value_t=1,value_parser=clap::value_parser!(u8).range(1..=32))]
    per_zone: u8,
    /// Select only views with the neutral crossing the requested inset edge.
    #[arg(long)]
    edges_only: bool,
    /// Advance the requested pause by this many ticks. The study clock stays unchanged.
    #[arg(long,default_value_t=0,value_parser=clap::value_parser!(u32).range(0..=128))]
    pause_after: u32,
    /// Minimum tick distance between views and from excluded study ticks.
    #[arg(long,default_value_t=1,value_parser=clap::value_parser!(u32).range(1..))]
    min_gap: u32,
    /// Skip already sampled study ticks, before the pause offset.
    #[arg(long, value_delimiter = ',')]
    exclude_ticks: Vec<u32>,
}

struct Support {
    front: [u32; 4],
    samples: u32,
    partial: usize,
    uncertain: u32,
    edges: [bool; 4],
}

fn support(p: &Projection, area: Viewport) -> Result<Option<Support>> {
    let map = p
        .map_sightlines
        .as_ref()
        .context("Missing map measurements")?;
    let group = p
        .actor_sightlines
        .as_ref()
        .context("Missing actor measurements")?;
    if group.held_peers == group.peer_count {
        ensure!(
            p.measured_actor_sightlines.is_none(),
            "No measurable peer for partial comparison"
        );
        return Ok(None);
    }
    let peers = if group.held_peers > 0 {
        let measured = p
            .measured_actor_sightlines
            .as_ref()
            .context("Missing partial depth comparison")?;
        ensure!(
            measured.peer_count.checked_add(group.held_peers) == Some(group.peer_count),
            "Wrong partial actor count"
        );
        measured
    } else {
        ensure!(
            p.measured_actor_sightlines.is_none(),
            "Unexpected partial depth comparison"
        );
        group
    };
    ensure!(
        peers.held_peers == 0 && peers.consistent(map.clear_samples),
        "Inconsistent measured peers"
    );
    let samples = peers.front_samples.context("No front count")?;
    ensure!(
        (samples > 0) == peers.front_centers_xyxy_in_source.is_some(),
        "Conflicting front sample bounds"
    );
    let (samples, bounds_after) = if let Some(hits) = &p.breakable_sightlines {
        hits.check(
            map.clear_samples,
            samples,
            peers.front_centers_xyxy_in_source,
        )?;
        (
            hits.remaining_front_samples,
            hits.remaining_front_centers_xyxy_in_source,
        )
    } else {
        (samples, peers.front_centers_xyxy_in_source)
    };
    let Some(front) = bounds_after else {
        return Ok(None);
    };
    let raw = p.unbounded_xyxy.context("Missing full projection")?;
    let inset = p
        .inset_xyxy_in_source
        .context("Missing clipped projection")?;
    let clear = map
        .clear_centers_xyxy_in_source
        .context("Missing map sample bounds")?;
    let [x, y] = area.offset;
    let [w, h] = area.size;
    let bounds = [x, y, x + w, y + h];
    ensure!(
        map.step_px == Some(4)
            && front[0] <= front[2]
            && front[1] <= front[3]
            && (0..2).all(|axis| {
                let end = axis + 2;
                raw[axis] <= inset[axis] + 1e-6
                    && raw[end] >= inset[end] - 1e-6
                    && inset[axis] >= f64::from(bounds[axis]) - 1e-6
                    && inset[end] <= f64::from(bounds[end]) + 1e-6
                    && inset[axis] < inset[end]
                    && inset[axis] <= f64::from(front[axis]) + 1e-6
                    && inset[end] >= f64::from(front[end]) - 1e-6
                    && clear[axis] <= front[axis]
                    && clear[end] >= front[end]
                    && clear[axis] >= bounds[axis] + 2
                    && clear[end] <= bounds[end] - 2
                    && [axis, end]
                        .into_iter()
                        .all(|i| front[i] % 4 == 2 && clear[i] % 4 == 2)
            }),
        "Invalid projection or depth bounds"
    );
    let edges = [0, 2, 1, 3].map(|i| {
        let at_edge = if i < 2 {
            front[i] == bounds[i] + 2 && raw[i] < f64::from(bounds[i])
        } else {
            front[i] == bounds[i] - 2 && raw[i] > f64::from(bounds[i])
        };
        at_edge && (inset[i] - f64::from(bounds[i])).abs() < 1e-6
    });
    Ok(Some(Support {
        front,
        samples,
        partial: group.held_peers,
        uncertain: map.uncertain_samples,
        edges,
    }))
}

struct Candidate<'a> {
    index: usize,
    view: &'a FightView,
    unit: Support,
    hero: Support,
    additional: usize,
    smallest_bystander: u64,
    others: Vec<([u32; 2], Support)>,
}
impl Support {
    fn retained_area(&self) -> u64 {
        // Each center represents a four-pixel cell. Inward movement by one pixel
        // on all four sides at 320 costs sixteen source pixels on each axis.
        let [l, t, r, b] = self.front;
        let w = u64::from(r - l + 4);
        let h = u64::from(b - t + 4);
        1000 * w.saturating_sub(16) * h.saturating_sub(16) / (w * h)
    }
}

impl Candidate<'_> {
    fn readability(&self) -> (bool, Reverse<u64>, Reverse<u64>) {
        let a = self.unit.front;
        let b = self.hero.front;
        let overlap = (0..2).all(|i| a[i].max(b[i]) < a[i + 2].min(b[i + 2]));
        let pair = self.unit.retained_area().min(self.hero.retained_area());
        (
            overlap,
            Reverse(pair.min(self.smallest_bystander)),
            Reverse(pair),
        )
    }

    fn row(&self, delay: u32) -> Result<Value> {
        let v = self.view;
        let cam = v.camera;
        let tick = cam.tick.checked_add(delay).context("Pause tick overflow")?;
        let engine = cam
            .engine
            .checked_add(delay)
            .context("Engine tick overflow")?;
        ensure!(
            (1920..=4_000_000).contains(&tick) && engine >= 275 && cam.pose[5] == 0.,
            "Unsupported free camera"
        );
        // Keep the original f32 decimals from views.json when embedding a view in a JSON value.
        let comparison: Value = serde_json::from_slice(&serde_json::to_vec(v)?)?;
        let role = if v.class.starts_with("neutral_") {
            "neutral"
        } else {
            "unit"
        };
        let row = json!({
            "mode":"fly","position":cam.pose[..3],"angles":cam.pose[3..5],"tick":tick,"engine":engine,
            "clear":v.rays[0].min(v.rays[1]),"pre_roll":tick-128,"study_view":self.index,
            "comparison":comparison,"additional_actors":self.additional,"held_peers":self.unit.partial,
            "measured_front_samples":{(role):self.unit.samples,"hero":self.hero.samples},
            "uncertain_map_samples":{(role):self.unit.uncertain,"hero":self.hero.uncertain},
        });
        Reading {
            tick: tick - 275,
            engine: engine - 275,
            pose: None,
        }
        .step(&row)?;
        Ok(row)
    }
}

fn separated(tick: u32, used: &BTreeSet<u32>, min_gap: u32) -> bool {
    let overlap = min_gap.saturating_sub(1);
    used.range(tick.saturating_sub(overlap)..=tick.saturating_add(overlap))
        .next()
        .is_none()
}

fn choose<'a>(
    candidates: &'a [Candidate<'a>],
    per_zone: u8,
    min_gap: u32,
    frame: StudyFrame,
) -> Vec<&'a Candidate<'a>> {
    let mut available: BTreeMap<usize, Vec<_>> = BTreeMap::new();
    for c in candidates {
        available.entry(c.view.zone).or_default().push(c);
    }
    let mut occupied = BTreeSet::new();
    let mut used = BTreeMap::<&str, usize>::new();
    let mut selected = vec![];
    for round in 0..per_zone {
        let mut order = available
            .iter()
            .map(|(&zone, group)| {
                let left = group
                    .iter()
                    .filter(|x| separated(x.view.camera.tick, &occupied, min_gap))
                    .map(|x| x.view.camera.tick)
                    .collect::<BTreeSet<_>>();
                (left.len(), zone)
            })
            .collect::<Vec<_>>();
        order.sort_unstable();
        for (_, zone) in order {
            let Some(chosen) = available[&zone]
                .iter()
                .copied()
                .filter(|x| separated(x.view.camera.tick, &occupied, min_gap))
                .min_by_key(|x| {
                    let v = x.view;
                    (
                        used.get(v.class.as_str()).copied().unwrap_or_default(),
                        x.unit.partial > 0,
                        (frame == StudyFrame::Native && round == 0).then(|| x.readability()),
                        x.additional,
                        x.unit.uncertain > 0 || x.hero.uncertain > 0,
                        v.bystanders.as_ref().map_or(0, Vec::len),
                        x.unit.partial,
                        Reverse(x.unit.samples.min(x.hero.samples)),
                        x.index,
                    )
                })
            else {
                continue;
            };
            occupied.insert(chosen.view.camera.tick);
            *used.entry(&chosen.view.class).or_default() += 1;
            selected.push(chosen);
        }
    }
    selected.sort_by_key(|x| x.view.camera.tick);
    selected
}

impl Options {
    pub(crate) fn run(self) -> Result<()> {
        super::publish(&self.study, &self.out, Some(&self.criteria))
    }
}

impl Criteria {
    pub(super) fn offline(per_zone: u8) -> Self {
        Self {
            per_zone,
            edges_only: false,
            pause_after: 0,
            min_gap: 128,
            exclude_ticks: Vec::new(),
        }
    }

    fn eligible<'a>(
        &self,
        motion: &Motion,
        views: &'a [FightView],
        review: &Value,
        study: &Value,
        varied: bool,
    ) -> Result<Vec<Candidate<'a>>> {
        ensure!(
            (1..=32).contains(&self.per_zone) && self.min_gap > 0 && self.pause_after <= 128,
            "Invalid camera selection"
        );
        let area = motion.frame.viewport();
        ensure!(
            study["viewport"] == json!(area) && (motion.frame.is_inset() || study["schema"] == 6),
            "Wrong camera surface for the recorded measurements"
        );
        let samples: BTreeMap<_, _> = motion
            .snapshots
            .iter()
            .map(|s| ((s.tick, [s.entity, s.serial]), s))
            .collect();
        let mut additions = BTreeMap::new();
        for r in review["review"]
            .as_array()
            .context("No cross-view review")?
        {
            additions.insert(
                serde_json::from_value::<usize>(r["view"].clone())?,
                r["additional_actors"]
                    .as_array()
                    .context("Missing additional actors")?
                    .len(),
            );
        }
        let excluded: BTreeSet<_> = self.exclude_ticks.iter().copied().collect();
        let encounters = if study["schema"] == 6 {
            study
                .get("encounters")
                .map(|v| serde_json::from_value::<crate::replay::combat::Encounters>(v.clone()))
                .transpose()?
                .unwrap_or_default()
        } else {
            crate::replay::combat::Encounters::Neutrals
        };
        let mut candidates = vec![];
        for (index, v) in views.iter().enumerate() {
            ensure!(
                v.zone < 13
                    && encounters.accepts(&v.class)
                    && (!v.class.starts_with("summon_")
                        || (v.hero_shot == v.camera.tick && v.retaliation.is_none()))
                    && v.hero[0] != v.unit[0],
                "Invalid encounter class, pair or zone"
            );
            if (self.edges_only && v.zone < 9)
                || !separated(v.camera.tick, &excluded, self.min_gap)
                || v.rays.contains(&0)
                || v.camera.tick < 1920
            {
                continue;
            }
            if motion.frame == StudyFrame::Native {
                let t = v.camera.tick;
                let watch = v
                    .bystanders
                    .as_deref()
                    .context("Missing native watch list")?;
                let props = motion.breakables.as_ref().and_then(|b| b.frames.get(&t));
                if !super::super::represented(
                    watch,
                    |id| samples.contains_key(&(t, id)),
                    |id| {
                        props.is_some_and(|p| {
                            p.active.iter().any(|a| {
                                a.kind.as_deref() == Some("vault") && id == [a.entity, a.serial]
                            })
                        })
                    },
                ) {
                    continue;
                }
            }
            let status = |actor| -> Result<Option<Support>> {
                let s = samples
                    .get(&(v.camera.tick, actor))
                    .context("Missing participant")?;
                let Some(p) = s.at(v.camera)? else {
                    return Ok(None);
                };
                support(p, area)
            };
            let (Some(unit), Some(hero)) = (status(v.unit)?, status(v.hero)?) else {
                continue;
            };
            if study["schema"] == 6 && (unit.partial > 0 || hero.partial > 0) {
                continue;
            }
            if v.zone >= 9 && !unit.edges[v.zone - 9] {
                continue;
            }
            let mut smallest_bystander = 1000;
            let mut others = Vec::new();
            if motion.frame == StudyFrame::Native {
                let t = v.camera.tick;
                for ((_, key), s) in samples.range((t, [0; 2])..=(t, [u32::MAX; 2])) {
                    if *key == v.unit || *key == v.hero {
                        continue;
                    }
                    if let Some(p) = s.at(v.camera)?
                        && p.actor_sightlines
                            .as_ref()
                            .is_some_and(|group| group.held_peers == 0)
                        && let Some(other) = support(p, area)?
                    {
                        smallest_bystander = smallest_bystander.min(other.retained_area());
                        if varied {
                            others.push((*key, other));
                        }
                    }
                }
            }
            candidates.push(Candidate {
                smallest_bystander,
                others,
                index,
                view: v,
                unit,
                hero,
                additional: additions.get(&index).copied().unwrap_or_default(),
            });
        }
        Ok(candidates)
    }

    pub(super) fn select(
        &self,
        motion: &Motion,
        views: &[FightView],
        review: &Value,
        study: &Value,
        digest: &str,
    ) -> Result<Value> {
        let candidates = self.eligible(motion, views, review, study, false)?;
        let area = motion.frame.viewport();
        let excluded: BTreeSet<_> = self.exclude_ticks.iter().copied().collect();
        let chosen = choose(&candidates, self.per_zone, self.min_gap, motion.frame);
        ensure!(
            !chosen.is_empty(),
            "No eligible views at the requested zones"
        );
        let mut zones = [0usize; 13];
        let mut rows = Vec::new();
        for c in chosen {
            zones[c.view.zone] += 1;
            rows.push(c.row(self.pause_after)?);
        }
        let mut output = json!({
            "schema":1,"status":"fight_study_only","match_id":motion.match_id,"demo":motion.demo,
            "source":motion.source,"study_sha256":digest,"viewport":area,"labels_produced":0,
            "per_zone":self.per_zone,"edges_only":self.edges_only,"pause_after":self.pause_after,
            "min_gap":self.min_gap,"exclude_ticks":excluded,"eligible_views":candidates.len(),"selected":rows.len(),
            "zones":zones,"rows":rows,
            "note":"Review requests only. A partial comparison omits held peers. The clock offset is experimental. Confirm each actual frame before any training use."
        });
        if motion.breakables.is_some() {
            output["check_breakables"] = json!(true);
            output["note"] = json!(
                "Review requests only. Front samples exclude tested standard breakables. Other props, held peers and effects can still hide a subject. No training labels."
            );
        }
        Ok(output)
    }
}

pub(crate) fn varied_views(
    dir: &Path,
    queue: &Value,
    positions: &Positions,
    limit: u8,
) -> Result<Vec<u32>> {
    let study = super::checked(dir)?;
    ensure!(
        study.motion.frame == StudyFrame::Native && queue["study_sha256"] == study.digest,
        "Expected the original native camera study"
    );
    let criteria = Criteria::offline(serde_json::from_value(queue["per_zone"].clone())?);
    let candidates = criteria.eligible(
        &study.motion,
        &study.views,
        &study.review,
        &study.study,
        true,
    )?;
    ensure!(
        queue["eligible_views"] == candidates.len() && !candidates.is_empty(),
        "Camera eligibility changed"
    );
    let ranked: Vec<_> = candidates
        .iter()
        .map(|c| client_selection::Candidate::new(c, positions))
        .collect();
    client_selection::choose(&ranked, criteria.per_zone, criteria.min_gap, limit)
        .into_iter()
        .map(|index| {
            let c = candidates
                .binary_search_by_key(&index, |c| c.index)
                .map_err(|_| anyhow::anyhow!("Selected an ineligible camera"))?;
            candidates[c].row(criteria.pause_after)?;
            Ok(u32::try_from(index)?)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::super::pose::Camera;
    use super::*;
    use crate::viewport::HudView;

    fn view(zone: usize, tick: u32, class: &str) -> FightView {
        FightView {
            zone,
            class: class.into(),
            camera: Camera {
                tick,
                engine: tick + 1000,
                pose: [123., 4., 5., 8., 90., 0.],
            },
            hero_shot: tick - 40,
            retaliation: Some(tick),
            hero: [31, 2],
            unit: [92, 3],
            hero_xy: [0.5, 0.5],
            neutral_xy: [0.9, 0.5],
            rays: [15, 27],
            depth: 88.,
            other_candidates: 0,
            bystanders: Some(vec![]),
        }
    }

    fn option() -> Criteria {
        Criteria {
            per_zone: 1,
            edges_only: false,
            pause_after: 2,
            exclude_ticks: vec![],
            min_gap: 1,
        }
    }

    fn projection() -> Value {
        json!({
            "camera":view(9,2400,"neutral_plant").camera,
            "unbounded_xyxy":[114,98,160,169],"inset_xyxy_in_source":[128,98,160,169],
            "map_sightlines":{"covered_samples":4,"blocked_samples":1,"clear_samples":3,"uncertain_samples":0,
                "step_px":4,"clear_centers_xyxy_in_source":[130,102,150,154]},
            "actor_sightlines":{"peer_count":2,"held_peers":0,"nearer_actor_samples":1,
                "tied_samples":0,"front_samples":2,"front_centers_xyxy_in_source":[130,102,150,154]}
        })
    }

    fn measured(p: Value) -> Result<Option<Support>> {
        support(
            &serde_json::from_value(p)?,
            HudView::InsetClear.viewport([2560, 1440])?,
        )
    }

    #[test]
    fn props_remove_only_the_front_samples_that_they_cover() -> Result<()> {
        let mut p = projection();
        p["breakable_sightlines"] = json!({
            "map_clear_samples":3,"intercepted_samples":2,"remaining_samples":1,
            "intercepted_front_samples":1,"remaining_front_samples":1,
            "remaining_front_centers_xyxy_in_source":[150,154,150,154],
            "first_hits":[{"entity":33,"serial":7,"bind_pose":false,"samples":2}]
        });
        let s = measured(p.clone())?.unwrap();
        assert_eq!(s.samples, 1);
        assert_eq!(s.edges, [false; 4]);
        let mut wrong = p.clone();
        wrong["breakable_sightlines"]["remaining_front_centers_xyxy_in_source"] =
            json!([126, 102, 150, 154]);
        assert!(measured(wrong).is_err());
        let b = &mut p["breakable_sightlines"];
        b["intercepted_front_samples"] = json!(2);
        b["remaining_front_samples"] = json!(0);
        b["remaining_front_centers_xyxy_in_source"] = Value::Null;
        assert!(measured(p.clone())?.is_none());
        p["breakable_sightlines"]["intercepted_front_samples"] = json!(1);
        assert!(measured(p).is_err());
        Ok(())
    }

    #[test]
    fn crossing_the_border_requires_visible_support_on_that_side() -> Result<()> {
        let mut p = projection();
        assert_eq!(
            measured(p.clone())?.unwrap().edges,
            [true, false, false, false]
        );
        p["actor_sightlines"]["front_centers_xyxy_in_source"][0] = json!(134);
        assert_eq!(measured(p.clone())?.unwrap().edges, [false; 4]);
        p["actor_sightlines"]["front_centers_xyxy_in_source"][0] = json!(130);
        p["unbounded_xyxy"][0] = json!(128);
        assert_eq!(measured(p.clone())?.unwrap().edges, [false; 4]);
        p["unbounded_xyxy"][0] = json!(114);
        p["inset_xyxy_in_source"][0] = json!(129);
        assert_eq!(measured(p)?.unwrap().edges, [false; 4]);
        Ok(())
    }

    #[test]
    fn missing_or_inconsistent_partial_counts_never_promote_a_view() -> Result<()> {
        let mut p = projection();
        let other = p["actor_sightlines"].take();
        p["actor_sightlines"] = json!({"held_peers":1,"peer_count":1});
        assert!(measured(p.clone())?.is_none());
        p["actor_sightlines"]["peer_count"] = json!(3);
        assert!(measured(p.clone()).is_err());
        p["measured_actor_sightlines"] = other;
        let s = measured(p.clone())?.unwrap();
        assert_eq!((s.partial, s.samples), (1, 2));
        p["measured_actor_sightlines"]["peer_count"] = json!(3);
        assert!(measured(p.clone()).is_err());
        p["measured_actor_sightlines"]["peer_count"] = json!(2);
        p["measured_actor_sightlines"]["front_samples"] = json!(3);
        assert!(measured(p).is_err());
        Ok(())
    }

    #[test]
    fn empty_visibility_is_distinct_from_broken_bounds() -> Result<()> {
        let mut p = projection();
        p["actor_sightlines"]["front_samples"] = json!(0);
        p["actor_sightlines"]["nearer_actor_samples"] = json!(3);
        assert!(measured(p.clone()).is_err());
        p["actor_sightlines"]["front_centers_xyxy_in_source"] = Value::Null;
        assert!(measured(p)?.is_none());
        for v in [
            json!([126, 102, 150, 154]),
            json!([131, 102, 150, 154]),
            json!([150, 102, 130, 154]),
        ] {
            let mut p = projection();
            p["actor_sightlines"]["front_centers_xyxy_in_source"] = v;
            assert!(measured(p).is_err());
        }
        Ok(())
    }

    fn candidate(index: usize, v: &FightView) -> Candidate<'_> {
        let ready = || Support {
            front: [162, 202, 234, 298],
            samples: 50,
            partial: 0,
            uncertain: 0,
            edges: [false; 4],
        };
        Candidate {
            index,
            view: v,
            hero: ready(),
            unit: ready(),
            additional: 0,
            smallest_bystander: 1000,
            others: Vec::new(),
        }
    }

    #[test]
    fn varied_can_pick_a_verified_camera_outside_the_saved_queue() -> Result<()> {
        use super::super::{Participants, engine_queue, request, selected_queue};
        let mut views = [[35, 34], [0, 60], [35, 35]].map(|rays| FightView {
            rays,
            ..view(0, 2400, "neutral_plant")
        });
        views[1].camera.pose[0] += 1.;
        views[2].camera.pose[0] += 2.;
        let mut plan = request(12, &views, Participants::PairAndEligibleBystanders);
        plan.frame = StudyFrame::Native;
        plan.check_breakables = true;
        plan.verify_repeats = true;
        let projections: Vec<_> = plan
            .cameras
            .iter()
            .map(|camera| {
                let mut p = projection();
                p["camera"] = json!(camera);
                p["actor_sightlines"]["peer_count"] = json!(1);
                p["breakable_sightlines"] = json!({
                    "map_clear_samples":3,"intercepted_samples":0,"remaining_samples":3,
                    "intercepted_front_samples":0,"remaining_front_samples":2,
                    "remaining_front_centers_xyxy_in_source":[130,102,150,154],"first_hits":[]
                });
                p
            })
            .collect();
        let snapshots = [views[0].hero, views[0].unit].map(|[entity,serial]| json!({
            "tick":2400,"net":3400,"prefix_u32":3400,"net_minus_prefix":0,
            "graph_update_enabled":true,"entity":entity,"serial":serial,"projections":projections
        }));
        let source = json!({"build":7,"client":3,"hashes":{},"revision":1});
        let motion = json!({
            "schema":12,"frame":"native","match_id":12,"demo":"test","source":source,
            "measurements_requested":true,"verify_idle":true,"check_frustum":true,
            "verify_repeats":true,"labels_produced":0,"cameras":plan.cameras,"snapshots":snapshots,
            "breakables":{"frames":{"2400":{"engine":3400,"active":[]}}}
        });
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        let mut hashes = BTreeMap::new();
        for (file, data) in [
            ("views.json", json!(views)),
            ("plan.json", json!(plan)),
            ("motion.json", motion),
            ("world.json", json!({})),
            ("exchanges.json", json!([])),
        ] {
            crate::write(&root.join(file), &data)?;
            hashes.insert(file, crate::install::sha(&root.join(file))?);
        }
        crate::write(
            &root.join("study.json"),
            &json!({
                "schema":6,"match_id":12,"demo":"test","source":source,"sha256":hashes,
                "viewport":StudyFrame::Native.viewport(),"selection":"pair_and_eligible_bystanders",
                "verify_idle":true,"verify_repeats":true,"check_frustum":true,"check_breakables":true,
                "labels_produced":0,"views":3,"cameras":3,"counts":{"snapshots":2}
            }),
        )?;
        let saved = serde_json::to_vec(&selected_queue(root, 1)?)?;
        std::fs::write(root.join("queue.json"), &saved)?;
        let queue = engine_queue(root)?;
        assert_eq!(queue["eligible_views"], 2);
        assert_eq!(queue["rows"][0]["study_view"], 0);
        assert_eq!(varied_views(root, &queue, &Positions::default(), 3)?, [2]);
        assert_eq!(std::fs::read(root.join("queue.json"))?, saved);
        std::fs::write(root.join("motion.json"), "{}")?;
        assert!(varied_views(root, &queue, &Positions::default(), 3).is_err());
        Ok(())
    }

    #[test]
    fn varied_uses_the_bystanders_remaining_after_occlusion() {
        let v = super::super::tests::view(0, [3, 7]);
        let mut c = candidate(0, &v);
        c.unit.front = [402, 402, 602, 602];
        c.hero.front = [38, 38, 110, 110];
        let positions = Positions::default();
        let signals = |c: &Candidate<'_>| {
            let r = client_selection::Candidate::new(c, &positions);
            (r.missing, r.clipped, r.overlap, r.smallest)
        };
        assert_eq!(signals(&c), (true, false, false, 50));
        let mut other = candidate(0, &v).unit;
        other.samples = 2;
        other.edges[0] = true;
        other.front = [2, 2, 38, 38];
        c.others.push(([3, 7], other));
        assert_eq!(signals(&c), (false, true, true, 2));
        c.others[0].1.front = [2, 2, 42, 38];
        c.hero.front = [42, 38, 110, 110];
        assert_eq!(signals(&c), (false, true, false, 2));
    }

    #[test]
    fn native_first_round_favors_distinct_subjects_readable_at_320() {
        let views = [
            view(0, 2400, "neutral_plant"),
            view(0, 2700, "neutral_plant"),
            view(0, 3000, "neutral_plant"),
        ];
        let mut cases: Vec<_> = views
            .iter()
            .enumerate()
            .map(|(i, v)| candidate(i, v))
            .collect();
        cases[0].unit.front = [162, 202, 978, 754];
        cases[0].hero.front = [202, 302, 1034, 850];
        cases[1].hero.front = [510, 202, 518, 298];
        cases[2].hero.front = [510, 202, 730, 490];
        let selected = |n, frame| {
            choose(&cases, n, 128, frame)
                .iter()
                .map(|c| c.index)
                .collect::<Vec<_>>()
        };
        assert_eq!(selected(1, StudyFrame::Inset), [0]);
        assert_eq!(selected(1, StudyFrame::Native), [2]);
        assert_eq!(selected(2, StudyFrame::Native), [0, 2]);
        assert_eq!(selected(3, StudyFrame::Native), [0, 1, 2]);
        cases[2].additional = 1;
        assert_eq!(choose(&cases, 1, 128, StudyFrame::Native)[0].index, 2);
        cases[1].hero.front = [510, 202, 562, 266];
        cases[2].smallest_bystander = 50;
        assert_eq!(choose(&cases, 1, 128, StudyFrame::Native)[0].index, 1);
    }
    #[test]
    fn scarce_zones_take_priority_and_classes_rotate_without_repeated_ticks() {
        let views = [
            view(1, 2700, "neutral_lantern"),
            view(0, 2700, "neutral_lantern"),
            view(0, 2600, "neutral_lantern"),
            view(0, 2400, "neutral_plant"),
        ];
        let cases: Vec<_> = views
            .iter()
            .enumerate()
            .map(|(i, v)| candidate(i, v))
            .collect();
        let selected = |n| {
            choose(&cases, n, 1, StudyFrame::Inset)
                .iter()
                .map(|x| x.index)
                .collect::<Vec<_>>()
        };
        assert_eq!(selected(1), [3, 0]);
        assert_eq!(selected(2), [3, 2, 0]);
        assert_eq!(selected(32), [3, 2, 0]);
        assert_eq!(
            choose(&cases, 2, 101, StudyFrame::Inset)
                .iter()
                .map(|x| x.index)
                .collect::<Vec<_>>(),
            [3, 0]
        );
    }

    #[test]
    fn spacing_includes_the_minimum_and_never_wraps() {
        let known = BTreeSet::from([0, 500, u32::MAX]);
        for tick in [0, 5, 490, 491, 500, 509, u32::MAX - 5, u32::MAX] {
            assert!(!separated(tick, &known, 11));
        }
        for tick in [11, 489, 511, u32::MAX - 11] {
            assert!(separated(tick, &known, 11));
        }
        assert!(separated(501, &known, 1));
        assert!(!separated(500, &known, 1));
    }

    #[test]
    fn queue_uses_numeric_fly_requests_and_keeps_study_clocks() -> Result<()> {
        let v = view(9, 2400, "neutral_plant");
        let p = projection();
        let motion: Motion = serde_json::from_value(
            json!({"schema":7,"match_id":12,"demo":"test",
            "source":{"build":7,"client":3,"hashes":{},"revision":1},"cameras":[v.camera],"labels_produced":0,
            "snapshots":[{"tick":2400,"net":3400,"entity":31,"serial":2,"projections":[p]},
            {"tick":2400,"net":3400,"entity":92,"serial":3,"projections":[p]}]}),
        )?;
        let study = json!({"viewport":HudView::InsetClear.viewport([2560,1440])?});
        let review = json!({"review":[{"view":0,"additional_actors":[{}]}]});
        let select = |o: Criteria, v: FightView| o.select(&motion, &[v], &review, &study, "digest");
        let q = select(option(), v)?;
        let parsed: Criteria = serde_json::from_value(q.clone())?;
        assert_eq!(select(parsed, view(9, 2400, "neutral_plant"))?, q);
        for (field, invalid) in [
            ("min_gap", 0),
            ("per_zone", 0),
            ("per_zone", 33),
            ("pause_after", 129),
        ] {
            let mut changed = q.clone();
            changed[field] = json!(invalid);
            assert!(
                select(
                    serde_json::from_value(changed)?,
                    view(9, 2400, "neutral_plant")
                )
                .is_err()
            );
        }
        let r = &q["rows"][0];
        assert_eq!(q["zones"][9], 1);
        assert_eq!(r["mode"], "fly");
        assert_eq!(r["comparison"]["tick"], 2400);
        assert_eq!(r["comparison"]["engine"], 3400);
        assert_eq!(r["tick"], 2402);
        assert_eq!(r["engine"], 3402);
        assert_eq!(r["additional_actors"], 1);
        assert_eq!(r["clear"], 15);
        assert_eq!(q["labels_produced"], 0);
        assert!(r.get("command").is_none());
        let before = Reading {
            tick: 2127,
            engine: 3127,
            pose: None,
        };
        assert_eq!(
            before.step(r)?,
            "spec_goto 123.000 4.000 5.000 8.000 90.000; demo_step_tick 275"
        );
        assert!(
            select(
                Criteria {
                    exclude_ticks: vec![2400],
                    ..option()
                },
                view(9, 2400, "neutral_plant")
            )
            .is_err()
        );
        assert!(
            select(
                Criteria {
                    edges_only: true,
                    ..option()
                },
                view(0, 2400, "neutral_plant")
            )
            .is_err()
        );
        assert!(select(option(), view(10, 2400, "neutral_plant")).is_err());
        for invalid in ["walker", "hero_1", "neutral_nonexistent"] {
            assert!(select(option(), view(9, 2400, invalid)).is_err());
        }
        Ok(())
    }
    #[test]
    fn row_preserves_the_study_decimals() -> Result<()> {
        let mut v = view(11, 11188, "neutral_plant");
        v.depth = 5.999999;
        v.hero_xy = [758.49493, 78.715454];
        v.neutral_xy = [1280.0001, 84.00006];
        let saved = serde_json::to_string(&[&v])?;
        let raw: Value = serde_json::from_str(&saved)?;
        let typed: Vec<FightView> = serde_json::from_str(&saved)?;
        assert_eq!(candidate(0, &typed[0]).row(2)?["comparison"], raw[0]);
        Ok(())
    }

    #[test]
    fn invalid_or_out_of_range_poses_stop_before_producing_commands() {
        let mut bad = view(0, 2100, "neutral_plant");
        bad.camera.pose[5] = 12.;
        assert!(candidate(0, &bad).row(0).is_err());
        bad.camera.pose[5] = 0.;
        bad.camera.pose[0] = 32768.;
        assert!(candidate(0, &bad).row(0).is_err());
        bad.camera.pose[0] = 0.;
        bad.camera.engine = u32::MAX;
        assert!(candidate(0, &bad).row(2).is_err());
        bad.camera.tick = 4_000_000;
        bad.camera.engine = 3000;
        assert!(candidate(0, &bad).row(1).is_err());
    }
}
