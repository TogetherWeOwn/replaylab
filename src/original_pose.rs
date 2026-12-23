use super::{PoseHold, look, reach};
use crate::{
    animation::Skeleton,
    geo::METERS_PER_UNIT,
    keyframes::Key,
    playback::{Look, Reach},
};
use anyhow::{Result, bail, ensure};
use glam::{DMat4, DQuat, DVec3};
use std::collections::HashMap;

pub(crate) enum Step<'a> {
    Sample {
        keys: Vec<Key>,
        additive: bool,
    },
    Blend {
        from: usize,
        to: usize,
        weight: f64,
    },
    Add {
        from: usize,
        to: usize,
        weight: f64,
    },
    Look {
        from: usize,
        turn: &'a Look,
    },
    Reach {
        from: usize,
        limb: &'a Reach,
    },
    Follow {
        from: usize,
        driven: &'a str,
        reference: &'a str,
    },
}

pub(crate) struct Solved {
    pub world: Vec<DMat4>,
    pub(super) limb_distances: Vec<reach::Residual>,
}

struct Pose {
    keys: Vec<Key>,
    additive: bool,
}

const RIG: PoseHold = PoseHold("invalid_source_skeleton");
const INPUT: PoseHold = PoseHold("invalid_pose_input");
const FRAME: PoseHold = PoseHold("invalid_source_transform");
const ORDER: PoseHold = PoseHold("unsupported_terminal_order");
const FOLLOW: PoseHold = PoseHold("unresolved_follow_bones");

fn local_pose(steps: Vec<Step<'_>>, bones: usize) -> Result<Vec<Key>> {
    let mut poses = Vec::<Pose>::with_capacity(steps.len());
    let mut used = vec![false; steps.len()];
    for step in steps {
        let pose = match step {
            Step::Sample { keys, additive } => {
                ensure!(
                    keys.len() == bones,
                    PoseHold("track_count_differs_from_skeleton")
                );
                Pose { keys, additive }
            }
            Step::Blend { from, to, weight } | Step::Add { from, to, weight } => {
                let add = matches!(step, Step::Add { .. });
                let a = poses.get(from).ok_or(INPUT)?;
                let b = poses.get(to).ok_or(INPUT)?;
                used[from] = true;
                used[to] = true;
                ensure!(
                    (0.0..=1.0).contains(&weight),
                    PoseHold("invalid_blend_weight")
                );
                ensure!(
                    if add {
                        b.additive
                    } else {
                        a.additive == b.additive
                    },
                    PoseHold("incompatible_pose_spaces")
                );
                let keys = a
                    .keys
                    .iter()
                    .zip(&b.keys)
                    .map(|(x, y)| {
                        if add {
                            // Translation and scale are offsets. The rotation is in the bone's local frame.
                            let delta = DQuat::IDENTITY.slerp(y.rotation, weight);
                            Key {
                                translation: x.translation + y.translation * weight,
                                rotation: (x.rotation * delta).normalize(),
                                scale: x.scale + y.scale * weight,
                            }
                        } else {
                            Key {
                                translation: x.translation.lerp(y.translation, weight),
                                rotation: x.rotation.slerp(y.rotation, weight).normalize(),
                                scale: x.scale * (1. - weight) + y.scale * weight,
                            }
                        }
                    })
                    .collect();
                Pose {
                    keys,
                    additive: a.additive,
                }
            }
            _ => bail!(ORDER),
        };
        ensure!(
            pose.keys.iter().all(|key| key.translation.is_finite()
                && key.rotation.is_normalized()
                && key.scale.is_finite()
                && (pose.additive || key.scale > 0.)),
            FRAME
        );
        poses.push(pose);
    }
    let pose = poses.pop().ok_or(INPUT)?;
    ensure!(used[..poses.len()].iter().all(|&v| v), INPUT);
    ensure!(!pose.additive, PoseHold("delta_only"));
    Ok(pose.keys)
}

