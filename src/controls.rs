//! Same-camera references to test masks on offline replays.
//! Background candidates guide inspection, they are never empty-scene labels.
use super::*;
use serde_json::{Value, json};
use std::collections::BTreeSet;

#[derive(clap::Args)]
pub struct Controls {
    /// NPC-aware index with explicit stream flags and pickup observations.
    pub index: PathBuf,
    /// Queue containing the original fly shots.
    pub queue: PathBuf,
    /// New queue file, for use with sequence.
    pub out: PathBuf,
    /// Zero-based row numbers of the original subjects.
    #[arg(long, required = true, value_delimiter = ',')]
    pub rows: Vec<usize>,
    /// Maximum number of temporally distinct references per subject.
    #[arg(long, default_value_t = 1)]
    pub per_view: usize,
    /// Plan fresh empty-scene checks for a separate, explicit full-frame review.
    #[arg(long)]
    pub empty_views: bool,
}

fn pose(c: &Candidate) -> [f64; 6] {
    let [x, y, z] = c.position;
    let [p, q] = c.angles;
    [x.into(), y.into(), z.into(), p.into(), q.into(), 0.]
}
fn check_time(before: &Frame, other: &Frame) -> bool {
    let dt = before.tick.abs_diff(other.tick);
    (128..=3840).contains(&dt)
        && other.tick >= 1920
        && before.net.abs_diff(other.net) == dt
        && (other.tick > before.tick) == (other.net > before.net)
}
fn blank(map: &Map, idx: &Index, f: &Frame, subject: &Actor, shot: &Candidate) -> bool {
    let Some(now) = idx.seconds(f) else {
        return false;
    };
    if !lens_risks(f, shot.position, 0).is_empty() {
        return false;
    }
    let eye = Vec3::from(shot.position);
    let (d, right, down) = axes(shot.angles);
    for x in f.actors.iter().filter(|x| x.in_stream == Some(true)) {
        if x.entity == subject.entity
            && x.serial == subject.serial
            && Vec3::from(x.pos).distance(Vec3::from(subject.pos)) < 3. * M
        {
            return false;
        }
        if x.pickup.is_none()
            && x.orb.is_none()
            && x.skull.is_none()
            && x.hero.is_none()
            && x.unit.is_none()
        {
            continue;
        }
        if let Some((_, start, _, end, _)) = x.orb
            && (now < f64::from(start) || now > f64::from(end) + 0.4)
        {
            continue;
        }
        let q = Vec3::from(x.pos) - eye;
        // A pickup marker, trail or skull can extend well outside its origin.
        // Never treat a nearby blocked center as proof of absence.
        if (x.pickup.is_some() || x.orb.is_some() || x.skull.is_some())
            && (q.length() < M || events::nearby_effect(q, shot.angles).is_some())
        {
            return false;
        }
        let z = q.dot(d);
        if z < 8. {
            continue;
        }
        let margin = if x.hero.is_some() || x.unit.is_some() {
            2.3 * M
        } else {
            0.6 * M
        };
        if q.dot(right).abs() <= z / 0.75 + margin
            && q.dot(down).abs() <= z * 0.75 + margin
            && map.trace(eye, Vec3::from(x.pos)).wall.is_none()
        {
            return false;
        }
    }
    inspect_view(map, f, pose(shot), 0, 2560, 1440)
        .iter()
        .all(|p| !p.watch)
}

// Recheck the upstream shot and the alternate tick. A reference image
// alone is not an empty scene. Only a separate, clock-confirmed capture
// from an empty-scene queue can enter a negative review.
pub(crate) fn check_empty(
    map: &Map,
    idx: &Index,
    frame: &Frame,
    row: &Value,
    original: &Path,
) -> Result<()> {
    let source = install::sha(original)?;
    let q: Value = read(original)?;
    let a = &row["control_for"];
    let n: usize = serde_json::from_value(a["row"].clone())?;
    let pose_row = q["rows"].get(n).context("No original viewpoint")?;
    let s: Candidate = serde_json::from_value(pose_row.clone())?;
    ensure!(
        source == install::sha(original)?
            && a["queue_sha256"] == source
            && q["match_id"] == idx.match_id
            && q["demo"] == idx.demo
            && idx.pickup_scan
            && row["identity"] == "empty_scene"
            && row["research_only"] == false
            && row["mode"] == "fly"
            && s.mode == "fly"
            && row["target"] == 0
            && row["serial"] == 0
            && row["position"] == pose_row["position"]
            && row["angles"] == pose_row["angles"]
            && row["tick"] == frame.tick
            && row["engine"] == frame.net
            && a["identity"] == s.identity
            && a["tick"] == s.tick
            && a["target"] == s.target
            && a["serial"] == s.serial
            && frame.actors.iter().all(|x| x.in_stream.is_some()),
        "The empty-scene view does not match the original queue"
    );
    let primary = idx
        .frames
        .iter()
        .find(|f| f.tick == s.tick && f.net == s.engine)
        .context("Missing original frame")?;
    let actor = primary
        .actors
        .iter()
        .find(|x| {
            x.entity == s.target
                && x.serial == s.serial
                && x.in_stream == Some(true)
                && visible_actor(x)
                && matches!(x.hero, Some(id) if format!("hero_{id}") == s.identity)
        })
        .context("Missing original hero")?;
    ensure!(
        check_time(primary, frame)
            && !map.enclosure(s.position).suspect
            && blank(map, idx, frame, actor, &s),
        "The replay has a possible foreground actor. Hold this frame"
    );
    Ok(())
}

