#[path = "fights.rs"]
pub(crate) mod fights;
use crate::{
    geo::Map,
    replay::{Actor, Frame, Index},
    viewport::Viewport,
    *,
};
use glam::Vec3;
use rayon::prelude::*;
#[path = "controls.rs"]
pub mod controls;
#[path = "events.rs"]
pub mod events;
#[path = "guardian.rs"]
pub mod guardian;
#[path = "scout.rs"]
pub mod scout;
const M: f32 = 1. / 0.0254;
const BODY_HEIGHTS: [f32; 7] = [0.08, 0.5, 1.0, 1.5, 1.8, 2.1, 2.45];
const BODY_OFFSETS: [f32; 5] = [-0.65, -0.33, 0., 0.33, 0.65];
#[derive(Serialize, Deserialize)]
struct Candidate {
    tick: u32,
    engine: u32,
    viewer: Option<u32>,
    target: u32,
    serial: u32,
    identity: String,
    mode: String,
    position: [f32; 3],
    angles: [f32; 2],
    clip: bool,
    clear: u32,
    foreground: u32,
    mask: u32,
    front: bool,
    back: bool,
    center: [f32; 2],
    command: String,
    pre_roll: u32,
}
pub(crate) struct View {
    eye: Vec3,
    dir: Vec3,
    right: Vec3,
    down: Vec3,
    angles: [f32; 2],
    slot: Option<u32>,
    clip: bool,
}
fn axes(angles: [f32; 2]) -> (Vec3, Vec3, Vec3) {
    let (s, c) = angles[1].to_radians().sin_cos();
    let (v, u) = angles[0].to_radians().sin_cos();
    let dir = Vec3::new(u * c, u * s, -v);
    let right = Vec3::new(s, -c, 0.);
    (dir, right, dir.cross(right))
}
// Recompute the numeric pose from a scout row. Never accept its recorded
// clear counts as evidence, and never pass a stored command to the game.
fn fly_view(position: [f32; 3], angles: [f32; 2]) -> View {
    let (dir, right, down) = axes(angles);
    View {
        eye: Vec3::from(position),
        dir,
        right,
        down,
        angles,
        slot: None,
        clip: false,
    }
}

fn fits_subject(a: &Actor, v: &View) -> bool {
    framing(subject(a)).is_none_or(|profile| profile.fits(Vec3::from(a.pos), v))
}
fn ready_for_camera(a: &Actor) -> bool {
    a.known_form()
        && (a.kind != "CNPC_Trooper" || a.trooper_history == Some(true))
        && (a.kind != "CNPC_FamiliarHelper"
            || a.helper_history.as_ref().is_some_and(|h| h.steady()))
}

fn visible_actor(a: &Actor) -> bool {
    a.hero.is_some_and(|id| id > 0) && a.in_stream != Some(false) && a.hp.is_some_and(|hp| hp > 0)
}
// Camera heuristics for unusual pivots. These are never label dimensions.
// The lantern rig hangs above the spawn point. Its strong variant is scaled
// to 1.65 on client 6916. A floor-height fly cam clipped everything but a tassel.
fn custom_view(definition: &str) -> Option<(f32, f32)> {
    Some(match definition {
        // Frame the altar and some of its effects for context. Only the
        // solid effigy is eligible. Keep visibility rays on the wood.
        "npc_boss_tier3" => (16.6, 30.2),
        "alt_npc_boss_tier3" => (6.4, 16.8),
        // Static heights are about 3.18 m and 4.61 m on client 6916.
        "citadel_chesspiece_bishop" => (1.65, 5.4),
        "citadel_chesspiece_queen" => (2.43, 6.9),
        "neutral_lantern_strong" => (3.4, 6.4),
        "neutral_lantern_normal" => (1.7, 4.7),
        "neutral_lantern_weak" => (1., 3.8),
        "neutral_sinners_sacrifice" => (1.84, 5.9),
        "npc_neutral_bug" => (0.06, 1.55),
        "npc_familiar_helper" => (0.25, 2.),
        "npc_neutral_bug_rat" | "npc_neutral_bug_rat_swarm" => (0.32, 2.4),
        "neutral_mushroom_strong" => (2.05, 6.3),
        "neutral_underground_strong" | "neutral_library_strong" => (1.8, 6.2),
        "neutral_barrel_01_strong" | "neutral_barrel_02_strong" => (1.68, 5.9),
        "neutral_specimen_strong" | "neutral_plant_strong" | "neutral_drain_creature_strong" => {
            (1.52, 5.6)
        }
        _ => return None,
    })
}
fn subject(a: &Actor) -> &str {
    a.unit
        .as_ref()
        .and_then(|u| u.definition.as_deref())
        .unwrap_or_default()
}
// The retail spectator camera returned 306.875 for 306.857 degrees.
// Select whole-degree yaw before tracing so the checked position and rays
// correspond to a reproducible camera. Keep the receipt tolerance strict.
fn fly_yaw(seed: u32, i: u32, count: u32) -> f32 {
    debug_assert!((1..=360).contains(&count) && i < count);
    let offset = (360 * i + count / 2) / count;
    ((seed % 360 + offset) % 360) as f32
}
#[test]
fn reproducible_headings_even_when_count_does_not_divide_360() {
    assert_eq!(fly_yaw(7680 ^ 84, 4, 14), 307.);
    for n in 1..=360 {
        let mut seen = [false; 360];
        for i in 0..n {
            let v = fly_yaw(u32::MAX, i, n);
            assert!((0.0..360.).contains(&v) && v.fract() == 0.);
            let k = v as usize;
            assert!(!seen[k]);
            seen[k] = true;
            let ideal = (u32::MAX % 360) as f64 + (360 * i) as f64 / n as f64;
            let delta = (v as f64 - ideal + 180.).rem_euclid(360.) - 180.;
            assert!(delta.abs() <= 0.500001);
        }
    }
}

