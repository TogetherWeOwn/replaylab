//! Offline replay captures backed by the two actual console images. Never
//! treat a target tick, a planned pose or a geometry hit as a label.
use crate::*;
use anyhow::Context;
use image::RgbImage;
use serde_json::{Value, json};
use std::collections::BTreeSet;

#[derive(clap::Args)]
pub struct VerifyFrames {
    /// JSON list of the source recording, calibrated console and captures.
    pub sheet: PathBuf,
    /// New pending-review directory. One match per sheet.
    pub out: PathBuf,
    /// Also measure the recorded free cameras against the study that generated the queue.
    #[arg(long)]
    pub fight_study: Option<PathBuf>,
    /// Also compare the main pair with an earlier neutral animation, retaining the study positions.
    #[arg(long, requires = "fight_study", value_name = "TICKS")]
    pub compare_neutral_lag: Option<std::num::NonZeroU32>,
    /// Trace standard replay breakables against map-clear samples before resolving other actors.
    #[arg(long, requires = "fight_study")]
    pub check_breakables: bool,
    /// Verify against a saved generation of the matching client without querying Steam.
    #[arg(long, value_name = "GENERATION")]
    pub prepared: Option<install::Generation>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Sheet {
    reference: PathBuf,
    replay: PathBuf,
    match_id: u32,
    shots: Vec<Shot>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Shot {
    queue: PathBuf,
    row: usize,
    before: PathBuf,
    arrived: PathBuf,
    image: PathBuf,
}

// The verified game window must be paused. With Zephyr's calibrated console
// open, its right and bottom margins show the scene. Require those pixels to
// survive closing the console, including both bright and dark scenes.
#[derive(Serialize, Debug)]
pub(super) struct Change {
    mean: f64,
    changed_fraction: f64,
    pixels: u64,
}
fn change(a: &RgbImage, b: &RgbImage, rect: [u32; 4]) -> Change {
    let [l, t, r, d] = rect;
    let (mut sum, mut major, mut count) = (0u64, 0u64, 0u64);
    for y in t..d {
        for x in l..r {
            let px = a.get_pixel(x, y).0;
            let py = b.get_pixel(x, y).0;
            let c = px
                .into_iter()
                .zip(py)
                .map(|(i, j)| u64::from(i.abs_diff(j)))
                .sum::<u64>();
            sum += c;
            major += u64::from(c > 48);
            count += 1;
        }
    }
    Change {
        mean: sum as f64 / (count * 3) as f64,
        changed_fraction: major as f64 / count as f64,
        pixels: count,
    }
}
pub(super) fn continuity(console: &RgbImage, frame: &RgbImage) -> Result<[Change; 2]> {
    ensure!(
        console.dimensions() == (2560, 1440) && frame.dimensions() == console.dimensions(),
        "Uncalibrated window or changed dimensions"
    );
    let right = change(console, frame, [1390, 64, 2540, 1090]);
    let bottom = change(console, frame, [20, 1120, 2540, 1360]);
    for patch in [&right, &bottom] {
        ensure!(
            patch.mean < 2.5 && patch.changed_fraction < 0.035,
            "Screen changed after pause ({patch:?})"
        );
    }
    let title = change(console, frame, [33, 31, 123, 53]);
    let inside = change(console, frame, [48, 75, 1290, 950]);
    ensure!(
        title.mean > 5.0 && inside.mean > 4.0,
        "Console still present or scene not distinguishable"
    );
    Ok([right, bottom])
}
pub(super) fn picture(path: &Path) -> Result<(RgbImage, String)> {
    ensure!(
        image::image_dimensions(path)? == (2560, 1440),
        "Expected original 2560x1440 capture"
    );
    let sha = install::sha(path)?;
    let pixels = image::open(path)?.into_rgb8();
    ensure!(install::sha(path)? == sha, "Capture changed while reading");
    Ok((pixels, sha))
}
pub fn run(home: &Path, args: VerifyFrames) -> Result<()> {
    ensure!(!args.out.exists(), "Use a fresh destination");
    let input = install::sha(&args.sheet)?;
    let sheet: Sheet = read(&args.sheet)?;
    ensure!(
        sheet.match_id > 0 && (1..=512).contains(&sheet.shots.len()),
        "Expected 1..512 captures from one match"
    );
    let root = args.sheet.parent().unwrap_or(Path::new("."));
    let parent = args
        .out
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    fs::create_dir_all(parent)?;
    let stage = tempfile::tempdir_in(parent)?;
    let (calibration, ref_sha) = picture(&root.join(sheet.reference))?;
    let digits = readout::Digits::from_image(&calibration)?;
    let replay = root.join(sheet.replay);
    let demo_hash = install::sha(&replay)?;
    let mut photos = BTreeSet::new();
    let mut rows = BTreeSet::new();
    let mut receipts = vec![];
    let inputs = install::Study::open(home, args.prepared)?;
    let first_queue = root.join(&sheet.shots[0].queue);
    for (i, s) in sheet.shots.into_iter().enumerate() {
        let queue = root.join(s.queue);
        let qhash = install::sha(&queue)?;
        let q: Value = read(&queue)?;
        ensure!(
            q["demo"] == demo_hash && q["match_id"] == sheet.match_id,
            "Wrong replay or match for shot {i}"
        );
        ensure!(
            rows.insert((qhash.clone(), s.row)),
            "Repeated queue entry {i}"
        );
        let row = q["rows"].get(s.row).context("Unknown queue row")?;
        let (before, bh) = picture(&root.join(s.before))?;
        let (arrived, ah) = picture(&root.join(s.arrived))?;
        let image = root.join(s.image);
        let (clean, ch) = picture(&image)?;
        ensure!(
            bh != ah && ah != ch && bh != ch && photos.insert(ch.clone()),
            "Repeated image at shot {i}"
        );
        let start = digits
            .observe(&before)
            .with_context(|| format!("Shot {i} start"))?;
        let command = start.step(row)?;
        let end = digits
            .observe(&arrived)
            .with_context(|| format!("Shot {i} arrival"))?;
        end.verify(row, start.tick)?;
        let patches =
            continuity(&arrived, &clean).with_context(|| format!("Shot {i} continuity"))?;
        capture::for_source(
            capture::Capture {
                queue: queue.clone(),
                row: s.row,
                image: image.clone(),
                out: stage.path().to_path_buf(),
                demo_tick: end.tick,
                engine_tick: end.engine,
                from: start.tick,
                match_id: sheet.match_id,
                view: "clean".into(),
                getpos: end.pose.clone(),
                replay: replay.clone(),
            },
            &inputs.source,
        )?;
        ensure!(
            install::sha(&queue)? == qhash && install::sha(&image)? == ch,
            "Shot inputs changed"
        );
        let p = stage.path().join(&ch).join("pending.json");
        let mut pending: Value = read(&p)?;
        ensure!(pending["requested"] == *row, "Changed queue entry");
        let proof = json!({"requested":row,"source_hash":ch,"queue_sha256":qhash,"row":s.row,"before_sha256":bh,
          "arrived_sha256":ah,"calibration_sha256":ref_sha,"before":start,"arrived":end,
          "numeric_step":command,"margin_change":patches});
        viewport::previews(&stage.path().join(&ch), clean)?;
        pending["clock_proof"] = proof.clone();
        write(&p, &pending)?;
        receipts.push(proof);
    }
    let mut receipt = json!({"state":"pending_pixel_review","match_id":sheet.match_id,
         "demo_sha256":demo_hash,"sheet_sha256":input,"shots":receipts});
    if let Some(dir) = args.fight_study {
        receipt["measurements"] = plan::fights::review::capture::measure(
            &inputs,
            &dir,
            &first_queue,
            &receipts,
            stage.path(),
            args.compare_neutral_lag,
            args.check_breakables,
        )?;
    }
    ensure!(
        install::sha(&args.sheet)? == input && install::sha(&replay)? == demo_hash,
        "Sheet or replay changed"
    );
    inputs.check()?;
    write(&stage.path().join("receipt.json"), &receipt)?;
    fs::rename(stage.path(), args.out)?;
    println!(
        "Verified clocks, poses and scene continuity on {} captures. All require visual review.",
        receipts.len()
    );
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn continuity_rejects_console_wrong_viewport_and_changed_background() -> Result<()> {
        use image::Rgb;
        let plain = RgbImage::from_pixel(2560, 1440, Rgb([100, 50, 45]));
        let mut shown = plain.clone();
        for y in 27..1090 {
            for x in 27..1357 {
                shown.put_pixel(x, y, Rgb([30, 31, 32]));
            }
        }
        let patches = continuity(&shown, &plain)?;
        assert_eq!(patches[0].mean, 0.);
        assert!(continuity(&shown, &shown).is_err());
        assert!(continuity(&shown, &RgbImage::new(1, 1)).is_err());
        let mut wrong = plain.clone();
        for y in 1100..1440 {
            for x in 0..200 {
                wrong.put_pixel(x, y, Rgb([160, 255, 255]));
            }
        }
        assert!(continuity(&shown, &wrong).is_err());
        Ok(())
    }
}