fn update_world(
    parents: &[Option<usize>],
    locals: &[Option<DMat4>],
    world: &mut [Option<DMat4>],
) -> Result<()> {
    // Source x, y, z become scene z, x, y. Apply the basis once, above the root.
    let basis = DMat4::from_quat(DQuat::from_xyzw(-0.5, -0.5, -0.5, 0.5));
    for (i, &parent) in parents.iter().enumerate() {
        let outer = match parent {
            None => basis,
            Some(p) => world[p].ok_or(RIG)?,
        };
        let frame = outer * locals[i].ok_or(FRAME)?;
        let det = frame.determinant();
        ensure!(frame.is_finite() && det.is_finite() && det > 0., FRAME);
        world[i] = Some(frame);
    }
    Ok(())
}

pub(crate) fn solve(rig: &Skeleton, mut steps: Vec<Step<'_>>) -> Result<Solved> {
    let count = rig.names.len();
    ensure!(!rig.has_secondary, PoseHold("secondary_skeleton"));
    ensure!(
        count == rig.parents.len() && rig.parents.first() == Some(&-1),
        RIG
    );
    let mut parents = Vec::with_capacity(count);
    parents.push(None);
    for (i, &raw) in rig.parents.iter().enumerate().skip(1) {
        let parent = usize::try_from(raw).map_err(|_| RIG)?;
        ensure!(parent < i, RIG);
        parents.push(Some(parent));
    }

    let split = steps
        .iter()
        .position(|s| {
            matches!(
                s,
                Step::Look { .. } | Step::Reach { .. } | Step::Follow { .. }
            )
        })
        .unwrap_or(steps.len());
    let adjustments = steps.split_off(split);
    let mut locals: Vec<_> = local_pose(steps, count)?
        .into_iter()
        .map(|key| {
            Some(DMat4::from_scale_rotation_translation(
                DVec3::splat(key.scale),
                key.rotation,
                key.translation * METERS_PER_UNIT,
            ))
        })
        .collect();
    let mut world = vec![None; count];
    update_world(&parents, &locals, &mut world)?;

    let mut names = HashMap::new();
    if !adjustments.is_empty() {
        for (i, name) in rig.names.iter().enumerate() {
            ensure!(
                !name.is_empty() && names.insert(name.to_ascii_lowercase(), i).is_none(),
                PoseHold("ambiguous_terminal_bones")
            );
        }
    }
    let resolve = |name: &str| names.get(&name.to_ascii_lowercase()).copied();
    let mut limb_distances = Vec::new();
    for (task, step) in (split..).zip(adjustments) {
        let from = match step {
            Step::Look { from, .. } | Step::Reach { from, .. } | Step::Follow { from, .. } => from,
            _ => bail!(ORDER),
        };
        ensure!(from.checked_add(1) == Some(task), ORDER);
        match step {
            Step::Look { turn, .. } => {
                ensure!(turn.task == task, ORDER);
                ensure!(
                    turn.forward
                        .into_iter()
                        .chain(turn.target)
                        .all(f64::is_finite),
                    PoseHold("ambiguous_look_direction")
                );
                look::apply(turn, &parents, &world, &mut locals, resolve)?;
            }
            Step::Reach { limb, .. } => {
                ensure!(limb.task == task, ORDER);
                ensure!(
                    limb.target.is_some()
                        && limb.twist_u8 == 0
                        && (!limb.blend_pose || limb.weight_u8 == 255),
                    PoseHold("unsupported_reach")
                );
                limb_distances.push(reach::apply(
                    limb,
                    rig,
                    &parents,
                    &world,
                    &mut locals,
                    resolve,
                )?);
            }
            Step::Follow {
                driven, reference, ..
            } => {
                let driven = resolve(driven).ok_or(FOLLOW)?;
                let reference = resolve(reference).ok_or(FOLLOW)?;
                let parent = parents[driven].ok_or(FOLLOW)?;
                let mut ancestor = Some(reference);
                while let Some(node) = ancestor {
                    ensure!(node != driven, FOLLOW);
                    ancestor = parents[node];
                }
                locals[driven] =
                    Some(world[parent].ok_or(FOLLOW)?.inverse() * world[reference].ok_or(FOLLOW)?);
            }
            _ => unreachable!(),
        }
        update_world(&parents, &locals, &mut world)?;
    }
    Ok(Solved {
        world: world.into_iter().collect::<Option<_>>().ok_or(FRAME)?,
        limb_distances,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f64::consts::{FRAC_PI_2, PI};

    fn rig(names: &[&str], parents: &[i32]) -> Skeleton {
        let rest = vec![[20., 30., 40., 1., 0.5, 0.5, 0.5, 0.5]; names.len()];
        serde_json::from_value(serde_json::json!({
            "id": "test", "names": names, "parents": parents, "coarse": 1,
            "masks": [], "has_secondary": false, "prop": false, "game_bones": [],
            "local": rest, "world": rest
        }))
        .unwrap()
    }

    fn key(translation: DVec3, rotation: DQuat, scale: f64) -> Key {
        Key {
            translation,
            rotation,
            scale,
        }
    }

    fn sample(keys: Vec<Key>) -> Step<'static> {
        Step::Sample {
            keys,
            additive: false,
        }
    }

    fn delta(keys: Vec<Key>) -> Step<'static> {
        Step::Sample {
            keys,
            additive: true,
        }
    }

    fn held(rig: &Skeleton, steps: Vec<Step<'_>>) {
        assert!(solve(rig, steps).is_err_and(|e| e.is::<PoseHold>()));
    }

    #[test]
    fn rotated_parent_blends_in_inches_and_zero_deltas_leave_every_bone_unchanged() -> Result<()> {
        let rig = rig(&["root", "child"], &[-1, 0]);
        let pose = |x, q| {
            sample(vec![
                key(DVec3::new(x, 2. * x, 3. * x), q, 1.),
                key(DVec3::X * 4., DQuat::from_rotation_x(FRAC_PI_2), 2.),
            ])
        };
        let solved = solve(
            &rig,
            vec![
                pose(8., DQuat::from_rotation_z(PI / 6.)),
                pose(12., -DQuat::from_rotation_z(5. * PI / 6.)),
                Step::Blend {
                    from: 0,
                    to: 1,
                    weight: 0.5,
                },
                delta(vec![
                    key(DVec3::ZERO, DQuat::IDENTITY, 0.),
                    key(DVec3::ZERO, -DQuat::IDENTITY, 0.),
                ]),
                Step::Add {
                    from: 2,
                    to: 3,
                    weight: 1.,
                },
            ],
        )?;
        let root = DMat4::from_cols_array_2d(&[
            [1., 0., 0., 0.],
            [0., 0., -1., 0.],
            [0., 1., 0., 0.],
            [0.508, 0.762, 0.254, 1.],
        ]);
        let child = DMat4::from_translation(DVec3::new(0.6096, 0.762, 0.254))
            * DMat4::from_scale(DVec3::splat(2.));
        assert!(solved.world[0].abs_diff_eq(root, 1e-12));
        assert!(solved.world[1].abs_diff_eq(child, 1e-12));
        Ok(())
    }

    #[test]
    fn composed_and_blended_deltas_use_signed_scale_and_bone_local_rotation() -> Result<()> {
        let rig = rig(&["root"], &[-1]);
        for (combine, weight) in [
            (
                Step::Blend {
                    from: 1,
                    to: 2,
                    weight: 0.5,
                },
                1.,
            ),
            (
                Step::Add {
                    from: 1,
                    to: 2,
                    weight: 1.,
                },
                0.5,
            ),
        ] {
            let solved = solve(
                &rig,
                vec![
                    sample(vec![key(
                        DVec3::new(2., 3., 4.),
                        DQuat::from_rotation_x(FRAC_PI_2),
                        2.,
                    )]),
                    delta(vec![key(DVec3::X * 4., DQuat::IDENTITY, -2.)]),
                    delta(vec![key(
                        DVec3::Y * 4.,
                        -DQuat::from_rotation_z(2. * PI / 3.),
                        0.5,
                    )]),
                    combine,
                    Step::Add {
                        from: 0,
                        to: 3,
                        weight,
                    },
                ],
            )?;
            let frame = solved.world[0];
            let x = DVec3::new(0., 3_f64.sqrt() / 2., 0.5) * 1.25;
            assert!(frame.x_axis.truncate().abs_diff_eq(x, 1e-12));
            assert!(frame.z_axis.truncate().abs_diff_eq(-DVec3::X * 1.25, 1e-12));
            assert!(
                frame
                    .w_axis
                    .truncate()
                    .abs_diff_eq(DVec3::new(0.127, 0.1016, 0.1016), 1e-12)
            );
        }
        Ok(())
    }

    #[test]
    fn follow_copies_the_current_full_frame_and_moves_descendants() -> Result<()> {
        let rig = rig(&["root", "arm", "gear", "tip", "target"], &[-1, 0, 1, 2, 0]);
        let solved = solve(
            &rig,
            vec![
                sample(vec![
                    key(DVec3::ZERO, DQuat::IDENTITY, 1.),
                    key(DVec3::Y, DQuat::from_rotation_y(0.6), 2.),
                    key(DVec3::Z, DQuat::from_rotation_x(0.4), 1.),
                    key(DVec3::X * 2., DQuat::IDENTITY, 1.),
                    key(
                        DVec3::new(1., 2., 3.),
                        DQuat::from_rotation_z(FRAC_PI_2),
                        3.,
                    ),
                ]),
                Step::Follow {
                    from: 0,
                    driven: "arm",
                    reference: "target",
                },
                Step::Follow {
                    from: 1,
                    driven: "gear",
                    reference: "arm",
                },
            ],
        )?;
        for i in [1, 2] {
            assert!(solved.world[i].abs_diff_eq(solved.world[4], 1e-12));
        }
        let tip = solved.world[3].w_axis.truncate();
        assert!(tip.abs_diff_eq(DVec3::new(0.2032, 0.0762, 0.0254), 1e-12));
        Ok(())
    }

    #[test]
    fn reach_uses_source_bones_and_the_next_control_sees_the_moved_hand() -> Result<()> {
        let rig = rig(
            &["root", "shoulder", "elbow", "hand", "target", "gear"],
            &[-1, 0, 1, 2, 0, 0],
        );
        let base = || {
            let offsets = [
                DVec3::ZERO,
                DVec3::ZERO,
                DVec3::X,
                DVec3::Y,
                DVec3::Z,
                DVec3::X,
            ];
            sample(offsets.map(|v| key(v, DQuat::IDENTITY, 1.)).into())
        };
        let mut limb = Reach {
            task: 1,
            end: "hand".into(),
            target: Some("target".into()),
            blend_pose: false,
            weight_u8: 255,
            twist_u8: 0,
        };
        let solved = solve(
            &rig,
            vec![
                base(),
                Step::Reach {
                    from: 0,
                    limb: &limb,
                },
                Step::Follow {
                    from: 1,
                    driven: "gear",
                    reference: "hand",
                },
            ],
        )?;
        assert_eq!(solved.limb_distances.len(), 1);
        for i in [3, 5] {
            assert!(solved.world[i].abs_diff_eq(solved.world[4], 1e-12));
        }
        limb.twist_u8 = 1;
        held(
            &rig,
            vec![
                base(),
                Step::Reach {
                    from: 0,
                    limb: &limb,
                },
            ],
        );
        Ok(())
    }

    #[test]
    fn look_aims_the_sampled_source_axis_at_the_converted_target() -> Result<()> {
        let rig = rig(&["root", "eye", "tip"], &[-1, 0, 1]);
        let base = || {
            sample(vec![
                key(DVec3::ZERO, DQuat::IDENTITY, 1.),
                key(DVec3::ZERO, DQuat::IDENTITY, 1.),
                key(DVec3::X, DQuat::IDENTITY, 1.),
            ])
        };
        let mut turn = Look {
            task: 1,
            bones_tip_first: vec!["eye".into()],
            weights_u8: vec![255],
            forward: [1., 0., 0.],
            offset: None,
            influence_u16: 65535,
            target: [0., 100., 0.],
        };
        let solved = solve(
            &rig,
            vec![
                base(),
                Step::Look {
                    from: 0,
                    turn: &turn,
                },
            ],
        )?;
        let tip = solved.world[2].w_axis.truncate();
        assert!(tip.abs_diff_eq(DVec3::X * 0.0254, 1e-12));
        turn.task = 2;
        held(
            &rig,
            vec![
                base(),
                Step::Look {
                    from: 0,
                    turn: &turn,
                },
            ],
        );
        Ok(())
    }

    #[test]
    fn invalid_inputs_hold_even_when_their_weight_is_zero() {
        let rig = rig(&["root"], &[-1]);
        let base = || sample(vec![key(DVec3::ZERO, DQuat::IDENTITY, 1.)]);
        let offset = || delta(vec![key(DVec3::ZERO, DQuat::IDENTITY, 0.)]);
        let blend = |weight| Step::Blend {
            from: 0,
            to: 1,
            weight,
        };
        let add = || Step::Add {
            from: 0,
            to: 1,
            weight: 0.,
        };
        held(&rig, vec![]);
        held(&rig, vec![sample(vec![])]);
        held(&rig, vec![base(), base()]);
        held(&rig, vec![offset()]);
        held(&rig, vec![base(), add()]);
        held(&rig, vec![base(), offset(), blend(0.)]);
        held(&rig, vec![base(), base(), add()]);
        held(&rig, vec![offset(), base(), add()]);
        held(&rig, vec![offset(), offset(), add()]);
        for weight in [f64::NAN, -0.1, 1.1] {
            held(&rig, vec![base(), base(), blend(weight)]);
        }
        for invalid in [
            key(DVec3::NAN, DQuat::IDENTITY, 0.),
            key(DVec3::ZERO, DQuat::from_xyzw(0., 0., 0., 0.), 0.),
            key(DVec3::ZERO, DQuat::IDENTITY, f64::INFINITY),
        ] {
            held(&rig, vec![base(), delta(vec![invalid]), add()]);
        }
        held(
            &rig,
            vec![sample(vec![key(DVec3::ZERO, DQuat::IDENTITY, 0.)])],
        );
    }

    #[test]
    fn unresolved_cyclic_or_disconnected_controls_hold() {
        let names = ["root", "arm", "tip"];
        let skeleton = rig(&names, &[-1, 0, 1]);
        let base = || {
            sample(
                (0..3)
                    .map(|_| key(DVec3::ZERO, DQuat::IDENTITY, 1.))
                    .collect(),
            )
        };
        let follow = |from, driven, reference| Step::Follow {
            from,
            driven,
            reference,
        };
        for (driven, reference) in [
            ("root", "tip"),
            ("tip", "missing"),
            ("arm", "arm"),
            ("arm", "tip"),
        ] {
            held(&skeleton, vec![base(), follow(0, driven, reference)]);
        }
        held(&skeleton, vec![base(), follow(usize::MAX, "tip", "arm")]);
        held(&skeleton, vec![base(), follow(0, "tip", "arm"), base()]);
        held(
            &rig(&["root", "ARM", "arm"], &[-1, 0, 1]),
            vec![base(), follow(0, "arm", "root")],
        );
        for parents in [&[-1, 0][..], &[0, 0, 1], &[-1, 2, 0], &[-1, 0, -1]] {
            held(&rig(&names, parents), vec![base()]);
        }
    }
}