// Shift the optical axis, never the pixels. Reproject the entire scene with
// this pose before ranking it. No image crop or label translation is involved.
fn varied_look([pitch, yaw]: [f32; 2], mid: u32, tick: u32, entity: u32, i: u32) -> [f32; 2] {
    let n = mid
        .wrapping_mul(17)
        .wrapping_add(tick / 64)
        .wrapping_add(entity.wrapping_mul(7))
        .wrapping_add(i.wrapping_mul(5));
    let side = [-32., 9., 26., -18., 32., -9., -26., 18.][(n % 8) as usize];
    let up = [-18., 0., 18.][(n % 3) as usize];
    [pitch + up, (yaw + side).rem_euclid(360.)]
}

#[test]
fn varied_pose_moves_subject_on_both_axes_without_changing_the_eye() {
    for pitch in [-19., 0., 13., 18., 61.] {
        let aim = [pitch, 357.];
        let forward = axes(aim).0;
        let mut sides = [false; 2];
        let mut levels = [false; 2];
        let mut grid = [false; 9];
        for i in 0..24 {
            let angles = varied_look(aim, 158459390, 8320, 86, i);
            assert!((0.0..360.).contains(&angles[1]));
            assert!(angles.iter().all(|v| v.fract() == 0.));
            let (d, r, down) = axes(angles);
            let z = forward.dot(d);
            let x = 0.5 + 0.375 * forward.dot(r) / z;
            let y = 0.5 + (2. / 3.) * forward.dot(down) / z;
            assert!(z > 0. && (0.18..0.82).contains(&x) && (0.21..0.79).contains(&y));
            grid[(y * 3.) as usize * 3 + (x * 3.) as usize] = true;
            sides[usize::from(x > 0.5)] = true;
            levels[usize::from(y > 0.5)] = true;
        }
        assert!(sides.into_iter().chain(levels).all(|ok| ok));
        if pitch.abs() <= 19. {
            assert!(
                grid.into_iter().all(|cell| cell),
                "missing camera regions for {pitch}"
            );
        }
    }
}

