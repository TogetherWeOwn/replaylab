use crate::{geo::METERS_PER_UNIT, playback::Look};
use glam::{DMat4, DQuat, DVec3};

#[derive(Debug)]
pub(crate) struct LookHold(pub &'static str);
impl std::fmt::Display for LookHold {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}
impl std::error::Error for LookHold {}

const CHAIN: LookHold = LookHold("unresolved_look_bones");
const FRAME: LookHold = LookHold("unsupported_look_frame");
const ARC: LookHold = LookHold("ambiguous_look_direction");

pub(super) fn same_reference(rest: [f32; 8], exported: DMat4) -> bool {
    let [x, y, z, s, i, j, k, w] = rest.map(f64::from);
    let q = DQuat::from_xyzw(i, j, k, w);
    if s <= 0. || (q.length() - 1.).abs() > 5e-5 {
        return false;
    }
    let expected = DMat4::from_scale_rotation_translation(
        DVec3::splat(s),
        q.normalize(),
        DVec3::new(x, y, z) * METERS_PER_UNIT,
    );
    let to_source = DMat4::from_quat(DQuat::from_xyzw(0.5, 0.5, 0.5, 0.5));
    expected.abs_diff_eq(to_source * exported, 5e-5)
}

fn orientation(frame: DMat4) -> Result<DQuat, LookHold> {
    if !frame.is_finite() || frame.determinant() <= 0. {
        return Err(FRAME);
    }
    let (scale, rotation, pos) = frame.to_scale_rotation_translation();
    let unit = rotation.normalize();
    let uniform = DMat4::from_scale_rotation_translation(DVec3::splat(scale.x), unit, pos);
    if !uniform.abs_diff_eq(frame, 1e-5) {
        return Err(FRAME);
    }
    Ok(unit)
}

fn correction(frame: DMat4, target: DVec3, forward: DVec3) -> Result<DQuat, LookHold> {
    let desired = (target - frame.w_axis.truncate())
        .try_normalize()
        .ok_or(ARC)?;
    let dir = orientation(frame)? * forward;
    let cross = dir.cross(desired);
    let dot = dir.dot(desired);
    if dot < -1. + 1e-10 {
        return Err(ARC);
    }
    Ok(DQuat::from_xyzw(cross.x, cross.y, cross.z, 1. + dot).normalize())
}

fn angles(arc: DQuat, strength: f64) -> (f64, f64) {
    // In the exported scene Source's forward, left and up axes are Z, X and Y.
    let f = arc * DVec3::Z;
    let (yaw, pitch) = if f.z.hypot(f.x) > 0.001 {
        (f.x.atan2(f.z), (-f.y).atan2(f.z.hypot(f.x)))
    } else {
        let left = arc * DVec3::X;
        ((-left.z).atan2(left.x), (-f.y).atan2(f.z.hypot(f.x)))
    };
    let scaled = |r: f64| {
        if (r * strength).abs().to_degrees() > 0.001 {
            r * strength
        } else {
            0.
        }
    };
    (scaled(yaw), scaled(pitch))
}

pub(super) fn apply(
    turn: &Look,
    parents: &[Option<usize>],
    world: &[Option<DMat4>],
    locals: &mut [Option<DMat4>],
    resolve: impl Fn(&str) -> Option<usize>,
) -> Result<(), LookHold> {
    let bones = &turn.bones_tip_first;
    if bones.is_empty() || bones.len() != turn.weights_u8.len() || turn.offset.is_some() {
        return Err(CHAIN);
    }
    let nodes = bones
        .iter()
        .map(|name| resolve(name).ok_or(CHAIN))
        .collect::<Result<Vec<_>, _>>()?;
    for pair in nodes.windows(2) {
        if parents[pair[0]] != Some(pair[1]) {
            return Err(CHAIN);
        }
    }
    let tip = nodes[0];
    let top = *nodes.last().ok_or(CHAIN)?;
    let outer = parents[top].ok_or(CHAIN)?;
    let forward = DVec3::from_array(turn.forward);
    if (forward.length() - 1.).abs() > 3e-5 {
        return Err(ARC);
    }
    let forward = forward.normalize();
    let [x, y, z] = turn.target;
    let target = DVec3::new(y, z, x) * METERS_PER_UNIT;
    let strength = f64::from(turn.influence_u16) / 65535.;
    let arc = correction(world[tip].ok_or(CHAIN)?, target, forward)?;
    let (yaw, pitch) = angles(arc, strength);

    let mut parent = world[outer].ok_or(CHAIN)?;
    let mut moved = parent;
    // The global yaw rotations commute. Each local axis uses its initial parent.
    for (&node, &raw) in nodes.iter().zip(&turn.weights_u8).rev() {
        let frame = world[node].ok_or(CHAIN)?;
        let weight = f64::from(raw) / 255.;
        let local = parent.inverse() * frame;
        let (scale, _, pos) = local.to_scale_rotation_translation();
        let delta = DQuat::from_rotation_y(yaw * weight);
        let q = orientation(parent)?.inverse()
            * delta
            * orientation(frame)?
            * DQuat::from_rotation_z(pitch * weight);
        let mut next = DMat4::from_scale_rotation_translation(scale, q.normalize(), pos);
        if node == tip {
            let frame = moved * next;
            let rest = correction(frame, target, forward)?;
            let finish = DQuat::IDENTITY.slerp(rest, strength);
            let final_rotation = orientation(moved)?.inverse() * finish * orientation(frame)?;
            next = DMat4::from_scale_rotation_translation(scale, final_rotation.normalize(), pos);
        }
        locals[node] = Some(next);
        moved *= next;
        parent = frame;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn task(target: [f64; 3]) -> Look {
        Look {
            task: 1,
            bones_tip_first: vec!["eye".into(), "neck".into()],
            weights_u8: vec![127, 128],
            forward: [0., 0., 1.],
            offset: None,
            influence_u16: 65535,
            target,
        }
    }

    fn run(turn: &Look, outer: DMat4) -> Result<(DMat4, DMat4), LookHold> {
        let world = [
            Some(outer),
            Some(outer),
            Some(outer * DMat4::from_translation(DVec3::Z)),
        ];
        let mut locals = [None; 3];
        apply(
            turn,
            &[None, Some(0), Some(1)],
            &world,
            &mut locals,
            |s| match s {
                "eye" => Some(2),
                "neck" => Some(1),
                _ => None,
            },
        )?;
        let neck = outer * locals[1].unwrap();
        Ok((neck, neck * locals[2].unwrap()))
    }

    #[test]
    fn compare_world_frames_in_the_same_units_and_axis_order() {
        let rest = [3., 1., 2., 1., 0.5, 0.5, 0.5, 0.5];
        let p = DVec3::new(1., 2., 3.) * METERS_PER_UNIT;
        let exported = DMat4::from_translation(p);
        assert!(same_reference(rest, exported));
        assert!(!same_reference(
            rest,
            exported * DMat4::from_translation(DVec3::X * 0.001)
        ));
        assert!(!same_reference(
            rest,
            exported * DMat4::from_rotation_x(0.001)
        ));
        assert!(!same_reference(
            rest,
            DMat4::from_translation(p / METERS_PER_UNIT)
        ));
    }

    #[test]
    fn weighted_yaw_preserves_length_and_uses_the_moved_eye_as_pivot() {
        let (neck, eye) = run(&task([1. / METERS_PER_UNIT, 100., 0.]), DMat4::IDENTITY).unwrap();
        let a = std::f64::consts::FRAC_PI_2 * 128. / 255.;
        assert!(neck.abs_diff_eq(DMat4::from_rotation_y(a), 1e-12));
        let origin = eye.w_axis.truncate();
        assert!(origin.abs_diff_eq(DVec3::new(a.sin(), 0., a.cos()), 1e-12));
        let desired = (DVec3::new(100. * METERS_PER_UNIT, 0., 1.) - origin).normalize();
        assert!(eye.z_axis.truncate().abs_diff_eq(desired, 1e-12));
    }

    #[test]
    fn pitch_turns_on_the_local_axis_and_full_influence_faces_the_target() {
        let (neck, eye) = run(&task([1. / METERS_PER_UNIT, 0., 100.]), DMat4::IDENTITY).unwrap();
        let a = -std::f64::consts::FRAC_PI_2 * 128. / 255.;
        assert!(neck.abs_diff_eq(DMat4::from_rotation_z(a), 1e-12));
        assert!(eye.z_axis.truncate().abs_diff_eq(DVec3::Y, 1e-12));
    }

    #[test]
    fn zero_influence_leaves_pose_unchanged_under_rotated_parent() {
        let mut turn = task([50., -40., 15.]);
        turn.influence_u16 = 0;
        let parent = DMat4::from_rotation_x(0.7);
        let (neck, eye) = run(&turn, parent).unwrap();
        assert!(neck.abs_diff_eq(parent, 1e-12));
        assert!(eye.abs_diff_eq(parent * DMat4::from_translation(DVec3::Z), 1e-12));
    }

    #[test]
    fn hold_ambiguous_directions_offsets_incompatible_chains_and_deformed_parents() {
        for x in [0., 1. / METERS_PER_UNIT] {
            assert!(run(&task([x, 0., 0.]), DMat4::IDENTITY).is_err());
        }
        let mut turn = task([10., 20., 30.]);
        assert!(run(&turn, DMat4::from_scale(DVec3::new(1., 2., 1.))).is_err());
        turn.offset = Some([0.; 3]);
        assert!(run(&turn, DMat4::IDENTITY).is_err());
        turn.offset = None;
        turn.bones_tip_first.swap(0, 1);
        assert!(run(&turn, DMat4::IDENTITY).is_err());
        turn.bones_tip_first[0] = "other".into();
        assert!(run(&turn, DMat4::IDENTITY).is_err());
    }
}
