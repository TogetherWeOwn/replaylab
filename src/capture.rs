use crate::*;
use anyhow::Context;
use install::sha;
use serde_json::{Value, json};
#[derive(Deserialize)]
struct Queue {
    source: install::Source,
    match_id: u32,
    demo: String,
    rows: Vec<Value>,
}
pub(crate) fn confirmed(row: &Value, reported: u32, engine: u32, roll: u32) -> Result<()> {
    ensure!(
        row["tick"].as_u64() == Some(reported as u64)
            && row["engine"].as_u64() == Some(engine as u64),
        "Playback differs from planned tick"
    );
    ensure!(
        roll > 0
            && u64::from(roll) <= row["pre_roll"].as_u64().context("Missing start tick")?
            && reported.saturating_sub(roll) >= 128,
        "Insufficient pre-roll"
    );
    ensure!(
        row["clear"].as_u64().unwrap_or_default() > 0,
        "No clear samples. Review separately"
    );
    Ok(())
}
#[derive(clap::Args)]
pub struct Capture {
    pub queue: PathBuf,
    pub row: usize,
    pub image: PathBuf,
    pub out: PathBuf,
    #[arg(long)]
    pub demo_tick: u32,
    #[arg(long)]
    pub engine_tick: u32,
    #[arg(long)]
    pub from: u32,
    #[arg(long)]
    pub match_id: u32,
    #[arg(long)]
    pub view: String,
    /// Exact getpos output after playback settles. Required in fly mode.
    #[arg(long)]
    pub getpos: Option<String>,
    /// Local recording used for the capture.
    #[arg(long)]
    pub replay: PathBuf,
}
pub fn capture(a: Capture) -> Result<()> {
    for_source(a, &install::identity()?.1)
}

pub(crate) fn for_source(a: Capture, source: &install::Source) -> Result<()> {
    let q: Queue = read(&a.queue)?;
    ensure!(q.match_id == a.match_id, "Wrong match");
    ensure!(&q.source == source, "Capture and game build differ");
    ensure!(
        matches!(a.view.as_str(), "hud" | "clean"),
        "Use hud or clean"
    );
    let row = q.rows.get(a.row).context("No such queue row")?;
    confirmed(row, a.demo_tick, a.engine_tick, a.from)?;
    let pose = verify_pose(row, a.getpos.as_deref())?;
    ensure!(
        sha(&a.replay)? == q.demo,
        "Replay file differs from indexed demo"
    );
    let hash = sha(&a.image)?;
    let rgb = image::open(&a.image)?.to_rgb8();
    let (w, h) = rgb.dimensions();
    ensure!(
        w >= 640 && ((w as f64 / h as f64) - 16. / 9.).abs() < 0.01,
        "Uncalibrated viewport"
    );
    ensure!(sha(&a.image)? == hash, "Screenshot changed");
    fs::create_dir_all(&a.out)?;
    let dest = a.out.join(&hash);
    ensure!(!dest.exists(), "Repeated capture");
    let tmp = tempfile::tempdir_in(&a.out)?;
    let p = tmp.path().join("frame.png");
    rgb.save(&p)?;
    write(
        &tmp.path().join("pending.json"),
        &json!({"state":"pending pixel review","match_id":a.match_id,
 "demo_sha256":q.demo,"source":q.source,"requested":row,"reported_pose":pose,"queue_row":a.row,"view":a.view,"source_hash":hash,
 "png_hash":sha(&p)?,"dimensions":[w,h],"from":a.from,"reported_demo_tick":a.demo_tick,"reported_engine_tick":a.engine_tick}),
    )?;
    fs::rename(tmp.path(), &dest)?;
    println!(
        "Pending pixel review for match {} row {}",
        a.match_id, a.row
    );
    Ok(())
}
#[test]
fn rejects_mistimed_seek() {
    let r = json!({"tick":2391,"engine":8349,"pre_roll":2263,"clear":5});
    assert!(confirmed(&r, 2391, 8349, 2200).is_ok());
    assert!(confirmed(&r, 2390, 8349, 2200).is_err());
    assert!(confirmed(&r, 2391, 8348, 2200).is_err());
    assert!(confirmed(&r, 2391, 8349, 2390).is_err());
}

pub(crate) fn verify_pose(row: &Value, line: Option<&str>) -> Result<Option<[f64; 6]>> {
    match row["mode"].as_str() {
        Some("player") => {
            ensure!(line.is_none(), "Player views need separate review");
            return Ok(None);
        }
        Some("fly") => (),
        _ => bail!("Unknown camera mode"),
    }
    let raw = line.context("Fly camera requires --getpos after playback")?;
    let (pos, ang) = raw.split_once(';').context("Expected setpos and setang")?;
    let parse = |s: &str, op: &str| -> Result<[f64; 3]> {
        let mut words = s.split_whitespace();
        ensure!(words.next() == Some(op), "Unexpected command");
        let mut out = [0.0_f64; 3];
        for v in &mut out {
            *v = words.next().context("Incomplete pose")?.parse()?;
            ensure!(v.is_finite(), "Invalid coordinate");
        }
        ensure!(words.next().is_none(), "Extra pose fields");
        Ok(out)
    };
    let p = parse(pos, "setpos")?;
    let a = parse(ang, "setang")?;
    let expected: [f64; 3] = serde_json::from_value(row["position"].clone())?;
    let angles: [f64; 2] = serde_json::from_value(row["angles"].clone())?;
    for (v, w) in p.into_iter().zip(expected) {
        ensure!(
            (v - w).abs() <= 0.032,
            "Camera position mismatch. Play forward before capturing"
        );
    }
    for (v, w) in a.into_iter().zip([angles[0], angles[1], 0.0]) {
        ensure!(
            v.abs() <= 360.0 && ((v - w + 180.).rem_euclid(360.) - 180.).abs() <= 0.01,
            "Camera angle mismatch"
        );
    }
    Ok(Some([p[0], p[1], p[2], a[0], a[1], a[2]]))
}

#[test]
fn rejects_stale_camera() {
    let row = json!({"mode":"fly","position":[7657.138,-1708.077,328.308],"angles":[8,197]});
    for bad in [
        None,
        Some("setpos 7349.218750 -2141.312500 417.093750;setang 8 197 0"),
        Some("setpos 7657.125 -1708.09375 328.3125;setang 8 196 0"),
        Some("setpos NaN -1708.09375 328.3125;setang 8 197 0"),
        Some("setpos 7657.125 -1708.09375 328.3125;setang 8 197 1"),
        Some("setpos 7657.125 -1708.09375 328.3125;setang 8 197 0;quit"),
    ] {
        assert!(verify_pose(&row, bad).is_err());
    }
    assert!(
        verify_pose(
            &row,
            Some("setpos 7657.125 -1708.09375 328.3125;setang 8 -163 0")
        )
        .is_ok()
    );
}