// Measured fly-camera framing for tall equipment and low floor creatures.
// Keep it separate from occlusion probes. A probe at the chest does not
// cover a banner tip, and neither of these estimates is a label.
#[derive(Clone, Copy)]
struct Framing {
    aim: f32,
    distance: f32,
    bottom: f32,
    top: f32,
}
fn framing(definition: &str) -> Option<Framing> {
    let (aim, distance, bottom, top) = match definition {
        "npc_boss_tier1" | "alt_npc_boss_tier1" => (3.4, 11.0, -0.4, 7.6),
        "trooper_medic" => (1.5, 5.6, -0.35, 3.55),
        "npc_base_defense_sentry" => (1.7, 7.8, -0.75, 4.2),
        "npc_nurse_leech" => (0.25, 2.25, -0.15, 0.68),
        // The tall coiled body extends below the origin in some views.
        // Leave room for the tip of the tail and the crown when panning.
        "npc_super_neutral" => (4.4, 17.5, -1.7, 11.0),
        // Sapphire's book and Amber's upper speaker both extend well
        // above the monument's visibility probes.
        "destroyable_building" => (5.4, 18.5, -1.0, 12.3),
        // The Amber halo can lean far past the rays. The Sapphire
        // effigy wears a taller crown than the shoulders suggest.
        "npc_barrack_boss_amber" | "npc_barrack_boss_sapphire" => (6.2, 20.0, -1.2, 13.8),
        "alt_npc_boss_tier3" => (7.5, 23.0, -1.5, 16.8),
        // Leave the Bookmoth's ribbon and the wide theatre costume in view.
        "neutral_library_weak" => (1.55, 5.8, -0.35, 3.35),
        "neutral_theater_strong" => (1.65, 7.0, -0.5, 3.8),
        _ => return None,
    };
    Some(Framing {
        aim,
        distance,
        bottom,
        top,
    })
}
impl Framing {
    fn fits(self, base: Vec3, v: &View) -> bool {
        [self.bottom, self.top].into_iter().all(|h| {
            let p = base + Vec3::Z * (h * M) - v.eye;
            let z = p.dot(v.dir);
            z > 8. && (0.045..0.955).contains(&(0.5 + (2. / 3.) * p.dot(v.down) / z))
        })
    }
}
#[test]
fn keep_flag_and_staff_tips_in_frame() {
    for k in [
        "npc_boss_tier1",
        "alt_npc_boss_tier1",
        "trooper_medic",
        "npc_base_defense_sentry",
        "npc_nurse_leech",
        "npc_super_neutral",
        "destroyable_building",
        "npc_barrack_boss_amber",
        "npc_barrack_boss_sapphire",
        "alt_npc_boss_tier3",
        "neutral_library_weak",
        "neutral_theater_strong",
    ] {
        let f = framing(k).unwrap();
        for i in 0..3 {
            let angles = [incline(k, i), 0.];
            let (dir, right, down) = axes(angles);
            let v = View {
                eye: (Vec3::Z * f.aim - dir * f.distance) * M,
                dir,
                right,
                down,
                angles,
                slot: None,
                clip: false,
            };
            assert!(f.fits(Vec3::ZERO, &v), "{k} {i}");
        }
    }
    let angles = [26., 18.];
    let (dir, right, down) = axes(angles);
    let v = View {
        eye: (Vec3::Z * 1.8 - axes([8., 0.]).0 * 9.) * M,
        dir,
        right,
        down,
        angles,
        slot: None,
        clip: false,
    };
    assert!(!framing("npc_boss_tier1").unwrap().fits(Vec3::ZERO, &v));
    assert!(framing("unknown").is_none());
}
#[test]
fn allow_room_above_and_below_the_midboss() {
    // At 16:9 this low framing left about three pixels below the tail.
    // The corresponding high framing cuts the top of the head off.
    let f = framing("npc_super_neutral").unwrap();
    let fits = |eye: Vec3, angles: [f32; 2]| {
        let (dir, right, down) = axes(angles);
        f.fits(
            Vec3::ZERO,
            &View {
                eye,
                dir,
                right,
                down,
                angles,
                slot: None,
                clip: false,
            },
        )
    };
    assert!(!fits(Vec3::new(427.7, -398.84, 200.3), [-10., 105.]));
    assert!(!fits(Vec3::new(482.58, -313.39, 250.96), [31., 115.]));
    let eye = (Vec3::Z * f.aim - axes([8., 105.]).0 * f.distance) * M;
    assert!(fits(eye, [8., 105.]));
    assert!(fits(eye, [8., 123.]));
}
#[test]
fn shrine_top_can_be_cut_off_despite_clear_rays() {
    let framing = framing("destroyable_building").unwrap();
    let angles = [26., 13.];
    let (dir, right, down) = axes(angles);
    let view = View {
        eye: Vec3::new(2244.625, 7732.75, 1207.),
        dir,
        right,
        down,
        angles,
        slot: None,
        clip: false,
    };
    assert!(!framing.fits(Vec3::new(2816., 7536., 1000.), &view));
}
#[test]
fn keep_high_camera_views_clear_of_the_upper_border() {
    // Measured positions from edge cases and an unobstructed view.
    // The usual 35 probes all passed in each case.
    for (definition, base, eye, angles, keep) in [
        (
            "neutral_library_weak",
            [-4480., 2240., 256.03125],
            [-4625.447, 2338.105, 306.278],
            [26., 294.],
            false,
        ),
        (
            "neutral_theater_strong",
            [3861.5312, 3839.1562, 448.03125],
            [3693.448, 3850.91, 528.369],
            [18., 28.],
            false,
        ),
        (
            "npc_barrack_boss_amber",
            [-1488., -5458.6875, 640.96875],
            [-1128.419, -5805.931, 1113.033],
            [35., 168.],
            false,
        ),
        (
            "alt_npc_boss_tier3",
            [1280., 8048., 632.],
            [1396.122, 7221.746, 1468.203],
            [53., 72.],
            false,
        ),
        (
            "npc_barrack_boss_sapphire",
            [-480., 6788., 640.03125],
            [-839.581, 6440.757, 1112.096],
            [17., 70.],
            true,
        ),
    ] {
        let (dir, right, down) = axes(angles);
        let v = View {
            eye: Vec3::from(eye),
            dir,
            right,
            down,
            angles,
            slot: None,
            clip: false,
        };
        assert_eq!(
            framing(definition).unwrap().fits(Vec3::from(base), &v),
            keep,
            "{definition}"
        );
    }
}
fn incline(definition: &str, i: u32) -> f32 {
    let n = (i % 3) as usize;
    match definition {
        "npc_boss_tier3" => [-14., -19., -8.][n],
        "alt_npc_boss_tier3" => [0., -9., 5.][n],
        "npc_neutral_bug" => [49., 61., 34.][n],
        "npc_nurse_leech" => [32., 46., 58.][n],
        "npc_neutral_bug_rat" | "npc_neutral_bug_rat_swarm" => [22., 33., 42.][n],
        k if k.starts_with("neutral_lantern_") => [-12., 0., 9.][n],
        _ => [8., 13., 18.][n],
    }
}
#[test]
fn subjects_at_different_scales_fit_the_planned_view() {
    // Same 16:9 vertical FOV as inspect_view. Exercise both ends of a
    // conservative height range before sending a view for actual pixel review.
    for (definition, top) in [
        ("npc_boss_tier3", 35.),
        ("alt_npc_boss_tier3", 13.),
        ("citadel_chesspiece_bishop", 3.55),
        ("citadel_chesspiece_queen", 5.1),
        ("neutral_lantern_strong", 6.75),
        ("neutral_lantern_normal", 3.21),
        ("neutral_sinners_sacrifice", 3.68),
        ("npc_neutral_bug", 0.08),
        ("neutral_barrel_01_strong", 3.42),
    ] {
        let (height, distance) = custom_view(definition).unwrap();
        for i in 0..3 {
            let (dir, _, down) = axes([incline(definition, i), 15.]);
            let eye = Vec3::Z * height - dir * distance;
            assert!(eye.z > 0.);
            for point in [0., top] {
                let q = Vec3::Z * point - eye;
                let v = 0.5 + (2. / 3.) * q.dot(down) / q.dot(dir);
                assert!((0.05..0.95).contains(&v), "{definition}: {v}");
            }
        }
    }
    assert!(custom_view("unknown").is_none());
}

