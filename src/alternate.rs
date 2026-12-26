//! Rank other measured cameras for the same scene. Retain the original view as evidence.
use super::super::{FightView, checked, pose::Camera, verify_files};
use super::{Actor, BTreeMap, BTreeSet, Motion, Path, Support, View, read};
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::cmp::Reverse;

// Only parse the additional input evidence when comparing two measurements.
#[derive(Deserialize, PartialEq)]
struct Inputs {
    map_geometry: Geometry,
    graph_sha256: String,
    animation_sha256: String,
    tracks_sha256: String,
    animation_library: Option<String>,
    ledger: String,
    assets: BTreeMap<String, Value>,
    breakables: BTreeMap<String, Value>,
}

#[derive(Deserialize, PartialEq)]
struct Geometry {
    version: u32,
    triangles_sha256: String,
    nodes_sha256: String,
}

fn actors(motion: &Motion) -> BTreeSet<(u32, u32, Actor, Option<&str>)> {
    motion
        .snapshots
        .iter()
        .map(|s| (s.tick, s.net, [s.entity, s.serial], s.kind.as_deref()))
        .collect()
}

pub(super) fn compare(
    input: &Path,
    dir: &Path,
    motion: &Motion,
    views: &[View],
) -> Result<(String, Value)> {
    let study = checked(dir)?;
    let base = &study.motion;
    ensure!(
        base.match_id == motion.match_id
            && base.demo == motion.demo
            && base.source == motion.source
            && base.verify_repeats == motion.verify_repeats
            && base.breakables.is_some()
            && base.cameras == motion.cameras
            && actors(base) == actors(motion)
            && study.views.len() == views.len()
            && study
                .views
                .iter()
                .zip(&motion.cameras)
                .all(|(v, c)| v.camera == *c && v.hero != v.unit),
        "Use the same recording, actors and complete camera plan as the fight study"
    );
    ensure!(
        read::<Inputs>(input)? == read::<Inputs>(&dir.join("motion.json"))?,
        "Different map, animation, model or breakable evidence"
    );
    let choices = select(views, &study.views);
    verify_files(dir, &study.study, &study.digest)?;
    Ok((study.digest, serde_json::to_value(choices)?))
}

#[derive(Serialize)]
struct Decision {
    index: usize,
    tick: u32,
    engine: u32,
    required: BTreeSet<Actor>,
    originally_supported: BTreeSet<Actor>,
    other_views: usize,
    candidates: usize,
    alternate: Option<Choice>,
}

#[derive(Serialize)]
struct Choice {
    index: usize,
    camera: Camera,
    pair_supported: bool,
    recovered: Vec<Support>,
    missing: Vec<Actor>,
    lost: Vec<Actor>,
    no_uncertain_peer: bool,
    uncertain_on_recovered: u64,
    clipped_on_recovered: usize,
    minimum_samples: u32,
}

impl Choice {
    fn rank(&self) -> impl Ord + use<> {
        let complete = self.missing.is_empty();
        (
            complete && self.lost.is_empty(),
            complete,
            self.pair_supported,
            self.recovered.len(),
            Reverse(self.lost.len()),
            self.no_uncertain_peer,
            Reverse(self.uncertain_on_recovered),
            Reverse(self.clipped_on_recovered),
            self.minimum_samples,
            Reverse(self.index),
        )
    }
}

fn choice(
    candidate: &View,
    camera: Camera,
    pair: [Actor; 2],
    required: &BTreeSet<Actor>,
    original: &BTreeSet<Actor>,
) -> Option<Choice> {
    if candidate.held > 0 {
        return None;
    }
    let mut recovered: Vec<_> = candidate
        .front
        .iter()
        .copied()
        .filter(|s| required.contains(&s.actor))
        .collect();
    let minimum_samples = recovered.iter().map(|s| s.samples).min()?;
    recovered.sort_by_key(|s| s.actor);
    let supported: BTreeSet<_> = candidate.front.iter().map(|s| s.actor).collect();
    Some(Choice {
        index: candidate.index,
        camera,
        pair_supported: pair.iter().all(|actor| supported.contains(actor)),
        missing: required.difference(&supported).copied().collect(),
        lost: original.difference(&supported).copied().collect(),
        no_uncertain_peer: !candidate.review.iter().any(|r| r.evidence.uncertain()),
        uncertain_on_recovered: recovered.iter().map(|s| u64::from(s.uncertain)).sum(),
        clipped_on_recovered: recovered.iter().filter(|s| s.clipped).count(),
        minimum_samples,
        recovered,
    })
}

fn select(views: &[View], plan: &[FightView]) -> Vec<Decision> {
    let mut groups = BTreeMap::new();
    for v in views {
        groups
            .entry((v.tick, v.engine))
            .or_insert_with(Vec::new)
            .push(v);
    }
    let mut decisions = Vec::new();
    for (v, target) in views.iter().zip(plan) {
        let pair = [target.hero, target.unit];
        let required = if v.front.is_empty() {
            BTreeSet::from(pair)
        } else {
            v.review
                .iter()
                .filter(|r| r.evidence.uncertain())
                .map(|r| [r.entity, r.serial])
                .collect()
        };
        if required.is_empty() {
            continue;
        }
        let originally_supported = v.front.iter().map(|s| s.actor).collect();
        let other = &groups[&(v.tick, v.engine)];
        let candidates = other
            .iter()
            .filter(|c| c.index != v.index)
            .filter_map(|c| {
                choice(
                    c,
                    plan[c.index].camera,
                    pair,
                    &required,
                    &originally_supported,
                )
            })
            .collect::<Vec<_>>();
        let count = candidates.len();
        let alternate = candidates.into_iter().max_by_key(Choice::rank);
        decisions.push(Decision {
            index: v.index,
            tick: v.tick,
            engine: v.engine,
            required,
            originally_supported,
            other_views: other.len() - 1,
            candidates: count,
            alternate,
        });
    }
    decisions
}

