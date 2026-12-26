use super::PoseHold;
use crate::{animation::Skeleton, playback::Reach};
use glam::{DMat4, DQuat};
use serde::Serialize;

const RIG: PoseHold = PoseHold("unresolved_reach_bones");
const PLANE: PoseHold = PoseHold("ambiguous_limb_plane");
const FRAME: PoseHold = PoseHold("unsupported_limb_transform");

#[derive(Serialize)]
pub(super) struct Residual {
    task: usize,
    requested_m: f64,
    attained_m: f64,
    limited: bool,
    residual_m: f64,
}

fn rigid(m: DMat4) -> Result<DQuat, PoseHold> {
    if !m.is_finite() || m.determinant() <= 0. {
        return Err(FRAME);
    }
    let (_, q, t) = m.to_scale_rotation_translation();
    let q = q.normalize();
    if !DMat4::from_rotation_translation(q, t).abs_diff_eq(m, 5e-5) {
        return Err(FRAME);
    }
    Ok(q)
}

fn solve(arm: [DMat4; 3], target: DMat4, amount: f64) -> Result<[DMat4; 3], PoseHold> {
    let [a, b, c] = arm.map(|m| m.w_axis.truncate());
    let [qa, qb, qc] = [rigid(arm[0])?, rigid(arm[1])?, rigid(arm[2])?];
    let desired = c.lerp(target.w_axis.truncate(), amount) - a;
    let goal = qc.slerp(rigid(target)?, amount);
    let u = b - a;
    let v = c - b;
    let (p, q) = (u.length(), v.length());
    if p < 1e-6 || q < 1e-6 || desired.length() < 1e-6 {
        return Err(PLANE);
    }
    let cos = -u.dot(v) / (p * q);
    if cos.abs() >= 1. - 1e-5 {
        return Err(PLANE);
    }
    let new_cos = ((p * p + q * q - desired.length_squared()) / (2. * p * q)).clamp(-1., 1.);
    let hinge = DQuat::from_axis_angle(v.cross(u).normalize(), new_cos.acos() - cos.acos());
    let end = u + hinge * v;
    let axis = end.try_normalize().ok_or(PLANE)?;
    let dir = desired.normalize();
    let cross = axis.cross(dir);
    let dot = axis.dot(dir);
    if end.length() < 1e-6 || dot < -1. + 1e-10 {
        return Err(PLANE);
    }
    let swing = DQuat::from_xyzw(cross.x, cross.y, cross.z, 1. + dot).normalize();
    Ok([
        DMat4::from_rotation_translation((swing * qa).normalize(), a),
        DMat4::from_rotation_translation((swing * hinge * qb).normalize(), a + swing * u),
        DMat4::from_rotation_translation(goal.normalize(), a + swing * end),
    ])
}

pub(super) fn apply(
    limb: &Reach,
    rig: &Skeleton,
    parents: &[Option<usize>],
    world: &[Option<DMat4>],
    locals: &mut [Option<DMat4>],
    resolve: impl Fn(&str) -> Option<usize>,
) -> Result<Residual, PoseHold> {
    let target = limb.target.as_deref().and_then(&resolve).ok_or(RIG)?;
    let end = resolve(&limb.end).ok_or(RIG)?;
    let mid = parents[end].ok_or(RIG)?;
    let start = parents[mid].ok_or(RIG)?;
    let outer = parents[start].ok_or(RIG)?;
    let mut bone = rig.names.iter().position(|k| k == &limb.end).ok_or(RIG)?;
    for expected in [mid, start] {
        bone = usize::try_from(rig.parents[bone]).map_err(|_| RIG)?;
        if resolve(&rig.names[bone]) != Some(expected) {
            return Err(RIG);
        }
    }
    let mut ancestor = Some(target);
    while let Some(node) = ancestor {
        if node == start {
            return Err(RIG);
        }
        ancestor = parents[node];
    }
    let old = [
        world[start].ok_or(RIG)?,
        world[mid].ok_or(RIG)?,
        world[end].ok_or(RIG)?,
    ];
    let goal = world[target].ok_or(RIG)?;
    let weight = f64::from(limb.weight_u8) / 255.;
    let updated = solve(old, goal, weight)?;
    let mut parent = world[outer].ok_or(RIG)?;
    rigid(parent)?;
    for (node, frame) in [start, mid, end].into_iter().zip(updated) {
        locals[node] = Some(parent.inverse() * frame);
        parent = frame;
    }
    let [a, b, c] = old.map(|m| m.w_axis.truncate());
    let desired = c.lerp(goal.w_axis.truncate(), weight);
    let attained = updated[2].w_axis.truncate();
    let requested_m = desired.distance(a);
    let (p, q) = (b.distance(a), c.distance(b));
    Ok(Residual {
        task: limb.task,
        requested_m,
        attained_m: attained.distance(a),
        limited: requested_m > p + q || requested_m < (p - q).abs(),
        residual_m: attained.distance(desired),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use glam::DVec3;
    fn at(v: DVec3) -> DMat4 {
        DMat4::from_translation(v)
    }
    const A: DVec3 = DVec3::new(0.5, -1., 2.);
    fn bent() -> [DMat4; 3] {
        [
            at(A),
            at(A + DVec3::X * 2.),
            at(A + DVec3::X * 2. + DVec3::Y),
        ]
    }
    #[test]
    fn reach_preserves_both_lengths_and_the_target_orientation() {
        let rot = DQuat::from_rotation_y(0.72);
        for d in [0.25, 1.25, 2., 4.] {
            let goal = DMat4::from_rotation_translation(rot, A + d * DVec3::Z);
            let arm = solve(bent(), goal, 1.).unwrap();
            let [a, b, c] = arm.map(|m| m.w_axis.truncate());
            assert!(a.abs_diff_eq(A, 1e-12));
            assert!((a.distance(b) - 2.).abs() < 1e-12);
            assert!((b.distance(c) - 1.).abs() < 1e-12);
            assert!(c.abs_diff_eq(A + DVec3::Z * d.clamp(1., 3.), 1e-12));
            assert!(rigid(arm[2]).unwrap().abs_diff_eq(rot, 1e-12));
        }
    }

    #[test]
    fn blend_moves_the_goal_before_solving() {
        let goal = at(A + DVec3::Z * 2.);
        let arm = bent();
        let same = solve(arm, goal, 0.).unwrap();
        for (m, n) in arm.into_iter().zip(same) {
            assert!(m.abs_diff_eq(n, 1e-12))
        }
        let half = solve(arm, goal, 0.5).unwrap();
        assert!(
            half[2]
                .w_axis
                .abs_diff_eq(arm[2].w_axis.lerp(goal.w_axis, 0.5), 1e-12)
        );
    }

    #[test]
    fn rejects_a_missing_bend_plane_or_a_moving_scale() {
        let straight = [at(A), at(A + DVec3::X), at(A + DVec3::X * 2.)];
        assert!(solve(straight, DMat4::IDENTITY, 1.).is_err());
        assert!(solve(bent(), at(A), 1.).is_err());
        assert!(solve(bent(), DMat4::from_scale(DVec3::splat(1.05)), 1.).is_err());
    }
}