// Aiming and ray sampling only. This height never defines the edges of a label.
fn pivot_height(a: &Actor) -> f32 {
    if a.orb.is_some() || a.skull.is_some() || a.pickup.is_some() {
        return 0.;
    }
    if subject(a) == "npc_boss_tier3" {
        return 10.4;
    }
    if let Some((height, _)) = custom_view(subject(a)) {
        return height;
    }
    match a.unit.as_ref().and_then(|u| u.class.as_deref()) {
        Some(k) if k.starts_with("walker_") || k.starts_with("patron_") => 3.5,
        Some(k) if k.starts_with("guardian_") => 1.8,
        Some(k) if k.starts_with("base_guardian_") || k.starts_with("shrine_") => 3.1,
        Some("neutral_midboss") => 3.,
        Some(k) if k.starts_with("trooper_") => 0.78,
        Some(k) if k.starts_with("neutral_") => 0.65,
        _ => 1.,
    }
}
// Only clear the subject's own skinned material. Other actors and
// world surfaces still need inspection, even on a clear shot.
fn shrine_origin(a: &Actor) -> Option<Vec3> {
    (subject(a) == "destroyable_building"
        && a.unit
            .as_ref()
            .and_then(|u| u.class.as_deref())
            .is_some_and(|k| matches!(k, "shrine_amber" | "shrine_sapphire")))
    .then(|| Vec3::from(a.pos))
}
fn point_test(map: &Map, f: &Frame, v: &View, a: &Actor, id: &str) -> Option<Candidate> {
    let size = pivot_height(a);
    let base = Vec3::from(a.pos);
    let uv = |pt: Vec3| {
        let diff = pt - v.eye;
        let depth = diff.dot(v.dir);
        if depth < 8. {
            return None;
        }
        let x = 0.5 + 0.375 * diff.dot(v.right) / depth;
        let y = 0.5 + 0.375 * 16. / 9. * diff.dot(v.down) / depth;
        ((0.0..1.).contains(&x) && (0.0..1.).contains(&y)).then_some([x, y])
    };
    let center = uv(base + Vec3::Z * size * M)?;
    let mut clear = 0;
    let mut foreground = 0;
    let mut mask = 0;
    let mut front = false;
    let mut back = false;
    for h in [0.18, 0.55, 0.95, 1.35, 1.72] {
        for w in [-0.26, 0., 0.26] {
            let p = base
                + M * (v.right * w * if size == 0. { 0.4 } else { size }
                    + Vec3::Z
                        * if size == 0. {
                            (h - 0.95) * 0.14
                        } else {
                            h * size
                        });
            if uv(p).is_none() {
                continue;
            }
            let hit = map.trace_to(v.eye, p, shrine_origin(a));
            mask |= hit.surface_mask;
            front |= hit.front;
            back |= hit.back;
            if hit.wall.is_some() {
                continue;
            }
            let ray = p - v.eye;
            if f.actors.iter().any(|b| {
                if a.entity == b.entity
                    || b.unit
                        .as_ref()
                        .is_some_and(|u| !u.in_stream || u.reason.as_deref() == Some("carrier"))
                    || !b.review_candidate()
                    || !(b.hero.is_some() || b.kind.starts_with("CNPC_"))
                {
                    return false;
                }
                let delta = Vec3::from(b.pos) + Vec3::Z * M - v.eye;
                let t = delta.dot(ray) / ray.length_squared();
                let q = delta - t * ray;
                t > 0.005 && t < 0.995 && q.truncate().length() < 0.47 * M && q.z.abs() < 1.12 * M
            }) {
                foreground += 1;
                continue;
            }
            clear += 1;
        }
    }
    let command = match v.slot {
        Some(s) => format!("spec_player {s}"),
        None => format!(
            "spec_goto {:.3} {:.3} {:.3} {:.3} {:.3}",
            v.eye.x, v.eye.y, v.eye.z, v.angles[0], v.angles[1]
        ),
    };
    Some(Candidate {
        tick: f.tick,
        engine: f.net,
        viewer: v.slot,
        target: a.entity,
        serial: a.serial,
        identity: id.into(),
        mode: if v.slot.is_some() { "player" } else { "fly" }.into(),
        position: v.eye.to_array(),
        angles: v.angles,
        clip: v.clip,
        clear,
        foreground,
        mask,
        front,
        back,
        center,
        command,
        pre_roll: f.tick.saturating_sub(128).max(1),
    })
}
#[derive(Clone, Copy, Default)]
struct Pattern {
    varied: bool,
    elevation: Option<i32>,
}
impl Pattern {
    fn pitch(self, definition: &str, i: u32) -> f32 {
        self.elevation
            .map(|v| v as f32)
            .unwrap_or_else(|| incline(definition, i))
    }
}
#[test]
fn elevation_changes_the_eye_without_changing_the_default() {
    let elevated = Pattern {
        varied: true,
        elevation: Some(50),
    };
    for i in 0..8 {
        assert_eq!(
            Pattern::default().pitch("trooper_normal", i),
            incline("trooper_normal", i)
        );
        let p = elevated.pitch("neutral_barrel_01_weak", i);
        let eye = -axes([p, 317.]).0 * 5.;
        assert!(eye.z > 3.8 && eye.z < 3.9);
        let offset = varied_look([p, 317.], 8, 6280, 3529, i);
        assert!(offset[0].abs() < 88.);
    }
}
fn frame(
    map: &Map,
    index: &Index,
    f: &Frame,
    filter: Option<u32>,
    fly: u32,
    unit_filter: Option<&str>,
    pattern: Pattern,
) -> Vec<Candidate> {
    let Some(now) = index.seconds(f) else {
        return vec![];
    };
    let mut out = vec![];
    for a in &f.actors {
        if filter.is_some() && filter != a.hero {
            continue;
        }
        if let Some(key) = unit_filter
            && !a
                .unit
                .as_ref()
                .and_then(|v| v.class.as_deref())
                .is_some_and(|s| s == key || npc::visual(s) == key)
        {
            continue;
        }
        // Never aim an automated view at a returning trooper. Keep it in
        // the list of possible secondary subjects for full-frame review.
        if !ready_for_camera(a) {
            continue;
        }
        let id = if visible_actor(a) {
            format!("hero_{}", a.hero.unwrap())
        } else if let Some((_, start, open, close, _)) = a.orb {
            if a.in_stream != Some(true) || now < start as f64 || now >= close as f64 {
                continue;
            }
            if (now - open as f64).abs() < 0.05 || close as f64 - now < 0.05 {
                "orb_boundary"
            } else if now < open as f64 {
                "orb_closed"
            } else {
                "orb_window"
            }
            .into()
        } else if a.skull.is_some() && a.in_stream == Some(true) && a.hp.unwrap_or(0) > 0 {
            "deadhead".into()
        } else if let Some(key) = a
            .unit
            .as_ref()
            .filter(|v| v.in_stream)
            .and_then(|v| v.class.as_ref())
            && a.review_candidate()
            && npc::target(key)
        {
            key.clone()
        } else {
            continue;
        };
        let framing = framing(subject(a));
        let profile = framing
            .map(|s| (s.aim, s.distance))
            .or_else(|| custom_view(subject(a)));
        let aim = profile
            .map(|(height, _)| height)
            .unwrap_or_else(|| pivot_height(a));
        let pivot = Vec3::from(a.pos) + Vec3::Z * aim * M;
        for i in 0..fly {
            let angles = [
                pattern.pitch(subject(a), i),
                fly_yaw(f.tick ^ a.entity, i, fly),
            ];
            let eye = pivot
                - axes(angles).0
                    * if let Some((_, distance)) = profile {
                        (1. + (i % 4) as f32 * 0.18) * distance * M
                    } else if a.unit.is_some() {
                        (5. + (i % 4) as f32 * 2.) * M * pivot_height(a).max(0.9)
                    } else if visible_actor(a) {
                        (6. + (i % 4) as f32 * 2.) * M
                    } else {
                        210.
                    };
            if map.trace_to(eye, pivot, shrine_origin(a)).wall.is_some() {
                continue;
            }
            let angles = if pattern.varied {
                varied_look(angles, index.match_id, f.tick, a.entity, i)
            } else {
                angles
            };
            let v = fly_view(eye.to_array(), angles);
            if fits_subject(a, &v)
                && let Some(row) = point_test(map, f, &v, a, &id)
            {
                out.push(row)
            }
        }
    }
    out
}
pub fn run(
    home: &Path,
    path: &Path,
    out: &Path,
    hero: Option<u32>,
    fly: u32,
    unit: Option<&str>,
) -> Result<()> {
    ensure!(
        (1..=360).contains(&fly),
        "Choose 1 to 360 free-camera views"
    );
    let s = install::identity()?.1;
    let idx: Index = read(&path.join("index.json"))?;
    idx.active()?;
    ensure!(
        !idx.needs_hero_models(),
        "Re-index with hero model evidence into a fresh directory"
    );
    ensure!(s.client == idx.client, "Stale index");
    if unit.is_some()
        || idx
            .frames
            .iter()
            .flat_map(|f| &f.actors)
            .any(|a| a.unit.is_some())
    {
        let registry = npc::Catalog::training(home)?;
        registry.verify(&idx, &path.join("npcs.json"))?;
        if let Some(key) = unit {
            ensure!(
                hero.is_none()
                    && npc::target(key)
                    && (registry.classes().contains(key)
                        || registry.visual_classes().contains(key)),
                "Choose one eligible unit target and omit --hero"
            );
        }
    }
    ensure!(!out.exists(), "Choose a new queue path");
    let dir = install::active(home, &s)?;
    let roster = install::heroes(&dir)?;
    for a in idx
        .frames
        .iter()
        .flat_map(|f| &f.actors)
        .filter(|a| visible_actor(a))
    {
        ensure!(
            roster.contains_key(&a.hero.unwrap()),
            "Unrecognized hero ID. Hold this recording."
        );
    }
    let map = Map::open(&dir)?;
    let rows: Vec<_> = idx
        .frames
        .par_iter()
        .flat_map_iter(|f| frame(&map, &idx, f, hero, fly, unit, Pattern::default()))
        .filter(|r| r.viewer.is_some() || !map.enclosure(r.position).suspect)
        .collect();
    let mut rows = rows;
    rows.sort_by_key(|r| (r.tick, r.viewer, r.target, r.angles[1].to_bits()));
    println!(
        "{} candidates. {} with clear samples. All pending pixel review.",
        rows.len(),
        rows.iter().filter(|r| r.clear > 0).count()
    );
    write(
        out,
        &serde_json::json!({"source":s,"match_id":idx.match_id,"demo":idx.demo,"status":"pending","rows":rows}),
    )
}
#[test]
fn basis() {
    let (f, r, d) = axes([0., 0.]);
    assert_eq!(f, Vec3::X);
    assert_eq!(r, -Vec3::Y);
    assert_eq!(d, -Vec3::Z);
}