#[cfg(test)]
mod tests {
    use super::super::super::tests::view;
    use super::super::{Evidence, Review};
    use super::*;

    const H: Actor = [1, 5];
    const N: Actor = [2, 6];
    const SIDE: Actor = [3, 7];

    fn measured(index: usize, visible: &[Actor]) -> View {
        View {
            index,
            tick: 100,
            engine: 300,
            front: visible
                .iter()
                .map(|&actor| Support {
                    actor,
                    samples: 10,
                    uncertain: 0,
                    clipped: false,
                })
                .collect(),
            ..View::default()
        }
    }

    fn decide(group: &[View]) -> Decision {
        let plan = group
            .iter()
            .map(|g| {
                let mut item = view(g.index, SIDE);
                item.camera.tick = g.tick;
                item.camera.engine = g.engine;
                item
            })
            .collect::<Vec<_>>();
        let mut results = select(group, &plan);
        assert_eq!(results.len(), 1);
        results.pop().unwrap()
    }

    fn unclear(actor: Actor) -> Review {
        Review {
            entity: actor[0],
            serial: actor[1],
            evidence: Evidence::NoFront {
                blocked: 0,
                uncertain: 3,
                surface_mask: 32,
                nearer: 0,
                tied: 0,
                intercepted: 0,
            },
        }
    }

    #[test]
    fn another_clock_a_reused_entity_or_a_hold_cannot_supply_a_retake() {
        let mut group = [
            measured(0, &[]),
            measured(1, &[H, N]),
            measured(2, &[H, N]),
            measured(3, &[H, N]),
            measured(4, &[[1, 8], [2, 9]]),
        ];
        group[1].tick += 1;
        group[2].engine += 1;
        group[3].held = 1;
        let result = decide(&group);
        assert_eq!(result.required, BTreeSet::from([H, N]));
        assert_eq!(result.other_views, 2);
        assert_eq!(result.candidates, 0);
        assert!(result.alternate.is_none());
    }

    #[test]
    fn both_subjects_outrank_one_even_when_it_is_larger() {
        let mut group = [
            measured(0, &[]),
            measured(1, &[H]),
            measured(2, &[N, H]),
            measured(3, &[H, N]),
        ];
        group[1].front[0].samples = 100;
        let result = decide(&group);
        assert_eq!(result.candidates, 3);
        let hit = result.alternate.unwrap();
        assert_eq!(hit.index, 2);
        assert_eq!(hit.camera.pose[0], 2.);
        assert_eq!(hit.recovered[0].actor, H);
        assert!(hit.pair_supported && hit.missing.is_empty() && hit.lost.is_empty());
    }

    #[test]
    fn preserve_visible_actors_when_resolving_an_uncertain_peer() {
        let mut group = [
            measured(0, &[SIDE]),
            measured(1, &[H, N]),
            measured(2, &[N, SIDE]),
        ];
        group[0].review.push(unclear(N));
        group[2].front[0].clipped = true;
        let result = decide(&group);
        assert_eq!(result.required, BTreeSet::from([N]));
        let hit = result.alternate.unwrap();
        assert_eq!(hit.index, 2);
        assert!(hit.lost.is_empty());
        assert_eq!(hit.clipped_on_recovered, 1);
        let without = decide(&group[..2]).alternate.unwrap();
        assert_eq!(without.lost, [SIDE]);
        assert!(without.missing.is_empty());
    }

    #[test]
    fn count_only_recovered_actors_and_report_a_partial_retake() {
        let mut group = [
            measured(0, &[SIDE]),
            measured(1, &[H, SIDE]),
            measured(2, &[H, SIDE]),
        ];
        group[0].review.extend([unclear(H), unclear(N)]);
        group[1].front[0].uncertain = 3;
        group[2].front[0].uncertain = 1;
        group[2].front[0].samples = 4;
        group[2].front[1].uncertain = 20;
        let hit = decide(&group).alternate.unwrap();
        assert_eq!(hit.index, 2);
        assert!(!hit.pair_supported);
        assert_eq!(hit.minimum_samples, 4);
        assert_eq!(hit.uncertain_on_recovered, 1);
        assert_eq!(hit.missing, [N]);
        assert_eq!(hit.recovered.len(), 1);
    }

    #[test]
    fn known_blocks_and_unsampled_meshes_do_not_request_replacements() {
        let mut current = measured(0, &[SIDE]);
        current.review.push(Review {
            entity: H[0],
            serial: H[1],
            evidence: Evidence::Unsampled,
        });
        let mut blocked = unclear(N);
        if let Evidence::NoFront {
            uncertain, blocked, ..
        } = &mut blocked.evidence
        {
            *uncertain = 0;
            *blocked = 3;
        }
        current.review.push(blocked);
        assert!(select(&[current], &[view(0, SIDE)]).is_empty());
    }
}
