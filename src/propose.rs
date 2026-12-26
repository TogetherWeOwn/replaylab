//! Difference-based review candidates. The output is deliberately not a YOLO
//! manifest. Static geometry cannot account for particles or animated actors.
use crate::{preview::Label, *};
use image::RgbImage;
use serde_json::json;
use std::collections::VecDeque;

#[derive(clap::Args)]
pub struct Propose {
    /// Directory holding the matching index.json.
    pub index: PathBuf,
    /// Directory from capture, containing pending.json and frame.png.
    pub capture: PathBuf,
    /// Earlier or later background image at the same camera pose.
    pub background: PathBuf,
    /// Fresh directory for a diagnostic overlay and proposed.json.
    pub out: PathBuf,
    /// Two further same-pose backgrounds, used for a pixelwise median of absolute differences.
    #[arg(long, num_args = 2)]
    pub compare: Vec<PathBuf>,
    /// Require verified captures from a matched controls queue.
    #[arg(long)]
    pub require_clock_proof: bool,
}
#[derive(Deserialize)]
struct Pending {
    match_id: u32,
    demo_sha256: String,
    source: install::Source,
    png_hash: String,
    reported_demo_tick: u32,
    reported_engine_tick: u32,
    reported_pose: [f64; 6],
    requested: serde_json::Value,
    view: String,
    from: u32,
}
type Rect = [u32; 4];
pub(crate) fn overlap(a: Rect, b: Rect) -> f64 {
    let area =
        |r: Rect| f64::from(r[2].saturating_sub(r[0])) * f64::from(r[3].saturating_sub(r[1]));
    let i = area([
        a[0].max(b[0]),
        a[1].max(b[1]),
        a[2].min(b[2]),
        a[3].min(b[3]),
    ]);
    i / (area(a) + area(b) - i).max(1.)
}
#[derive(Serialize, Clone, Copy)]
struct Component {
    bbox: Rect,
    pixels: usize,
}
fn component(
    diff: &[u8],
    w: usize,
    h: usize,
    gate: u8,
    cx: f32,
    cy: f32,
    scale: f32,
) -> Option<Component> {
    let mut mask = vec![false; w * h];
    for y in 1..h - 1 {
        for x in 1..w - 1 {
            let i = y * w + x;
            if diff[i] < gate {
                continue;
            }
            let mut support = 0;
            for off in [i - w, i, i + w] {
                for v in &diff[off - 1..=off + 1] {
                    support += usize::from(*v >= gate)
                }
            }
            mask[i] = support >= 4;
        }
    }
    let mut q = VecDeque::new();
    let mut best = None;
    let mut best_score = 0.;
    let reach = (scale * 0.52).max(6.);
    for i in 0..mask.len() {
        if !mask[i] {
            continue;
        }
        mask[i] = false;
        q.push_back(i);
        let mut region = [w as u32, h as u32, 0, 0];
        let mut pixels = 0;
        let mut score = 0.;
        let mut dist = f32::MAX;
        while let Some(k) = q.pop_front() {
            let (x, y) = ((k % w) as u32, (k / w) as u32);
            region[0] = region[0].min(x);
            region[1] = region[1].min(y);
            region[2] = region[2].max(x + 1);
            region[3] = region[3].max(y + 1);
            pixels += 1;
            let d = (x as f32 - cx).powi(2) + (y as f32 - cy).powi(2);
            dist = dist.min(d);
            if d <= reach * reach {
                score += 1. - 0.5 * d / (reach * reach)
            }
            // The one pixel border stays clear during thresholding.
            for j in [k - w, k, k + w] {
                for n in [j - 1, j, j + 1] {
                    if mask[n] {
                        mask[n] = false;
                        q.push_back(n)
                    }
                }
            }
        }
        if score > best_score && pixels >= 24 && dist <= (scale * 0.30).powi(2) {
            best_score = score;
            best = Some(Component {
                bbox: region,
                pixels,
            });
        }
    }
    best
}
fn difference(a: &RgbImage, b: &RgbImage) -> Vec<u8> {
    a.pixels()
        .zip(b.pixels())
        .map(|(x, y)| {
            x.0.iter()
                .zip(y.0)
                .map(|(p, q)| p.abs_diff(q))
                .max()
                .unwrap()
        })
        .collect()
}
// Reduce false extensions into soft cast shadows. A change that darkens
// every channel almost equally carries little shape information unless
// there is also a local edge. Keep high contrast and colored changes.
// This is only a way to rank proposals for a human review.
fn trim_shading(im: &RgbImage, base: &RgbImage, delta: &[u8]) -> Vec<u8> {
    let (w, h) = (im.width() as usize, im.height() as usize);
    let mut out = delta.to_vec();
    let a = im.as_raw();
    let b = base.as_raw();
    for y in 1..h - 1 {
        for x in 1..w - 1 {
            let i = y * w + x;
            if !(14..90).contains(&delta[i]) {
                continue;
            }
            let d = std::array::from_fn::<_, 3, _>(|j| {
                i16::from(a[3 * i + j]) - i16::from(b[3 * i + j])
            });
            if d.iter().max().unwrap() - d.iter().min().unwrap() >= 16 {
                continue;
            }
            let mut hi = [0u8; 3];
            let mut lo = [255u8; 3];
            for v in [i - w, i, i + w] {
                for j in v - 1..=v + 1 {
                    for k in 0..3 {
                        hi[k] = hi[k].max(a[j * 3 + k]);
                        lo[k] = lo[k].min(a[j * 3 + k]);
                    }
                }
            }
            if (0..3).all(|k| hi[k] - lo[k] < 24) {
                out[i] = 0;
            }
        }
    }
    out
}
#[test]
fn remove_soft_neutral_shadows_without_erasing_edges_or_color() {
    use image::Rgb;
    let bg = RgbImage::from_pixel(15, 9, Rgb([161, 161, 161]));
    let mut a = RgbImage::from_pixel(15, 9, Rgb([124, 124, 124]));
    a.put_pixel(5, 5, Rgb([123, 110, 141]));
    a.put_pixel(11, 5, Rgb([15, 15, 15]));
    let v = trim_shading(&a, &bg, &difference(&a, &bg));
    assert_eq!(v[46], 0);
    assert_eq!(v[80], 51);
    assert_eq!(v[86], 146);
    assert_eq!(v[85], 37);
}