#[derive(Serialize)]
pub(crate) struct Projected {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hero_model: Option<crate::replay::appearance::HeroModel>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub zipline_lane: Option<u32>,
    pub id: u32,
    pub class: String,
    pub x: f32,
    pub y: f32,
    pub depth_m: f32,
    pub clear: usize,
    pub on_screen: usize,
    pub surface_mask: u32,
    pub watch: bool,
    pub edge_check: bool,
    pub tip_only: bool,
    pub hand_only: bool,
    pub shrine_only: bool,
    pub primary: bool,
    pub transitioning: bool,
}
impl Projected {
    pub(crate) fn partial_structure(&self) -> bool {
        self.tip_only || self.hand_only || self.shrine_only
    }
}
// A map ray can hit scenery that is missing in the replay. Near a border
// even a small pose error can hide a second subject from the ray grid.
// Use twice the projected pivot height as a conservative margin.
fn edge_check([x, y, z]: [f32; 3], scale: f32, area: Viewport) -> bool {
    let margin = 2. * (area.source[0] as f32 * 0.375) * scale / z;
    let [w, h] = area.size;
    let x = x - area.offset[0] as f32;
    let y = y - area.offset[1] as f32;
    x.min(w as f32 - x).min(y).min(h as f32 - y) <= margin
}
#[test]
fn blocked_trooper_at_the_edge_still_requires_review() {
    for v in [
        [31., 447., 37.4],
        [2529., 447., 37.4],
        [1280., 1418., 37.4],
        [1280., 26., 37.4],
    ] {
        assert!(edge_check(v, 0.78, Viewport::full([2560, 1440])));
        assert!(edge_check(
            [v[0] / 8., v[1] / 8., v[2]],
            0.78,
            Viewport::full([320, 180])
        ));
    }
    assert!(!edge_check(
        [1280., 720., 37.4],
        0.78,
        Viewport::full([2560, 1440])
    ));
}
// A near arm or weapon may cross the lens when every one of the
// smaller body rays is off-screen. This only filters camera proposals.
// A geometry test is never permission to omit an object from a review.
fn at_lens(relative: Vec3, hero: bool, scale: f32) -> bool {
    let v = relative / M;
    // Large objectives can sweep across the side of the view with
    // the entire central ray grid behind the camera. This is a conservative
    // exclusion radius for scouting, never a projected annotation.
    let (radius, height) = if hero {
        (2.75, 3.35)
    } else {
        (1.9 * scale.clamp(1., 2.5), 2.7 * scale.max(1.))
    };
    v.truncate().length_squared() <= radius * radius && (-0.8..=height).contains(&v.z)
}
pub(crate) fn lens_risks(f: &Frame, eye: [f32; 3], subject: u32) -> Vec<u32> {
    let eye = Vec3::from(eye);
    f.actors
        .iter()
        .filter(|a| {
            let relevant = visible_actor(a)
                || a.transitioning_hero()
                || a.unit
                    .as_ref()
                    .is_some_and(|u| u.class.is_some() && u.in_stream && a.review_candidate());
            a.entity != subject
                && relevant
                && at_lens(eye - Vec3::from(a.pos), a.hero.is_some(), pivot_height(a))
        })
        .map(|a| a.entity)
        .collect()
}
#[test]
fn walker_foot_at_right_edge_even_with_center_behind_camera() {
    // Measured on the alternate angle to a turret while a Walker stood nearby.
    let (forward, right, down) = axes([26., 178.]);
    let offset = (-forward * 0.07 + right * 3.33 + down * 1.51) * M;
    assert!(forward.dot(offset) < 0.);
    assert!(!at_lens(-offset, false, 0.78));
    assert!(at_lens(-offset, false, 3.5));
    assert!(!at_lens(Vec3::new(9., 0., 1.) * M, false, 3.5));
}
#[test]
fn arm_at_edge_when_player_anchor_is_outside_the_view() {
    // Measured example in camera axes, with a pitch of -10 degrees.
    let (dir, right, down) = axes([-10., 350.]);
    let offset = (dir * 0.42 - right * 2.15 + down * 2.22) * M;
    assert!((right.dot(offset) / dir.dot(offset)).abs() > 1. / 0.75);
    assert!(at_lens(-offset, true, 1.));
    assert!(!at_lens(-offset, false, 1.));
    assert!(!at_lens(Vec3::new(0., 0., 4.) * M, true, 1.));
    assert!(!at_lens(Vec3::new(3.2, 0., 0.) * M, true, 1.));
}

