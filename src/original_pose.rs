use super::{PoseHold, look, reach};
use crate::{
    animation::Skeleton,
    geo::METERS_PER_UNIT,
    keyframes::Key,
    playback::{Follow, Look, Reach},
};
use anyhow::{Result, ensure};
use glam::{DMat4, DQuat, DVec3};
use std::collections::HashMap;

pub(crate) enum Mix {
    Local,
    Additive(Option<Vec<f64>>),
    Overlay(Option<Vec<f64>>),
    Model(Vec<f64>),
}

pub(crate) enum Control<'a> {
    Look(&'a Look),
    Reach(&'a Reach),
    Follow(&'a Follow),
}

pub(crate) enum Step<'a> {
    Sample {
        keys: Vec<Key>,
        additive: bool,
    },
    Zero,
    CacheWrite {
        from: usize,
    },
    Mix {
        from: usize,
        to: usize,
        weight: f64,
        kind: Mix,
    },
    Adjust {
        from: usize,
        control: Control<'a>,
    },
}

impl Step<'_> {
    fn inputs(&self) -> [Option<usize>; 2] {
        match *self {
            Self::Sample { .. } | Self::Zero => [None, None],
            Self::Mix { from, to, .. } => [Some(from), Some(to)],
            Self::CacheWrite { from } | Self::Adjust { from, .. } => [Some(from), None],
        }
    }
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
const FOLLOW: PoseHold = PoseHold("unresolved_follow_bones");

fn interpolate(x: &Key, y: &Key, weight: f64) -> Key {
    Key {
        translation: x.translation.lerp(y.translation, weight),
        rotation: x.rotation.slerp(y.rotation, weight).normalize(),
        scale: x.scale * (1. - weight) + y.scale * weight,
    }
}

fn model_keys(
    a: &[Key],
    b: &[Key],
    parents: &[Option<usize>],
    mask: &[f64],
    weight: f64,
) -> Vec<Key> {
    if weight == 0. || mask.iter().all(|&m| m == 0.) {
        return a.iter().map(|k| Key { ..*k }).collect();
    }
    if weight == 1. && mask.iter().all(|&m| m == 1.) {
        return b.iter().map(|k| Key { ..*k }).collect();
    }

    // Children use the masked parent's global rotation before the final local blend.
    let mut globals: Vec<(DQuat, DQuat, DQuat)> = Vec::with_capacity(a.len());
    let mut result = Vec::with_capacity(a.len());
    for (i, &parent) in parents.iter().enumerate() {
        let (x, y, m) = (&a[i], &b[i], mask[i]);
        let (left, right, mixed) = parent.map(|p| globals[p]).unwrap_or((
            DQuat::IDENTITY,
            DQuat::IDENTITY,
            DQuat::IDENTITY,
        ));
        let source = (left * x.rotation).normalize();
        let target = (right * y.rotation).normalize();
        if m == 0. {
            globals.push((source, target, source));
            result.push(Key { ..*x });
            continue;
        }
        let rotation = source.slerp(target, m).normalize();
        globals.push((source, target, rotation));
        let local = Key {
            translation: x.translation.lerp(y.translation, m),
            rotation: (mixed.inverse() * rotation).normalize(),
            scale: x.scale * (1. - m) + y.scale * m,
        };
        result.push(interpolate(x, &local, weight));
    }
    result
}

fn mix(a: &Pose, b: &Pose, kind: Mix, weight: f64, parents: &[Option<usize>]) -> Result<Pose> {
    ensure!(
        (0.0..=1.0).contains(&weight),
        PoseHold("invalid_blend_weight")
    );
    let mask = match &kind {
        Mix::Local => None,
        Mix::Additive(mask) | Mix::Overlay(mask) => mask.as_deref(),
        Mix::Model(mask) => Some(mask.as_slice()),
    };
    if let Some(mask) = mask {
        ensure!(
            mask.len() == parents.len() && mask.iter().all(|m| (0.0..=1.0).contains(m)),
            PoseHold("invalid_mask_weights")
        );
    }
    let compatible = match kind {
        Mix::Additive(_) => b.additive,
        Mix::Model(_) => !a.additive && !b.additive,
        Mix::Local | Mix::Overlay(_) => a.additive == b.additive,
    };
    ensure!(compatible, PoseHold("incompatible_pose_spaces"));

    let keys = if let Mix::Model(mask) = &kind {
        model_keys(&a.keys, &b.keys, parents, mask, weight)
    } else {
        a.keys
            .iter()
            .zip(&b.keys)
            .enumerate()
            .map(|(i, (x, y))| {
                let w = mask.map_or(weight, |values| values[i] * weight);
                if mask.is_some() && w == 0. {
                    return Key { ..*x };
                }
                if matches!(kind, Mix::Additive(_)) {
                    // Translation and scale are offsets. Rotation is in the bone's local frame.
                    let delta = DQuat::IDENTITY.slerp(y.rotation, w);
                    Key {
                        translation: x.translation + y.translation * w,
                        rotation: (x.rotation * delta).normalize(),
                        scale: x.scale + y.scale * w,
                    }
                } else {
                    interpolate(x, y, w)
                }
            })
            .collect()
    };
    Ok(Pose {
        keys,
        additive: a.additive,
    })
}

fn local_frame(key: &Key) -> DMat4 {
    DMat4::from_scale_rotation_translation(
        DVec3::splat(key.scale),
        key.rotation,
        key.translation * METERS_PER_UNIT,
    )
}

fn local_key(frame: DMat4) -> Result<Key> {
    let det = frame.determinant();
    ensure!(frame.is_finite() && det.is_finite() && det > 0., FRAME);
    let (scale, rotation, pos) = frame.to_scale_rotation_translation();
    let key = Key {
        translation: pos / METERS_PER_UNIT,
        rotation: rotation.normalize(),
        scale: scale.x,
    };
    ensure!(local_frame(&key).abs_diff_eq(frame, 1e-5), FRAME);
    Ok(key)
}

fn world_pose(parents: &[Option<usize>], pose: &Pose) -> Result<Vec<Option<DMat4>>> {
    ensure!(!pose.additive, PoseHold("delta_only"));
    // Source x, y, z become scene z, x, y. Apply the basis once, above the root.
    let basis = DMat4::from_quat(DQuat::from_xyzw(-0.5, -0.5, -0.5, 0.5));
    let mut world: Vec<Option<DMat4>> = Vec::with_capacity(parents.len());
    for (i, &parent) in parents.iter().enumerate() {
        let outer = match parent {
            None => basis,
            Some(p) => world[p].ok_or(RIG)?,
        };
        let frame = outer * local_frame(&pose.keys[i]);
        let det = frame.determinant();
        ensure!(frame.is_finite() && det.is_finite() && det > 0., FRAME);
        world.push(Some(frame));
    }
    Ok(world)
}

fn adjust(
    pose: &Pose,
    control: Control<'_>,
    task: usize,
    rig: &Skeleton,
    parents: &[Option<usize>],
    resolve: impl Fn(&str) -> Option<usize>,
    limb_distances: &mut Vec<reach::Residual>,
) -> Result<Pose> {
    let world = world_pose(parents, pose)?;
    let mut changed = vec![None; parents.len()];
    let mut keys: Vec<_> = pose.keys.iter().map(|k| Key { ..*k }).collect();
    match control {
        Control::Look(turn) => {
            ensure!(turn.task == task, INPUT);
            ensure!(turn.offset.is_none(), PoseHold("unsupported_look"));
            ensure!(
                turn.forward
                    .into_iter()
                    .chain(turn.target)
                    .all(f64::is_finite),
                PoseHold("ambiguous_look_direction")
            );
            look::apply(turn, parents, &world, &mut changed, resolve)?;
        }
        Control::Reach(limb) => {
            ensure!(limb.task == task, INPUT);
            ensure!(
                limb.target.is_some() && limb.twist_u8 == 0 && !limb.blend_pose,
                PoseHold("unsupported_reach")
            );
            limb_distances.push(reach::apply(
                limb,
                rig,
                parents,
                &world,
                &mut changed,
                resolve,
            )?);
        }
        Control::Follow(follow) => {
            ensure!(follow.task == task, INPUT);
            ensure!(matches!(follow.mode, 0 | 2), PoseHold("unsupported_follow"));
            let driven = resolve(&follow.driven).ok_or(FOLLOW)?;
            let reference = resolve(&follow.reference).ok_or(FOLLOW)?;
            let parent = parents[driven].ok_or(FOLLOW)?;
            let mut ancestor = Some(reference);
            while let Some(node) = ancestor {
                ensure!(node != driven, FOLLOW);
                ancestor = parents[node];
            }
            let mut key = local_key(
                world[parent].ok_or(FOLLOW)?.inverse() * world[reference].ok_or(FOLLOW)?,
            )?;
            if follow.mode == 2 {
                ensure!(
                    parent == 0 && local_frame(&keys[parent]).abs_diff_eq(DMat4::IDENTITY, 1e-4),
                    PoseHold("unsupported_follow")
                );
                key.rotation = keys[driven].rotation;
            }
            keys[driven] = key;
        }
    }
    for (key, frame) in keys.iter_mut().zip(changed) {
        if let Some(frame) = frame {
            *key = local_key(frame)?;
        }
    }
    Ok(Pose {
        keys,
        additive: false,
    })
}

pub(crate) fn solve(rig: &Skeleton, steps: Vec<Step<'_>>) -> Result<Solved> {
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

    // Every edge points backwards. Requiring a consumer for each earlier task
    // leaves exactly one output and lets us free each pose at its last use.
    let mut last_use = vec![0; steps.len()];
    for (task, step) in steps.iter().enumerate() {
        for input in step.inputs().into_iter().flatten() {
            ensure!(input < task, INPUT);
            last_use[input] = task;
        }
    }
    let (_, earlier) = last_use.split_last().ok_or(INPUT)?;
    ensure!(!earlier.contains(&0), INPUT);

    let mut names = HashMap::new();
    if steps.iter().any(|s| matches!(s, Step::Adjust { .. })) {
        for (i, name) in rig.names.iter().enumerate() {
            ensure!(
                !name.is_empty() && names.insert(name.to_ascii_lowercase(), i).is_none(),
                PoseHold("ambiguous_terminal_bones")
            );
        }
    }
    let resolve = |name: &str| names.get(&name.to_ascii_lowercase()).copied();
    let mut poses = Vec::<Option<Pose>>::with_capacity(steps.len());
    let mut limb_distances = Vec::new();
    for (task, step) in steps.into_iter().enumerate() {
        let inputs = step.inputs();
        let input = |i: usize| poses.get(i).and_then(Option::as_ref).ok_or(INPUT);
        let pose = match step {
            Step::Sample { keys, additive } => {
                ensure!(
                    keys.len() == count,
                    PoseHold("track_count_differs_from_skeleton")
                );
                Pose { keys, additive }
            }
            Step::Zero => Pose {
                keys: (0..count)
                    .map(|_| Key {
                        translation: DVec3::ZERO,
                        rotation: DQuat::IDENTITY,
                        scale: 0.,
                    })
                    .collect(),
                additive: true,
            },
            Step::CacheWrite { from } => {
                if last_use[from] == task {
                    poses[from].take().ok_or(INPUT)?
                } else {
                    let source = input(from)?;
                    Pose {
                        keys: source.keys.iter().map(|k| Key { ..*k }).collect(),
                        additive: source.additive,
                    }
                }
            }
            Step::Mix {
                from,
                to,
                weight,
                kind,
            } => mix(input(from)?, input(to)?, kind, weight, &parents)?,
            Step::Adjust { from, control } => adjust(
                input(from)?,
                control,
                task,
                rig,
                &parents,
                resolve,
                &mut limb_distances,
            )?,
        };
        ensure!(
            pose.keys.iter().all(|key| key.translation.is_finite()
                && key.rotation.is_normalized()
                && key.scale.is_finite()
                && (pose.additive || key.scale > 0.)),
            FRAME
        );
        for i in inputs.into_iter().flatten() {
            if last_use[i] == task {
                poses[i] = None;
            }
        }
        poses.push(Some(pose));
    }

    let pose = poses.pop().flatten().ok_or(INPUT)?;
    Ok(Solved {
        world: world_pose(&parents, &pose)?
            .into_iter()
            .collect::<Option<_>>()
            .ok_or(FRAME)?,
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

    fn layer(from: usize, to: usize, weight: f64, kind: Mix) -> Step<'static> {
        Step::Mix {
            from,
            to,
            weight,
            kind,
        }
    }

    fn follow(task: usize, driven: &str, reference: &str, mode: u8) -> Follow {
        Follow {
            task,
            driven: driven.to_owned(),
            reference: reference.to_owned(),
            mode,
        }
    }

    fn held(rig: &Skeleton, steps: Vec<Step<'_>>) {
        assert!(solve(rig, steps).is_err_and(|e| e.is::<PoseHold>()));
    }

    #[test]
    fn cache_writes_forward_deltas_and_keep_shared_poses_available() -> Result<()> {
        let rig = rig(&["root"], &[-1]);
        let solved = solve(
            &rig,
            vec![
                sample(vec![key(DVec3::Y * 2., DQuat::IDENTITY, 2.)]),
                delta(vec![key(
                    DVec3::X * 4.,
                    DQuat::from_rotation_z(FRAC_PI_2),
                    -0.5,
                )]),
                Step::CacheWrite { from: 1 },
                layer(1, 2, 0.5, Mix::Local),
                Step::CacheWrite { from: 3 },
                layer(0, 4, 1., Mix::Additive(None)),
                Step::CacheWrite { from: 5 },
            ],
        )?;
        let expected = DMat4::from_cols_array_2d(&[
            [1.5, 0., 0., 0.],
            [0., 0., -1.5, 0.],
            [0., 1.5, 0., 0.],
            [0.0508, 0., 0.1016, 1.],
        ]);
        assert!(solved.world[0].abs_diff_eq(expected, 1e-12));
        Ok(())
    }

    #[test]
    fn cache_writes_still_require_a_connected_graph_and_an_absolute_output() {
        let rig = rig(&["root"], &[-1]);
        let base = || sample(vec![key(DVec3::ZERO, DQuat::IDENTITY, 1.)]);
        held(&rig, vec![Step::CacheWrite { from: 0 }]);
        held(&rig, vec![base(), base(), Step::CacheWrite { from: 1 }]);
        held(&rig, vec![Step::Zero, Step::CacheWrite { from: 0 }]);
    }

    #[test]
    fn masked_offsets_and_overlays_use_both_weights_even_at_full_strength() -> Result<()> {
        let rig = rig(&["root"], &[-1]);
        let turn = DQuat::from_rotation_z(FRAC_PI_2);
        for weight in [0., 0.5, 1.] {
            for (target, kind) in [
                (
                    delta(vec![key(DVec3::X * 4., turn, 2.)]),
                    Mix::Additive(Some(vec![0.5])),
                ),
                (
                    sample(vec![key(DVec3::X * 6., turn, 3.)]),
                    Mix::Overlay(Some(vec![0.5])),
                ),
            ] {
                let solved = solve(
                    &rig,
                    vec![
                        sample(vec![key(DVec3::X * 2., DQuat::IDENTITY, 1.)]),
                        target,
                        layer(0, 1, weight, kind),
                    ],
                )?;
                let root = solved.world[0];
                let angle = weight * PI / 4.;
                let axis = DVec3::new(angle.sin(), 0., angle.cos()) * (1. + weight);
                assert!(root.x_axis.truncate().abs_diff_eq(axis, 1e-12));
                assert!(
                    root.w_axis
                        .truncate()
                        .abs_diff_eq(DVec3::Z * (2. + 2. * weight) * 0.0254, 1e-12)
                );
            }
        }
        Ok(())
    }

    #[test]
    fn model_mix_uses_global_rotation_but_local_position_and_scale() -> Result<()> {
        let rig = rig(&["root", "child"], &[-1, 0]);
        let base = || {
            sample(vec![
                key(DVec3::ZERO, DQuat::IDENTITY, 1.),
                key(DVec3::X * 2., DQuat::IDENTITY, 1.),
            ])
        };
        let target = || {
            sample(vec![
                key(DVec3::ZERO, DQuat::from_rotation_z(FRAC_PI_2), 1.),
                key(DVec3::X * 4., DQuat::IDENTITY, 3.),
            ])
        };
        let layered = |weight, kind| solve(&rig, vec![base(), target(), layer(0, 1, weight, kind)]);
        for (kind, angle) in [
            (Mix::Model(vec![0., 0.5]), PI / 8.),
            (Mix::Overlay(Some(vec![0., 0.5])), 0.),
        ] {
            let child = layered(0.5, kind)?.world[1];
            let axis = DVec3::new(angle.sin(), 0., angle.cos()) * 1.5;
            assert!(child.x_axis.truncate().abs_diff_eq(axis, 1e-12));
            assert!(
                child
                    .w_axis
                    .truncate()
                    .abs_diff_eq(DVec3::Z * 0.0635, 1e-12)
            );
        }
        let original = solve(&rig, vec![base()])?.world;
        assert_eq!(layered(1., Mix::Model(vec![0., 0.]))?.world, original);
        assert_eq!(layered(0., Mix::Model(vec![1., 1.]))?.world, original);
        assert_eq!(
            layered(1., Mix::Model(vec![1., 1.]))?.world,
            solve(&rig, vec![target()])?.world
        );
        Ok(())
    }

    #[test]
    fn model_mask_precedes_local_weight_and_zero_bones_retain_source_globals() -> Result<()> {
        let rig = rig(&["root", "child", "tip"], &[-1, 0, 1]);
        let pose = |a, b| {
            sample(vec![
                key(DVec3::ZERO, DQuat::from_rotation_z(a), 1.),
                key(DVec3::ZERO, DQuat::from_rotation_x(b), 1.),
                key(DVec3::ZERO, DQuat::IDENTITY, 1.),
            ])
        };
        let half = solve(
            &rig,
            vec![
                pose(0., 0.),
                pose(FRAC_PI_2, FRAC_PI_2),
                layer(0, 1, 0.5, Mix::Model(vec![1., 1., 1.])),
            ],
        )?;
        let expected = DVec3::new(0.5, 2_f64.sqrt() / 2., -0.5);
        assert!(half.world[1].y_axis.truncate().abs_diff_eq(expected, 1e-12));

        let gap = solve(
            &rig,
            vec![
                pose(0., 0.),
                pose(FRAC_PI_2, 0.),
                layer(0, 1, 1., Mix::Model(vec![1., 0., 1.])),
            ],
        )?;
        assert!(gap.world[1].x_axis.truncate().abs_diff_eq(DVec3::X, 1e-12));
        assert!(gap.world[2].x_axis.truncate().abs_diff_eq(-DVec3::Z, 1e-12));
        Ok(())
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
                Step::Mix {
                    kind: Mix::Local,
                    from: 0,
                    to: 1,
                    weight: 0.5,
                },
                delta(vec![
                    key(DVec3::ZERO, DQuat::IDENTITY, 0.),
                    key(DVec3::ZERO, -DQuat::IDENTITY, 0.),
                ]),
                Step::Mix {
                    kind: Mix::Additive(None),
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
                Step::Mix {
                    kind: Mix::Local,
                    from: 1,
                    to: 2,
                    weight: 0.5,
                },
                1.,
            ),
            (
                Step::Mix {
                    kind: Mix::Additive(None),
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
                    Step::Mix {
                        kind: Mix::Additive(None),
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
                Step::Adjust {
                    from: 0,
                    control: Control::Follow(&follow(1, "arm", "target", 0)),
                },
                Step::Adjust {
                    from: 1,
                    control: Control::Follow(&follow(2, "gear", "arm", 0)),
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
    fn follow_mode_two_keeps_local_rotation_and_copies_world_position_and_scale() -> Result<()> {
        let names = ["root", "pivot", "arm", "target"];
        let skeleton = rig(&names, &[-1, 0, 0, 2]);
        let pose = |angle| {
            sample(vec![
                key(DVec3::X * 0.001, DQuat::from_rotation_z(angle), 1.),
                key(DVec3::Y, DQuat::from_rotation_x(FRAC_PI_2), 0.5),
                key(DVec3::Z, DQuat::IDENTITY, 2.),
                key(DVec3::X, DQuat::from_rotation_y(FRAC_PI_2), 3.),
            ])
        };
        let run = |rig: &Skeleton, angle, mode| {
            solve(
                rig,
                vec![
                    pose(angle),
                    Step::Adjust {
                        from: 0,
                        control: Control::Follow(&follow(1, "pivot", "target", mode)),
                    },
                ],
            )
        };
        let angle = 1e-5;
        let solved = run(&skeleton, angle, 2)?;
        let pivot = solved.world[1];
        assert!(pivot.w_axis.abs_diff_eq(solved.world[3].w_axis, 1e-12));
        let x = DVec3::new(angle.sin(), 0., angle.cos()) * 6.;
        assert!(pivot.x_axis.truncate().abs_diff_eq(x, 1e-12));
        assert!(pivot.y_axis.truncate().abs_diff_eq(DVec3::Y * 6., 1e-12));
        for mode in [1, 3] {
            assert!(run(&skeleton, 0., mode).is_err_and(|e| e.is::<PoseHold>()));
        }
        assert!(run(&skeleton, 0.01, 2).is_err_and(|e| e.is::<PoseHold>()));
        assert!(run(&rig(&names, &[-1, 0, 1, 0]), 0., 2).is_ok());
        held(
            &rig(&names, &[-1, 0, 1, 0]),
            vec![
                pose(0.),
                Step::Adjust {
                    from: 0,
                    control: Control::Follow(&follow(1, "arm", "target", 2)),
                },
            ],
        );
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
                Step::Adjust {
                    from: 0,
                    control: Control::Reach(&limb),
                },
                Step::Adjust {
                    from: 1,
                    control: Control::Follow(&follow(2, "gear", "hand", 0)),
                },
            ],
        )?;
        assert_eq!(solved.limb_distances.len(), 1);
        for i in [3, 5] {
            assert!(solved.world[i].abs_diff_eq(solved.world[4], 1e-12));
        }
        let blended = solve(
            &rig,
            vec![
                base(),
                Step::Adjust {
                    from: 0,
                    control: Control::Reach(&limb),
                },
                Step::Adjust {
                    from: 1,
                    control: Control::Follow(&follow(2, "gear", "hand", 0)),
                },
                layer(2, 0, 1., Mix::Overlay(Some(vec![0., 1., 1., 1., 0., 0.]))),
            ],
        )?;
        assert!(blended.world[3].abs_diff_eq(solve(&rig, vec![base()])?.world[3], 1e-12));
        assert!(blended.world[5].abs_diff_eq(blended.world[4], 1e-12));
        assert_eq!(serde_json::to_value(&blended.limb_distances)?[0]["task"], 1);
        limb.blend_pose = true;
        held(
            &rig,
            vec![
                base(),
                Step::Adjust {
                    from: 0,
                    control: Control::Reach(&limb),
                },
            ],
        );
        limb.blend_pose = false;
        limb.twist_u8 = 1;
        held(
            &rig,
            vec![
                base(),
                Step::Adjust {
                    from: 0,
                    control: Control::Reach(&limb),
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
                Step::Adjust {
                    from: 0,
                    control: Control::Look(&turn),
                },
            ],
        )?;
        let tip = solved.world[2].w_axis.truncate();
        assert!(tip.abs_diff_eq(DVec3::X * 0.0254, 1e-12));
        turn.task = 2;
        let merged = solve(
            &rig,
            vec![
                base(),
                Step::Zero,
                Step::Adjust {
                    from: 0,
                    control: Control::Look(&turn),
                },
                layer(0, 1, 1., Mix::Additive(None)),
                layer(3, 2, 0.5, Mix::Local),
            ],
        )?;
        let tip = merged.world[2].w_axis.truncate();
        let halfway = DVec3::new(1., 0., 1.).normalize() * 0.0254;
        assert!(tip.abs_diff_eq(halfway, 1e-12));
        held(
            &rig,
            vec![
                base(),
                Step::Adjust {
                    from: 0,
                    control: Control::Look(&turn),
                },
            ],
        );
        turn.task = 1;
        turn.offset = Some([0.; 3]);
        held(
            &rig,
            vec![
                base(),
                Step::Adjust {
                    from: 0,
                    control: Control::Look(&turn),
                },
            ],
        );
        Ok(())
    }

    #[test]
    fn invalid_masks_and_spaces_hold_even_if_the_mix_is_disabled() {
        let rig = rig(&["root"], &[-1]);
        let base = || sample(vec![key(DVec3::ZERO, DQuat::IDENTITY, 1.)]);
        let disabled = |kind| layer(0, 1, 0., kind);
        for mask in [vec![], vec![0., 1.], vec![f64::NAN], vec![-0.1], vec![1.1]] {
            held(
                &rig,
                vec![base(), base(), disabled(Mix::Model(mask.clone()))],
            );
            held(
                &rig,
                vec![base(), base(), disabled(Mix::Overlay(Some(mask.clone())))],
            );
            held(
                &rig,
                vec![base(), Step::Zero, disabled(Mix::Additive(Some(mask)))],
            );
        }
        held(&rig, vec![base(), Step::Zero, disabled(Mix::Overlay(None))]);
        held(
            &rig,
            vec![
                Step::Zero,
                Step::Zero,
                disabled(Mix::Model(vec![0.])),
                base(),
                layer(3, 2, 1., Mix::Additive(None)),
            ],
        );
        held(
            &rig,
            vec![base(), Step::Zero, disabled(Mix::Model(vec![0.]))],
        );
        held(&rig, vec![base(), Step::Zero, layer(0, 0, 1., Mix::Local)]);
        held(&rig, vec![base(), layer(0, 2, 1., Mix::Local), base()]);
        held(&rig, vec![Step::Zero]);
    }

    #[test]
    fn invalid_inputs_hold_even_when_their_weight_is_zero() {
        let rig = rig(&["root"], &[-1]);
        let base = || sample(vec![key(DVec3::ZERO, DQuat::IDENTITY, 1.)]);
        let offset = || delta(vec![key(DVec3::ZERO, DQuat::IDENTITY, 0.)]);
        let blend = |weight| Step::Mix {
            kind: Mix::Local,
            from: 0,
            to: 1,
            weight,
        };
        let add = || Step::Mix {
            kind: Mix::Additive(None),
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

        for (driven, reference) in [
            ("root", "tip"),
            ("tip", "missing"),
            ("arm", "arm"),
            ("arm", "tip"),
        ] {
            held(
                &skeleton,
                vec![
                    base(),
                    Step::Adjust {
                        from: 0,
                        control: Control::Follow(&follow(1, driven, reference, 0)),
                    },
                ],
            );
        }
        held(
            &skeleton,
            vec![
                base(),
                Step::Adjust {
                    from: usize::MAX,
                    control: Control::Follow(&follow(1, "tip", "arm", 0)),
                },
            ],
        );
        held(
            &skeleton,
            vec![
                base(),
                Step::Adjust {
                    from: 0,
                    control: Control::Follow(&follow(1, "tip", "arm", 0)),
                },
                base(),
            ],
        );
        held(
            &rig(&["root", "ARM", "arm"], &[-1, 0, 1]),
            vec![
                base(),
                Step::Adjust {
                    from: 0,
                    control: Control::Follow(&follow(1, "arm", "root", 0)),
                },
            ],
        );
        for parents in [&[-1, 0][..], &[0, 0, 1], &[-1, 2, 0], &[-1, 0, -1]] {
            held(&rig(&names, parents), vec![base()]);
        }
    }
}
