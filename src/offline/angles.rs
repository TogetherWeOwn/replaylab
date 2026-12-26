//! Rank local camera views from player trails and teams. Only the renderer decides visibility.
use super::{
    plan::Shot,
    player::WARMUP,
    practice_plan::{BEGIN, Practice, RATE, pair_camera},
};
use anyhow::{Context, Result, ensure};
use std::collections::{BTreeMap, BTreeSet};
use std::f64::consts::TAU;
pub(super) fn turn(angle: f64, period: f64) -> f64 {
    angle - (angle / period).round_ties_even() * period
}
struct View {
    tick: u32,
    pair: [u16; 2],
    heroes: [u32; 2],
    pose: [f64; 5],
    score: f64,
}
fn camera(a: [f64; 3], b: [f64; 3], trail: impl Iterator<Item = [f64; 3]>) -> ([f64; 5], f64) {
    let mid: [f64; 3] = std::array::from_fn(|i| (a[i] + b[i]) * 0.5);
    let mut best = -1.;
    let mut pose = pair_camera(a, b);
    for [x, y, z] in trail {
        let dx = mid[0] - x;
        let dy = mid[1] - y;
        let depth = dx.hypot(dy);
        if !(170. ..=500.).contains(&depth) || (z - mid[2]).abs() > 48. {
            continue;
        }
        let yaw = dy.atan2(dx);
        let [one, two] = [a, b].map(|p| turn((p[1] - y).atan2(p[0] - x) - yaw, TAU));
        let span = (two - one).abs();
        if one.min(two) < -0.75 || one.max(two) > 0.75 || span < 0.48 {
            continue;
        }
        let score = 1. - (depth - 265.).abs() / 500. - (span - 1.).abs() / 2.;
        if score > best {
            best = score;
            let pitch = (z + 132. - mid[2] - 44.).atan2(depth);
            pose = [x, y, z + 132., pitch.to_degrees(), yaw.to_degrees()];
        }
    }
    (pose, best)
}
fn candidates(p: &Practice) -> Result<Vec<View>> {
    let mut list = Vec::new();
    for tick in (BEGIN + WARMUP..p.last).step_by((RATE / 4) as usize) {
        let t = tick - WARMUP;
        let early = p
            .sample(t)?
            .players
            .iter()
            .filter(|a| a.standing())
            .map(|a| (a.entity, a))
            .collect::<BTreeMap<_, _>>();
        let mut trails = BTreeMap::<u16, Vec<[f64; 3]>>::new();
        for back in [RATE / 2, RATE, 3 * RATE / 2] {
            if t - back >= BEGIN {
                for prior in &p.sample(t - back)?.players {
                    if prior.standing()
                        && early.get(&prior.entity).is_some_and(|a| prior.matches(a))
                    {
                        trails.entry(prior.entity).or_default().push(prior.xyz());
                    }
                }
            }
        }
        for (&i, a) in &early {
            for (&j, b) in early.range((i + 1)..) {
                let u = a.xyz();
                let v = b.xyz();
                let gap = (u[0] - v[0]).hypot(u[1] - v[1]);
                if !(110. ..=600.).contains(&gap) || (u[2] - v[2]).abs() > 75. {
                    continue;
                }
                let trail = [i, j]
                    .into_iter()
                    .filter_map(|key| trails.get(&key))
                    .flatten()
                    .copied();
                let (pose, base) = camera(u, v, trail);
                let score =
                    base + (if a.team != b.team { 1.5 } else { 0. }) - (gap - 310.).abs() / 400.;
                list.push(View {
                    tick,
                    pair: [i, j],
                    heroes: [a.hero_id, b.hero_id],
                    pose,
                    score,
                });
            }
        }
    }
    Ok(list)
}
pub(super) fn select(p: &Practice, limit: usize) -> Result<Vec<Shot>> {
    let mut pool = candidates(p)?;
    let mut shots = Vec::new();
    let mut seen = BTreeSet::new();
    let mut seconds = BTreeSet::new();
    while !pool.is_empty() && shots.len() < limit {
        let priority = |v: &View| {
            v.score
                + 2. * v.heroes.iter().filter(|&&id| !seen.contains(&id)).count() as f64
                + if seconds.contains(&(v.tick / RATE)) {
                    0.
                } else {
                    2.
                }
        };
        pool.sort_by(|a, b| priority(a).total_cmp(&priority(b)));
        while let Some(v) = pool.pop() {
            let (tilt, pan) = [(0., 0.), (10., -6.), (-10., 6.)][shots.len() % 3];
            let mut pose = v.pose;
            pose[3] += tilt;
            pose[4] += pan;
            if let Ok(shot) = p.request(v.tick, Some(v.pair), Some(pose)) {
                seen.extend(v.heroes);
                seconds.insert(v.tick / RATE);
                shots.push(shot);
                pool.retain(|other| other.tick != v.tick);
                break;
            }
        }
    }
    Ok(shots)
}
#[derive(clap::ValueEnum, Clone, Copy, PartialEq, Eq)]
pub(super) enum Side {
    Suggested,
    Reverse,
    Both,
}
pub(super) fn ranked(p: &Practice, rank: usize, side: Side, tilt: f64) -> Result<Vec<Shot>> {
    ensure!(
        (1..p.last as usize).contains(&rank),
        "Invalid one-based camera rank"
    );
    let mut views = select(p, rank)?;
    ensure!(views.len() == rank, "Only {} suggested views", views.len());
    let shot = views.pop().context("No suitable camera")?;
    let ids = [shot.hero.entity, shot.unit.entity];
    let [x, y, z, pitch, yaw, _] = shot.pose;
    let front = p.request(shot.tick, Some(ids), Some([x, y, z, pitch + tilt, yaw]))?;
    if side == Side::Suggested {
        return Ok(vec![front]);
    }
    let players = &p.sample(shot.tick - WARMUP)?.players;
    let [a, b] = ids.map(|id| players.iter().find(|pawn| pawn.entity == id).unwrap().xyz());
    let rev = p.request(
        shot.tick,
        Some(ids),
        Some([
            a[0] + b[0] - x,
            a[1] + b[1] - y,
            z,
            pitch + tilt,
            turn(yaw + 180., 360.),
        ]),
    )?;
    Ok(if side == Side::Reverse {
        vec![rev]
    } else {
        vec![front, rev]
    })
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn signed_angle_wrap() {
        assert_eq!(turn(359., 360.), -1.);
        assert_eq!(turn(180., 360.), 180.);
        assert_eq!(turn(540., 360.), -180.);
    }
}