/// Only a shortlist. A conservative envelope catches edge fragments even if
/// the feet or center are behind cover. No label dimensions derive from it.
pub(crate) fn inspect_view(
    map: &Map,
    frame: &Frame,
    pose: [f64; 6],
    target: u32,
    width: u32,
    height: u32,
) -> Vec<Projected> {
    inspect_candidates(
        map,
        frame,
        pose,
        target,
        Viewport::full([width, height]),
        false,
    )
}

// A second tower can be below the picture with only its crown in view.
// Sample the measured upper range separately when all 35 body probes
// miss the viewport. These probes cannot validate a positive label.
fn tip_probe(
    definition: &str,
    scale: f32,
    base: Vec3,
    right: Vec3,
    mut check: impl FnMut(Vec3) -> Option<[f32; 3]>,
) -> Option<[f32; 3]> {
    let top = framing(definition)?.top;
    let start = 2.45 * scale;
    if top <= start {
        return None;
    }
    for t in [0.25, 0.5, 0.75, 1.] {
        let z = start + t * (top - start);
        for dx in [0., -0.33, 0.33, -0.65, 0.65] {
            let at = base + (Vec3::Z * z + right * dx * scale) * M;
            if let Some(candidate) = check(at) {
                return Some(candidate);
            }
        }
    }
    None
}
#[test]
fn second_guardian_can_extend_into_the_view_without_a_body_ray() {
    let (dir, right, down) = axes([17., 352.]);
    let eye = Vec3::new(-1832.914, -4815.705, 1580.581);
    let base = Vec3::new(-1488., -5458.6875, 640.96875);
    let proj = |p: Vec3| {
        let q = p - eye;
        let z = q.dot(dir);
        let x = 1280. + 960. * q.dot(right) / z;
        let y = 720. + 960. * q.dot(down) / z;
        (z > 8. && (0.0..2560.).contains(&x) && (0.0..1440.).contains(&y)).then_some([x, y, z / M])
    };
    for dz in BODY_HEIGHTS {
        for dx in BODY_OFFSETS {
            assert!(proj(base + (Vec3::Z * dz + right * dx) * M * 3.1).is_none());
        }
    }
    let kind = "npc_barrack_boss_amber";
    let p = tip_probe(kind, 3.1, base, right, proj).unwrap();
    assert!(p[0] > 2000. && p[1] > 1120.);
    assert!(tip_probe(kind, 3.1, base, right, |_| None).is_none());
    assert!(tip_probe("unknown", 1., base, right, proj).is_none());
}

