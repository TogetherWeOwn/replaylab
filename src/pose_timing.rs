//! Keep the clocks used for a timing experiment explicit in every measured row.
use super::{Camera, Map, Set, motion::Snapshot};
use anyhow::{Context, Result, ensure};
use std::num::NonZeroU32;

struct History<'a> {
    clocks: Set<(u32, u32)>,
    by_actor: Map<(u32, u32, u32), &'a Snapshot>,
}

impl<'a> History<'a> {
    fn earlier(&self, current: &Snapshot, lag: u32) -> Result<&'a Snapshot> {
        let tick = current
            .tick
            .checked_sub(lag)
            .context("Neutral pose predates the recording")?;
        let key = (current.entity, current.serial, tick);
        let old = *self.by_actor.get(&key).with_context(|| {
            format!(
                "Include the earlier sample at tick {tick} for neutral {}:{}",
                current.entity, current.serial
            )
        })?;
        ensure!(
            old.net.checked_add(lag) == Some(current.net),
            "Pose and placement span different clock intervals"
        );
        ensure!(
            old.kind == current.kind
                && old.model == current.model
                && old.graph == current.graph
                && old.primary_graph_id == current.primary_graph_id
                && old.algorithm == current.algorithm
                && old.version == current.version
                && old.mesh_group_mask == current.mesh_group_mask
                && old.material_group == current.material_group
                && old.scale == current.scale
                && old.parent_handle == current.parent_handle
                && old.root_bone_offset == current.root_bone_offset,
            "Neutral model, mesh selection or scale changed between clocks"
        );
        ensure!(
            old.interpolation_frame.is_some()
                && old.interpolation_frame == current.interpolation_frame
                && old.graph_iteration.is_some()
                && old.graph_iteration == current.graph_iteration
                && old.context_iteration == current.context_iteration
                && !current.external_resources
                && current.graph_update_enabled == Some(true)
                && current.network_stamp() == Some(current.net),
            "Neutral placement does not have a fresh, continuous graph"
        );
        Ok(old)
    }
}