fn median_difference(a: &mut [u8], b: &[u8], c: &[u8]) {
    for ((x, y), z) in a.iter_mut().zip(b).zip(c) {
        *x = (*x).clamp((*y).min(*z), (*y).max(*z));
    }
}
#[test]
fn remove_transient_changes_but_keep_majority() {
    let mut a = [30, 165, 25, 200, 12, 100];
    median_difference(
        &mut a,
        &[22, 6, 24, 201, 110, 1],
        &[215, 2, 23, 16, 131, 100],
    );
    assert_eq!(a, [30, 6, 24, 200, 110, 100]);
}
// A connected component can describe an entire lit street, a projectile trail
// or a small part of a moving actor. Keep the numbers for diagnostics but
// withhold the visual hint if multiple warning signs agree or a hard check fails.
fn show_hint(flags: &[&str]) -> bool {
    matches!(flags, [] | ["check_extent"] | ["lighting_sensitive"])
}
#[test]
fn suppress_unreliable_visual_hints() {
    assert!(show_hint(&[]));
    assert!(show_hint(&["check_extent"]));
    assert!(show_hint(&["lighting_sensitive"]));
    for f in [
        "scene_changed",
        "unstable_edges",
        "thin_component",
        "at_boundary",
        "target_behind_cover",
        "possible_other_hero",
        "camera_inside_solid",
        "check_close_actors",
        "check_respawn",
        "no_stable_target",
        "impossible_extent",
    ] {
        assert!(!show_hint(&[f]));
    }
    assert!(!show_hint(&["lighting_sensitive", "check_extent"]));
}
fn match_reference(primary: &serde_json::Value, reference: &serde_json::Value) -> Result<()> {
    let a = &primary["requested"];
    let b = &reference["requested"];
    let owner = &b["control_for"];
    let t: u32 = serde_json::from_value(a["tick"].clone())?;
    let u: u32 = serde_json::from_value(b["tick"].clone())?;
    let an: u32 = serde_json::from_value(a["engine"].clone())?;
    let bn: u32 = serde_json::from_value(b["engine"].clone())?;
    ensure!(
        primary["match_id"] == reference["match_id"]
            && primary["demo_sha256"] == reference["demo_sha256"]
            && primary["source"] == reference["source"]
            && primary["reported_pose"] == reference["reported_pose"]
            && primary["source_hash"] != reference["source_hash"]
            && b["research_only"] == true
            && b["identity"] == "background_reference"
            && b["target"] == 0
            && owner["queue_sha256"] == primary["clock_proof"]["queue_sha256"]
            && owner["row"] == primary["queue_row"]
            && owner["tick"] == t
            && owner["identity"] == a["identity"]
            && owner["serial"] == a["serial"]
            && owner["target"] == a["target"]
            && a["position"] == b["position"]
            && a["angles"] == b["angles"]
            && (128..=3840).contains(&t.abs_diff(u))
            && i64::from(an) - i64::from(bn) == i64::from(t) - i64::from(u),
        "The two images must show the same camera at different verified ticks of this shot"
    );
    Ok(())
}
#[test]
fn matching_controls_are_bound_to_clock_camera_and_actor() -> Result<()> {
    let a = json!({"match_id":10,"demo_sha256":"a","source":"x","source_hash":"aa","reported_pose":[1,2],"queue_row":3,
        "clock_proof":{"queue_sha256":"hash"},"requested":{"tick":4000,"engine":6000,"identity":"hero_1","serial":5,"target":12,"angles":[1,2],"position":[1,2,3]}});
    let b = json!({"match_id":10,"demo_sha256":"a","source":"x","source_hash":"bb","reported_pose":[1,2],
        "requested":{"tick":4640,"engine":6640,"research_only":true,"identity":"background_reference","target":0,"angles":[1,2],"position":[1,2,3],
        "control_for":{"queue_sha256":"hash","row":3,"tick":4000,"identity":"hero_1","serial":5,"target":12}}});
    match_reference(&a, &b)?;
    for path in [
        "/demo_sha256",
        "/match_id",
        "/reported_pose/0",
        "/requested/target",
        "/requested/tick",
        "/requested/engine",
        "/requested/control_for/row",
        "/requested/control_for/serial",
        "/requested/control_for/queue_sha256",
    ] {
        let mut bad = b.clone();
        *bad.pointer_mut(path).unwrap() = json!(99);
        assert!(match_reference(&a, &bad).is_err());
    }
    Ok(())
}