// At a side angle an Amber Base Guardian's fingers can project beyond
// its halo and beyond the column shielding its body. The replay has no
// facing angle for these actors. Sample the four lane directions, and
// treat any such ray as a reason to inspect, never a positive label.
fn hand_probe(
    definition: &str,
    base: Vec3,
    mut check: impl FnMut(Vec3) -> Option<[f32; 3]>,
) -> Option<[f32; 3]> {
    if definition != "npc_barrack_boss_amber" {
        return None;
    }
    for dir in [Vec3::X, -Vec3::X, Vec3::Y, -Vec3::Y] {
        let side = Vec3::Z.cross(dir);
        for z in [4.5, 5.4, 6.2] {
            for dx in [-1.25, 1.25] {
                let p = base + (2.5 * dir + dx * side + Vec3::Z * z) * M;
                if let Some(point) = check(p) {
                    return Some(point);
                }
            }
        }
    }
    None
}

#[test]
fn hands_can_enter_when_the_neighbouring_tower_is_offscreen() {
    let (dir, right, down) = axes([18., 200.]);
    let eye = Vec3::new(-1026.9375, -4_868.593_8, 1128.375);
    let base = Vec3::new(-1072., -5454.1875, 640.96875);
    let project = |p: Vec3| {
        let v = p - eye;
        let z = v.dot(dir);
        let x = 1280. + 960. * v.dot(right) / z;
        let y = 720. + 960. * v.dot(down) / z;
        (z > 8. && (0.0..2560.).contains(&x) && (0.0..1440.).contains(&y)).then_some([x, y, z / M])
    };
    for dz in BODY_HEIGHTS {
        for dx in BODY_OFFSETS {
            assert!(project(base + (Vec3::Z * dz + right * dx) * M * 3.1).is_none());
        }
    }
    let kind = "npc_barrack_boss_amber";
    assert!(tip_probe(kind, 3.1, base, right, project).is_none());
    let p = hand_probe(kind, base, project).unwrap();
    assert!(p[0] < 240. && p[1] > 980.);
    assert!(hand_probe(kind, base, |_| None).is_none());
    assert!(hand_probe("unknown", base, project).is_none());
}

impl View {
    const FOCAL_WIDTH_RATIO: f32 = 0.375;

    pub(crate) fn project(&self, p: Vec3, width: u32, height: u32) -> Option<[f32; 3]> {
        let q = p - self.eye;
        let z = q.dot(self.dir);
        if z < 8. {
            return None;
        }
        let lens = width as f32 * Self::FOCAL_WIDTH_RATIO;
        Some([
            width as f32 * 0.5 + lens * q.dot(self.right) / z,
            height as f32 * 0.5 + lens * q.dot(self.down) / z,
            z / M,
        ])
    }

    pub(crate) fn sightline(
        &self,
        [x, y, depth_m]: [f32; 3],
        width: u32,
        height: u32,
    ) -> (Vec3, Vec3) {
        let lens = width as f32 * Self::FOCAL_WIDTH_RATIO;
        let dx = (x - width as f32 * 0.5) / lens;
        let dy = (y - height as f32 * 0.5) / lens;
        let ray = self.dir + self.right * dx + self.down * dy;
        (self.eye, self.eye + ray * (depth_m * M))
    }
}

#[test]
fn oblique_sightline_recovers_the_projected_world_point() {
    let view = recorded_view([-103., 223.5, 121., 24., 137., 0.]);
    let point = Vec3::new(-510., 418., 30.);
    let sample = view.project(point, 2560, 1440).unwrap();
    let (eye, end) = view.sightline(sample, 2560, 1440);
    assert_eq!(eye, Vec3::new(-103., 223.5, 121.));
    assert!(end.distance(point) < 0.001);
}

pub(crate) fn recorded_view(pose: [f64; 6]) -> View {
    fly_view(
        [pose[0] as f32, pose[1] as f32, pose[2] as f32],
        [pose[3] as f32, pose[4] as f32],
    )
}

// Isolation checks may reject a view the instant a secondary ray clears.
// Keep the full set in every actual review, including edge candidates.
fn inspect_candidates(
    map: &Map,
    frame: &Frame,
    pose: [f64; 6],
    target: u32,
    area: Viewport,
    isolated: bool,
) -> Vec<Projected> {
    let view = recorded_view(pose);
    if isolated && !lens_risks(frame, view.eye.to_array(), target).is_empty() {
        return Vec::new();
    }
    inspect_actors(map, frame.actors.iter(), &view, target, area, isolated)
}