pub fn run(home: &Path, a: Controls) -> Result<()> {
    ensure!(
        !a.out.exists() && (1..=64).contains(&a.rows.len()) && (1..=3).contains(&a.per_view),
        "Use a fresh queue, 1..64 views and 1..3 references"
    );
    let file = a.index.join("index.json");
    let ix_digest = install::sha(&file)?;
    let digest = install::sha(&a.queue)?;
    let idx: Index = read(&file)?;
    idx.active()?;
    let q: Value = read(&a.queue)?;
    let reg = npc::Catalog::current(home)?;
    reg.verify(&idx, &a.index.join("npcs.json"))?;
    ensure!(
        q["demo"] == idx.demo
            && q["source"] == serde_json::to_value(&reg.source)?
            && q["match_id"] == idx.match_id,
        "Wrong recording or source"
    );
    ensure!(
        idx.pickup_scan
            && idx
                .frames
                .iter()
                .flat_map(|f| &f.actors)
                .all(|x| x.in_stream.is_some()),
        "Re-index with unit and pickup support"
    );
    let map = Map::open(&install::active(home, &reg.source)?)?;
    let mut used = BTreeSet::new();
    let mut rows = Vec::new();
    let mut missing = Vec::new();
    let (purpose, category) = if a.empty_views {
        ("empty_review_required", "empty_scene")
    } else {
        ("reference_only", "background_reference")
    };
    for row in a.rows {
        ensure!(used.insert(row), "Repeated source row");
        let s: Candidate =
            serde_json::from_value(q["rows"].get(row).context("No such row")?.clone())?;
        ensure!(
            s.mode == "fly" && s.angles.iter().chain(&s.position).all(|x| x.is_finite()),
            "Invalid fly pose"
        );
        let f = idx
            .frames
            .iter()
            .find(|f| f.tick == s.tick && f.net == s.engine)
            .context("Missing source tick")?;
        let subject = f
            .actors
            .iter()
            .find(|x| {
                x.entity == s.target
                    && x.serial == s.serial
                    && visible_actor(x)
                    && x.in_stream == Some(true)
            })
            .context("Choose a visible hero")?;
        ensure!(
            matches!(subject.hero,Some(n) if format!("hero_{n}")==s.identity)
                && idx.seconds(f).is_some(),
            "Wrong subject"
        );
        if map.enclosure(s.position).suspect {
            missing.push(json!({"row":row,"found":0,"reason":"camera_inside_solid"}));
            continue;
        }
        let ray = inspect_view(&map, f, pose(&s), s.target, 2560, 1440)
            .into_iter()
            .find(|p| p.primary)
            .context("Missing primary")?;
        ensure!(ray.clear > 0 && ray.surface_mask == 0, "No clear subject");
        let mut frames = idx
            .frames
            .iter()
            .filter(|o| check_time(f, o))
            .collect::<Vec<_>>();
        frames.sort_by_key(|o| (o.tick.abs_diff(f.tick), o.tick < f.tick));
        let mut selected = Vec::<u32>::new();
        for other in frames {
            if selected.iter().any(|t| t.abs_diff(other.tick) < 128)
                || !blank(&map, &idx, other, subject, &s)
            {
                continue;
            }
            // Keep the receipt tied to its source. Do not copy queue.command or
            // claim an actor exists in this control image.
            let [x, y, z] = s.position;
            let [p, yaw] = s.angles;
            rows.push(json!({"mode":"fly","position":s.position,"angles":s.angles,
              "pre_roll":other.tick-128,"tick":other.tick,"engine":other.net,"clear":ray.clear,
              "identity":category,"target":0,"serial":0,"research_only":!a.empty_views,
              "command":format!("spec_goto {x:.3} {y:.3} {z:.3} {p:.3} {yaw:.3}"),
              "control_for":{"queue_sha256":digest,"row":row,"tick":s.tick,"target":s.target,"serial":s.serial,"identity":s.identity}}));
            selected.push(other.tick);
            if selected.len() == a.per_view {
                break;
            }
        }
        if selected.len() != a.per_view {
            missing.push(json!({"row":row,"found":selected.len()}));
        }
    }
    ensure!(
        install::sha(&a.queue)? == digest && install::sha(&file)? == ix_digest,
        "Inputs changed while sampling"
    );
    println!(
        "{} background candidates, {} incomplete groups. No negative labels.",
        rows.len(),
        missing.len()
    );
    write(
        &a.out,
        &json!({"status":purpose,"rows":rows,"incomplete":missing,"source":reg.source,
            "demo":idx.demo,"match_id":idx.match_id,"source_queue":digest,"index_sha256":ix_digest}),
    )
}
#[test]
fn keep_reference_clocks_on_same_timeline() {
    let f = |tick, net| Frame {
        tick,
        net,
        actors: vec![],
    };
    let a = f(3200, 8200);
    assert!(check_time(&a, &f(3840, 8840)));
    assert!(check_time(&a, &f(2560, 7560)));
    for other in [
        f(3200, 8200),
        f(3250, 8250),
        f(3840, 8839),
        f(3840, 7560),
        f(1280, 6280),
        f(7680, 12680),
    ] {
        assert!(!check_time(&a, &other));
    }
}