pub fn run(home: &Path, a: Propose) -> Result<()> {
    ensure!(!a.out.exists(), "Use a fresh review directory");
    let pending: Pending = read(&a.capture.join("pending.json"))?;
    let index: replay::Index = read(&a.index.join("index.json"))?;
    let row = &pending.requested;
    let src = install::identity()?.1;
    ensure!(
        src == pending.source
            && src.client == index.client
            && pending.demo_sha256 == index.demo
            && pending.match_id == index.match_id,
        "Capture and replay disagree"
    );
    let pose = pending.reported_pose;
    let line = format!(
        "setpos {} {} {};setang {} {} {}",
        pose[0], pose[1], pose[2], pose[3], pose[4], pose[5]
    );
    capture::confirmed(
        row,
        pending.reported_demo_tick,
        pending.reported_engine_tick,
        pending.from,
    )?;
    capture::verify_pose(row, Some(&line))?.context("Use a verified free camera")?;
    ensure!(pending.view == "clean", "Use a clean capture");
    let key = row["identity"].as_str().context("Missing class")?;
    let target = u32::try_from(row["target"].as_u64().context("No target")?)?;
    let serial = u32::try_from(row["serial"].as_u64().context("No serial")?)?;
    let frame = index
        .frames
        .iter()
        .find(|f| f.net == pending.reported_engine_tick && f.tick == pending.reported_demo_tick)
        .context("Tick missing")?;
    let actor = frame
        .actors
        .iter()
        .find(|t| t.entity == target && t.serial == serial)
        .context("Wrong entity")?;
    ensure!(
        actor.known_form()
            && actor.in_stream != Some(false)
            && actor.hp.is_some_and(|v| v > 0)
            && Some(key) == actor.hero.map(|n| format!("hero_{n}")).as_deref(),
        "Choose a living hero with an unchanged recorded model. Re-index older recordings"
    );
    let path = a.capture.join("frame.png");
    ensure!(install::sha(&path)? == pending.png_hash, "Frame changed");
    let im = image::open(&path)?.into_rgb8();
    let w = im.width();
    let h = im.height();
    ensure!(
        image::image_dimensions(&a.background)? == (w, h)
            && (640..=7680).contains(&w)
            && (360..=4320).contains(&h),
        "Background or viewport mismatch"
    );
    ensure!(
        a.compare.is_empty() || a.compare.len() == 2,
        "Use one reference or three different references"
    );
    let original = a
        .require_clock_proof
        .then(|| chain::pending(&a.capture))
        .transpose()?;
    let mut hashes = Vec::new();
    let mut control_ticks = std::collections::BTreeSet::new();
    let mut deltas = Vec::new();
    let mut robust = Vec::new();
    for bg in std::iter::once(&a.background).chain(&a.compare) {
        let sha = install::sha(bg)?;
        ensure!(
            sha != pending.png_hash
                && !hashes.contains(&sha)
                && image::image_dimensions(bg)? == (w, h),
            "Repeated or mismatched comparison"
        );
        if let Some(first) = &original {
            ensure!(
                bg.file_name().and_then(|s| s.to_str()) == Some("frame.png")
                    && first["png_hash"] == pending.png_hash
                    && first["requested"] == *row,
                "Use original clock-verified captures"
            );
            let second = chain::pending(bg.parent().context("Missing reference folder")?)?;
            let tick: u32 = serde_json::from_value(second["reported_demo_tick"].clone())?;
            let engine: u32 = serde_json::from_value(second["reported_engine_tick"].clone())?;
            ensure!(
                second["png_hash"] == sha
                    && control_ticks.insert(tick)
                    && index
                        .frames
                        .iter()
                        .any(|f| f.tick == tick && f.net == engine),
                "Unknown or repeated reference"
            );
            match_reference(first, &second)?;
        }
        let later = image::open(bg)?.into_rgb8();
        let delta = difference(&im, &later);
        ensure!(
            delta.iter().any(|x| *x != 0) && !deltas.contains(&delta),
            "Repeated comparison pixels"
        );
        hashes.push(sha);
        robust.push(trim_shading(&im, &later, &delta));
        deltas.push(delta);
    }
    let mut diff = deltas.remove(0);
    if let [b, c] = deltas.as_slice() {
        median_difference(&mut diff, b, c);
    }
    let mut change = robust.remove(0);
    if let [b, c] = robust.as_slice() {
        median_difference(&mut change, b, c);
    }
    let fraction = diff.iter().filter(|v| **v >= 26).count() as f64 / diff.len() as f64;
    let map = geo::Map::open(&install::active(home, &src)?)?;
    let all = plan::inspect_view(&map, frame, pose, target, w, h);
    let primary = all
        .iter()
        .find(|r| r.primary)
        .context("Target off screen")?;
    let mut flags = Vec::new();
    if map
        .enclosure([pose[0] as f32, pose[1] as f32, pose[2] as f32])
        .suspect
    {
        flags.push("camera_inside_solid");
    }
    if !plan::lens_risks(
        frame,
        [pose[0] as f32, pose[1] as f32, pose[2] as f32],
        target,
    )
    .is_empty()
    {
        flags.push("check_close_actors");
    }
    if all.iter().any(|r| r.transitioning && r.watch) {
        flags.push("check_respawn")
    }
    if !primary.watch {
        flags.push("target_behind_cover")
    }
    if all.iter().any(|r| r.watch && !r.primary) {
        flags.push("possible_other_hero")
    }
    if fraction > 0.15 {
        flags.push("scene_changed")
    }
    let scale = w as f32 * 0.375 / primary.depth_m;
    let old = component(
        &diff, w as usize, h as usize, 26, primary.x, primary.y, scale,
    );
    let thresholds = [14, 18, 26];
    let clusters = thresholds.map(|gate| {
        component(
            &change, w as usize, h as usize, gate, primary.x, primary.y, scale,
        )
    });
    let mut labels = Vec::new();
    let mut consistency = 0.0;
    if let Some(pixel) = clusters[1] {
        if old.is_none_or(|a| overlap(a.bbox, pixel.bbox) < 0.90) {
            flags.push("lighting_sensitive");
        }
        consistency = clusters
            .iter()
            .map(|r| r.map_or(0., |p| overlap(p.bbox, pixel.bbox)))
            .fold(1., f64::min);
        if consistency < 0.85 {
            flags.push("unstable_edges");
        }
        let [l, t, r, b] = pixel.bbox;
        let width = (r - l) as f32 / scale;
        let height = (b - t) as f32 / scale;
        if !(0.35..=2.9).contains(&width) || !(0.9..=3.0).contains(&height) {
            flags.push("check_extent")
        }
        if !(0.25..=4.0).contains(&width) || !(0.7..=4.).contains(&height) {
            flags.push("impossible_extent")
        }
        if pixel.pixels as f64 / f64::from((r - l) * (b - t)) < 0.15 {
            flags.push("thin_component")
        }
        if t <= 1 || l <= 1 || r >= w - 1 || b >= h - 1 {
            flags.push("at_boundary")
        }
        labels.push(Label {
            cls: 0,
            box_yolo: [
                f64::from(l + r) / (2. * f64::from(w)),
                f64::from(t + b) / (2. * f64::from(h)),
                f64::from(r - l) / f64::from(w),
                f64::from(b - t) / f64::from(h),
            ],
        });
    } else {
        flags.push("no_stable_target");
    }
    let proposal = clusters[1].filter(|_| show_hint(&flags));
    if proposal.is_none() {
        labels.clear();
    }
    let parent = a
        .out
        .parent()
        .filter(|x| !x.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    fs::create_dir_all(parent)?;
    let tmp = tempfile::tempdir_in(parent)?;
    let names = roster::Roster::current(home)?.names;
    let title = names.get(key).context("Missing roster entry")?;
    preview::draw(im, &labels, &[key.to_owned()], &[format!("? {title}")])
        .save(tmp.path().join("review.png"))?;
    write(
        &tmp.path().join("proposed.json"),
        &json!({"state":"review_required","match_id":index.match_id,"tick":frame.tick,"hero":key,"target":target,
       "input_sha256":pending.png_hash,"background_sha256":hashes[0],"comparison_hashes":hashes,"flags":flags,
       "matched_clocks":a.require_clock_proof,"comparison_ticks":control_ticks,"geometry_candidates":all,"changed_fraction":fraction,"thresholds":thresholds,"raw_comparison":old,"components":clusters,"proposal":proposal,"hint_withheld":proposal.is_none(),
       "threshold_min_iou":consistency,"warning":"Review the whole frame. Stationary objects and dynamic background changes may be missed or merged."}),
    )?;
    fs::rename(tmp.path(), &a.out)?;
    println!(
        "{title} {:?} consistency {consistency:.3} changed {fraction:.3} flags {flags:?}. Review required.",
        proposal.map(|v| v.bbox)
    );
    Ok(())
}