fn inspect_actors<'a>(
    map: &Map,
    actors: impl Iterator<Item = &'a Actor>,
    view: &View,
    target: u32,
    area: Viewport,
    isolated: bool,
) -> Vec<Projected> {
    let [width, height] = area.source;
    let eye = view.eye;
    let right = view.right;
    let proj = |p| view.project(p, width, height);
    let mut list = Vec::new();
    for a in actors.filter(|a| {
        visible_actor(a)
            || a.transitioning_hero()
            || a.unit
                .as_ref()
                .is_some_and(|u| u.in_stream && u.class.is_some() && a.review_candidate())
    }) {
        let scale = pivot_height(a);
        let base = Vec3::from(a.pos);
        let mut clear = 0;
        let mut n = 0;
        let mut mask = 0;
        let mut center = proj(base + Vec3::Z * M * scale);
        for z in BODY_HEIGHTS {
            for dx in BODY_OFFSETS {
                let p = base + (Vec3::Z * z + right * dx) * M * scale;
                let Some(xyz) = proj(p) else {
                    continue;
                };
                if !area.contains(xyz[0], xyz[1]) {
                    continue;
                }
                center.get_or_insert(xyz);
                n += 1;
                let hit = map.trace_to(eye, p, shrine_origin(a));
                mask |= hit.surface_mask;
                if hit.wall.is_none() {
                    if isolated && a.entity != target {
                        return Vec::new();
                    }
                    clear += 1;
                }
            }
        }
        let mut tip_only = false;
        let mut hand_only = false;
        let mut shrine_only = false;
        if clear == 0 && a.entity != target {
            let check = |p| {
                let xyz = proj(p)?;
                (area.contains(xyz[0], xyz[1])
                    && map.trace_to(eye, p, shrine_origin(a)).wall.is_none())
                .then_some(xyz)
            };
            if n == 0 {
                center = tip_probe(subject(a), scale, base, right, check);
                tip_only = center.is_some();
            }
            if !tip_only && let Some(point) = hand_probe(subject(a), base, check) {
                center = Some(point);
                hand_only = true;
            }
            if !tip_only
                && let Some(base) = shrine_origin(a)
                && let Some(point) = map.shrine_probe(base, check)
            {
                center = Some(point);
                shrine_only = true;
            }
        }
        let partial = tip_only || hand_only || shrine_only;
        if n == 0 && !partial {
            continue;
        }
        let Some([x, y, depth_m]) = center else {
            continue;
        };
        let edge_check = partial || edge_check([x, y, depth_m], scale, area);
        if isolated && edge_check && a.entity != target {
            return Vec::new();
        }
        list.push(Projected {
            hero_model: a.hero_model.clone(),
            zipline_lane: a.zipline_lane,
            id: a.entity,
            class: a
                .unit
                .as_ref()
                .and_then(|u| u.class.clone())
                .unwrap_or_else(|| format!("hero_{}", a.hero.unwrap())),
            x,
            y,
            depth_m,
            clear,
            on_screen: n,
            surface_mask: mask,
            watch: clear > 0 || edge_check,
            edge_check,
            tip_only,
            hand_only,
            shrine_only,
            primary: a.entity == target,
            transitioning: a.transitioning_hero(),
        });
    }
    list
}

/// Select distinct, isolated starting views. Nothing here confirms pixels.
pub(crate) fn isolated(
    map: &Map,
    idx: &Index,
    f: &Frame,
    hero: u32,
    views: u32,
    preference: Option<scout::Preference>,
) -> Option<serde_json::Value> {
    if f.tick < 1920 {
        return None;
    }
    let mut candidates = frame(
        map,
        idx,
        f,
        Some(hero),
        views,
        None,
        Pattern {
            varied: preference.is_some(),
            ..Default::default()
        },
    );
    candidates.retain(|c| {
        c.viewer.is_none() && c.clear == 15 && c.foreground == 0 && c.mask == 0 && c.pre_roll > 1
    });
    // Rotate the distance preference so a batch need not consist of identical scales.
    if !candidates.is_empty() {
        let n = candidates.len();
        candidates.rotate_left((idx.match_id as usize + hero as usize + f.tick as usize / 640) % n);
    }
    if let Some(p) = preference {
        candidates.sort_by_key(|r| p.rank(r.center));
    }
    for c in candidates {
        let [x, y, z] = c.position;
        let [pitch, yaw] = c.angles;
        let guard = inspect_candidates(
            map,
            f,
            [x as f64, y as f64, z as f64, pitch as f64, yaw as f64, 0.],
            c.target,
            Viewport::full([2560, 1440]),
            true,
        );
        let Some(primary) = scout::usable_primary(&guard, &c.identity) else {
            continue;
        };
        if guard.iter().any(|a| a.watch && !a.primary)
            || primary.clear < 32
            || scout::near_wall(map, &c)
        {
            continue;
        }
        let mut row = serde_json::to_value(c).ok()?;
        row["other_candidates"] = serde_json::json!(0);
        row["review_candidates"] = serde_json::json!([]);
        row["primary_samples"] = serde_json::json!(primary.on_screen);
        row["primary_clear"] = serde_json::json!(primary.clear);
        row["distance_m"] = serde_json::json!(primary.depth_m);
        row["geometry_only"] = serde_json::to_value(&guard).ok()?;
        return Some(row);
    }
    None
}