pub(super) fn pair(
    samples: Vec<Snapshot>,
    cameras: &[Camera],
    lag: Option<NonZeroU32>,
) -> Result<Vec<(Snapshot, Option<Snapshot>)>> {
    let Some(lag) = lag else {
        return Ok(samples.into_iter().map(|s| (s, None)).collect());
    };
    let history = History {
        clocks: cameras.iter().map(|c| (c.tick, c.engine)).collect(),
        by_actor: samples
            .iter()
            .map(|s| ((s.entity, s.serial, s.tick), s))
            .collect(),
    };
    ensure!(
        history.by_actor.len() == samples.len(),
        "Repeated actor and tick"
    );
    let mut used = Set::new();
    let mut output = vec![];
    for anchor in &samples {
        if !history.clocks.contains(&(anchor.tick, anchor.net)) {
            continue;
        }
        used.insert((anchor.entity, anchor.serial, anchor.tick));
        if anchor.kind == "CNPC_TrooperNeutral" {
            let pose = history.earlier(anchor, lag.get())?;
            used.insert((pose.entity, pose.serial, pose.tick));
            output.push((pose.clone(), Some(anchor.clone())));
        } else {
            output.push((anchor.clone(), None));
        }
    }
    ensure!(
        output.iter().any(|(_, p)| p.is_some()),
        "No neutral placement in the requested cameras"
    );
    ensure!(
        used.len() == samples.len(),
        "Each requested tick must supply a camera or a neutral pose"
    );
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pose::Request;
    use serde_json::json;
    fn neutral(tick: u32) -> Snapshot {
        let net = tick + 1024;
        Snapshot {
            kind: "CNPC_TrooperNeutral".into(),
            tick,
            net,
            entity: 91,
            serial: 66,
            model: 82,
            graph: 43,
            primary_graph_id: Some("000000000000002b".to_owned()),
            origin: Some([tick as f32, 0., 0.]),
            root_angles: Some([0., (tick - 90) as f32, 0.]),
            scale: Some(1.),
            mesh_group_mask: Some("0000000000000001".to_owned()),
            graph_iteration: Some(1),
            context_iteration: Some(1),
            interpolation_frame: Some(2),
            graph_update_enabled: Some(true),
            dynamic: net.to_le_bytes().to_vec(),
            ..Default::default()
        }
    }
    fn camera(tick: u32) -> Camera {
        Camera {
            tick,
            engine: tick + 1024,
            pose: [0.; 6],
        }
    }
    fn hero(tick: u32) -> Snapshot {
        Snapshot {
            kind: "CCitadelPlayerPawn".into(),
            entity: 3,
            serial: 55,
            ..neutral(tick)
        }
    }

    #[test]
    fn only_a_neutral_uses_a_different_animation_clock() -> Result<()> {
        let mut earlier = neutral(100);
        earlier.slot = 4;
        let inputs = vec![earlier, hero(104), neutral(104)];
        let cameras = [
            camera(104),
            Camera {
                pose: [1., 0., 0., 0., 0., 0.],
                ..camera(104)
            },
        ];
        for view in &cameras {
            view.check(&inputs)?;
        }
        let normal = pair(inputs.clone(), &cameras, None)?;
        assert_eq!(normal.len(), 3);
        assert!(normal.iter().all(|(_, placement)| placement.is_none()));
        let mut actual = pair(inputs, &cameras, NonZeroU32::new(4))?.into_iter();
        let (person, p) = actual.next().unwrap();
        assert_eq!((person.entity, person.tick), (3, 104));
        assert!(p.is_none());
        let (limbs, root) = actual.next().unwrap();
        assert!(actual.next().is_none());
        let root = root.unwrap();
        assert_eq!(
            (limbs.tick, limbs.slot, limbs.network_stamp()),
            (100, 4, Some(1124))
        );
        assert_eq!(
            (root.tick, root.slot, root.network_stamp()),
            (104, 0, Some(1128))
        );
        assert_ne!(limbs.origin, root.origin);
        assert_ne!(limbs.root_angles, root.root_angles);
        Ok(())
    }

    #[test]
    fn one_tick_can_place_one_view_and_supply_the_pose_of_another() -> Result<()> {
        let (a, b) = (camera(100), camera(106));
        let input = vec![neutral(94), neutral(100), neutral(106)];
        let got = pair(input, &[a, b], NonZeroU32::new(6))?;
        let times: Vec<_> = got
            .iter()
            .map(|(p, b)| (p.tick, b.as_ref().unwrap().tick))
            .collect();
        assert_eq!(times, [(94, 100), (100, 106)]);
        Ok(())
    }
    #[test]
    fn rejects_missing_extra_ambiguous_or_reused_samples() {
        let bad = |inputs: Vec<Snapshot>| {
            assert!(pair(inputs, &[camera(104)], NonZeroU32::new(4)).is_err())
        };
        bad(vec![hero(104)]);
        bad(vec![neutral(104)]);
        bad(vec![neutral(100), neutral(104), neutral(98)]);
        bad(vec![neutral(100), neutral(100), neutral(104)]);
        bad(vec![
            neutral(100),
            hero(104),
            Snapshot {
                serial: 88,
                ..neutral(104)
            },
        ]);
        bad(vec![
            neutral(100),
            Snapshot {
                net: 4444,
                ..neutral(104)
            },
        ]);
        bad(vec![
            Snapshot {
                net: 1125,
                ..neutral(100)
            },
            neutral(104),
        ]);
        assert!(pair(vec![neutral(104)], &[camera(104)], NonZeroU32::new(105)).is_err());
    }
    #[test]
    fn rejects_a_changed_model_mesh_graph_or_interpolation_history() {
        let bad = |current: Snapshot| {
            assert!(
                pair(
                    vec![neutral(100), current],
                    &[camera(104)],
                    NonZeroU32::new(4)
                )
                .is_err()
            )
        };
        bad(Snapshot {
            model: 44,
            ..neutral(104)
        });
        bad(Snapshot {
            graph: 44,
            ..neutral(104)
        });
        bad(Snapshot {
            scale: Some(1.2),
            ..neutral(104)
        });
        bad(Snapshot {
            mesh_group_mask: None,
            ..neutral(104)
        });
        bad(Snapshot {
            graph_update_enabled: None,
            ..neutral(104)
        });
        bad(Snapshot {
            interpolation_frame: Some(3),
            ..neutral(104)
        });
        bad(Snapshot {
            context_iteration: Some(2),
            ..neutral(104)
        });
        bad(Snapshot {
            dynamic: vec![],
            ..neutral(104)
        });
    }
    #[test]
    fn the_clock_experiment_is_explicit_and_never_uses_zero() -> Result<()> {
        let mut input = json!({"match_id":10,"actors":[],"cameras":[],"map_sightlines":true});
        let normal: Request = serde_json::from_value(input.clone())?;
        assert!(normal.neutral_pose_lag.is_none());
        assert_eq!(json!(normal), input);
        for lag in [json!(0), json!(-1), json!(1.1), json!("4")] {
            input["neutral_pose_lag"] = lag;
            assert!(serde_json::from_value::<Request>(input.clone()).is_err());
        }
        input["neutral_pose_lag"] = json!(4);
        let altered: Request = serde_json::from_value(input.clone())?;
        assert_eq!(altered.neutral_pose_lag, NonZeroU32::new(4));
        assert_eq!(json!(altered), input);
        Ok(())
    }
}
