//! Offline replay shot planning and evidence collection. No UI, Steam or network calls.
//! The operator confirms the recording, transmits the requested commands and takes
//! window captures. Clocks and poses are read again from the original screenshots.
use crate::*;
use anyhow::Context;
use serde_json::{Value, json};
use std::collections::BTreeSet;

#[derive(clap::Args)]
pub struct Sequence {
    /// Fresh folder for resumable shot collection.
    pub out: PathBuf,
    /// Scout or plan output for this replay.
    pub queue: PathBuf,
    pub replay: PathBuf,
    pub reference: PathBuf,
    /// Match number independently confirmed in the replay overlay.
    #[arg(long)]
    pub match_id: u32,
    /// Explicit queue offsets, in the order to visit.
    #[arg(long, value_delimiter = ',', required = true)]
    pub rows: Vec<usize>,
    /// Check scout or joint collection views, or reproduce an events queue, using its index and the current map.
    #[arg(long, value_name = "DIR")]
    pub check_index: Option<PathBuf>,
}
#[derive(clap::Args)]
pub struct Next {
    pub dir: PathBuf,
    /// Add this exact local window capture. Omit for read-only status.
    #[arg(long, requires = "step")]
    pub image: Option<PathBuf>,
    /// Expected step from the last status. Reject stale or repeated submissions.
    #[arg(long, requires = "image")]
    pub step: Option<usize>,
    /// Copy the completed steps to a fresh folder and retry a partial shot.
    #[arg(long,conflicts_with_all=["image","step"])]
    pub retry_in: Option<PathBuf>,
    /// Leave the current row out and continue in a new folder. Original evidence stays intact.
    #[arg(long,conflicts_with_all=["retry_in","image","step"],requires_all=["held_row","reason"])]
    pub hold_in: Option<PathBuf>,
    /// Confirm the exact current queue row to avoid dropping the next row by mistake.
    #[arg(long, requires = "hold_in")]
    pub held_row: Option<usize>,
    /// Reason this capture could not be completed.
    #[arg(long, requires = "hold_in")]
    pub reason: Option<HoldReason>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    path: PathBuf,
    sha256: String,
}
impl Input {
    fn new(path: &Path) -> Result<Self> {
        let path = path.canonicalize()?;
        ensure!(path.is_file(), "Expected a file");
        Ok(Self {
            sha256: install::sha(&path)?,
            path,
        })
    }
    fn check(&self) -> Result<()> {
        ensure!(
            install::sha(&self.path)? == self.sha256,
            "A sequence input changed"
        );
        Ok(())
    }
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Held {
    row: usize,
    step: usize,
    reason: HoldReason,
    previous_batch_sha256: String,
}
#[derive(clap::ValueEnum, Copy, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HoldReason {
    Timing,
    Pose,
    Scene,
    Obstruction,
    Interrupted,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Batch {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    play: Option<replay::play::Play>,
    queue: Input,
    reference: Input,
    replay: Input,
    rows: Vec<usize>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    held: Vec<Held>,
    match_id: u32,
}
impl Batch {
    fn validate_all(&self, q: &Value) -> Result<()> {
        let all: Vec<_> = self
            .rows
            .iter()
            .copied()
            .chain(self.held.iter().map(|h| h.row))
            .collect();
        validate(&all, q, self.match_id, &self.replay.sha256)
    }
    fn hold(&mut self, step: usize, row: usize, reason: HoldReason, old: String) -> Result<()> {
        let i = step / 3;
        ensure!(
            self.rows.get(i) == Some(&row),
            "Only the current pending row can be held"
        );
        self.rows.remove(i);
        self.held.push(Held {
            row,
            step,
            reason,
            previous_batch_sha256: old,
        });
        Ok(())
    }
}
pub(crate) const SEEK_LEAD: u32 = 275;
fn seek(row: &Value) -> Result<String> {
    let target: u32 = serde_json::from_value(row["tick"].clone())?;
    let net: u32 = serde_json::from_value(row["engine"].clone())?;
    ensure!(
        (1920..=4_000_000).contains(&target) && row["mode"] == "fly",
        "Expected an in-range free camera target"
    );
    let lead = SEEK_LEAD;
    let r = readout::Reading {
        tick: target - lead,
        engine: net.checked_sub(lead).context("Clock underflow")?,
        pose: None,
    };
    // Validate the numeric pose too. Never relay arbitrary queue.command text.
    r.step(row)?;
    Ok(format!("demo_gototick {}", r.tick))
}
fn validate(rows: &[usize], q: &Value, mid: u32, digest: &str) -> Result<()> {
    ensure!(
        mid > 0 && q["match_id"] == mid && q["demo"] == digest,
        "Wrong recording or match"
    );
    ensure!((1..=512).contains(&rows.len()), "Expected 1..512 captures");
    let mut seen = BTreeSet::new();
    for &i in rows {
        ensure!(seen.insert(i), "Repeated row in sequence");
        seek(q["rows"].get(i).context("Missing row")?)?;
    }
    Ok(())
}
fn save<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    use std::io::Write;
    let mut f = tempfile::NamedTempFile::new_in(path.parent().context("Missing output parent")?)?;
    f.write_all(&serde_json::to_vec_pretty(value)?)?;
    f.as_file().sync_all()?;
    f.persist_noclobber(path)?;
    Ok(())
}
fn folder(dir: &Path) -> Result<()> {
    ensure!(!dir.exists(), "Choose a fresh sequence folder");
    if let Some(p) = dir.parent()
        && !p.as_os_str().is_empty()
    {
        fs::create_dir_all(p)?;
    }
    fs::create_dir(dir)?;
    Ok(())
}
fn check_targets(q: &Value, rows: &[usize], play: replay::play::Play) -> Result<()> {
    for &i in rows {
        let tick: u32 = serde_json::from_value(q["rows"][i]["tick"].clone())?;
        play.check(tick)
            .with_context(|| format!("Queue row {i} is not playable"))?;
    }
    Ok(())
}
#[test]
fn check_only_selected_rows_before_first_seek() {
    let play = replay::play::Play {
        start: 2,
        end_exclusive: 58023,
        winner: 3,
    };
    let q = json!({"rows":[{"tick":47360},{"tick":60160},{"tick":58023}]});
    assert!(check_targets(&q, &[0], play).is_ok());
    for i in [1, 2, 3] {
        assert!(check_targets(&q, &[0, i], play).is_err());
    }
}
pub fn start(home: &Path, a: Sequence) -> Result<()> {
    let mut batch = Batch {
        play: None,
        queue: Input::new(&a.queue)?,
        reference: Input::new(&a.reference)?,
        replay: Input::new(&a.replay)?,
        rows: a.rows,
        held: Vec::new(),
        match_id: a.match_id,
    };
    let q: Value = read(&batch.queue.path)?;
    validate(&batch.rows, &q, batch.match_id, &batch.replay.sha256)?;
    let (cal, sha) = proof::picture(&batch.reference.path)?;
    ensure!(batch.reference.sha256 == sha, "Reference changed");
    readout::Digits::from_image(&cal)?;
    let source = install::identity()?.1;
    batch.queue.check()?;
    ensure!(
        q["source"] == serde_json::to_value(&source)?,
        "Queue is for a different build"
    );
    let play = replay::play::scan(&batch.replay.path, batch.match_id, source.client)?;
    batch.replay.check()?;
    check_targets(&q, &batch.rows, play)?;
    if let Some(path) = &a.check_index {
        if q["status"] == "event_study_only" {
            plan::events::check_queue(home, path, &q, play)?;
        } else {
            plan::scout::check_queue(home, path, &q, &batch.rows, play)?;
        }
        batch.queue.check()?;
    }
    batch.play = Some(play);
    folder(&a.out)?;
    save(&a.out.join("batch.json"), &batch)?;
    next(Next {
        dir: a.out,
        image: None,
        step: None,
        retry_in: None,
        hold_in: None,
        held_row: None,
        reason: None,
    })
}

fn submit_allowed(prior: &[Input], cap: &Input, expected: usize, max: usize) -> Result<()> {
    ensure!(
        prior.len() == expected && expected < max,
        "Unexpected step or sequence already complete"
    );
    ensure!(
        prior
            .iter()
            .all(|i| i.path != cap.path && i.sha256 != cap.sha256),
        "Capture path or pixels already recorded"
    );
    Ok(())
}
// A noisy long step may leave a UI message between the pause and getpos.
// Offer a second, mutually exclusive route with a short last step. Only
// start it from the original verified pause. Both routes require the same
// exact end clocks, position, angles and continuity evidence.
fn arrival(command: &str, from: u32, ticks: u32) -> Result<Value> {
    ensure!((128..=5500).contains(&ticks), "Invalid step count");
    let prefix = command
        .strip_suffix(&format!("; demo_step_tick {ticks}"))
        .context("Step disagreement")?;
    let head = ticks - 4;
    let first = format!("{prefix}; demo_step_tick {head}");
    Ok(
        json!({"stage":"arrived","from":from,"commands":[command,"getpos"],"ticks":ticks,"console":true,
       "short_finish":{"commands":[first,"demo_step_tick 4","getpos"],"ticks":[head,4]}}),
    )
}
#[test]
fn short_finish_has_the_same_end_and_never_uses_queue_text() -> Result<()> {
    for ticks in [128u32, 269, 4555, 5500] {
        let start = readout::Reading {
            engine: 5500,
            tick: 3500,
            pose: None,
        };
        let row = json!({"mode":"fly","position":[8.,10.,20.],"angles":[9.,-21.],"tick":3500+ticks,"engine":5500+ticks,"command":"never copy this","clear":15,"pre_roll":3500+ticks-128});
        let full = start.step(&row)?;
        let plan = arrival(&full, start.tick, ticks)?;
        assert_eq!(plan["commands"][0], full);
        assert_eq!(
            plan["short_finish"]["commands"][0],
            format!(
                "spec_goto 8.000 10.000 20.000 9.000 -21.000; demo_step_tick {}",
                ticks - 4
            )
        );
        assert_eq!(plan["short_finish"]["ticks"], json!([ticks - 4, 4]));
        assert!(arrival(&full, start.tick, ticks - 1).is_err());
    }
    Ok(())
}
fn phase(row: &Value, chunk: &[Input], reference: &Input) -> Result<Value> {
    let dst: u32 = serde_json::from_value(row["tick"].clone())?;
    if chunk.is_empty() {
        return Ok(
            json!({"stage":"before","commands":[seek(row)?,"demo_pause","demo_step_tick 6"],"console":true}),
        );
    }
    let (cal, cs) = proof::picture(&reference.path)?;
    ensure!(cs == reference.sha256, "Calibration changed");
    let digits = readout::Digits::from_image(&cal)?;
    let pixels = |i: usize| -> Result<image::RgbImage> {
        let c = &chunk[i];
        let (im, h) = proof::picture(&c.path)?;
        ensure!(c.sha256 == h, "Capture changed");
        Ok(im)
    };
    let observed = digits.observe(&pixels(0)?)?;
    let command = observed.step(row)?;
    let ticks = dst - observed.tick;
    ensure!(ticks <= 5500, "Seek too far back. Retry the pre-roll");
    if chunk.len() == 1 {
        return arrival(&command, observed.tick, ticks);
    }
    let console = pixels(1)?;
    let end = digits.observe(&console)?;
    end.verify(row, observed.tick)?;
    if chunk.len() == 2 {
        return Ok(json!({"stage":"image","observed":end,"commands":[],"console":false}));
    }
    ensure!(chunk.len() == 3, "Invalid image triple");
    proof::continuity(&console, &pixels(2)?)?;
    Ok(json!({"stage":"collected","commands":[],"console":false}))
}
fn report(batch: &Batch, q: &Value, seq: &[Input]) -> Result<Value> {
    let slot = seq.len() / 3;
    let mut out = if batch.rows.is_empty() {
        json!({"stage":"all_held","commands":[],"console":false})
    } else if slot == batch.rows.len() {
        json!({"stage":"ready_to_verify","commands":[],"console":false})
    } else {
        let i = batch.rows[slot];
        let row = &q["rows"][i];
        let mut v = phase(row, &seq[slot * 3..], &batch.reference)?;
        v["row"] = json!(i);
        v["tick"] = row["tick"].clone();
        v["engine"] = row["engine"].clone();
        v
    };
    out["match_id"] = json!(batch.match_id);
    out["step"] = json!(seq.len());
    out["collected"] = json!(slot);
    out["total"] = json!(batch.rows.len());
    out["held_count"] = json!(batch.held.len());
    Ok(out)
}

pub fn next(a: Next) -> Result<()> {
    let spec = a.dir.join("batch.json");
    let digest = install::sha(&spec)?;
    let mut b: Batch = read(&spec)?;
    b.queue.check()?;
    let q: Value = read(&b.queue.path)?;
    b.validate_all(&q)?;
    let total = b.rows.len() * 3;
    let p = |i: usize| a.dir.join(format!("step-{i:04}.json"));
    let mut inputs = Vec::<Input>::new();
    for n in 0..total {
        if p(n).exists() {
            ensure!(n == inputs.len(), "Missing step");
            let (id, cap): (String, Input) = read(&p(n))?;
            ensure!(id == digest, "Sequence changed");
            submit_allowed(&inputs, &cap, n, total)?;
            inputs.push(cap);
        }
    }
    if let Some(dst) = a.retry_in.as_ref().or(a.hold_in.as_ref()) {
        // Keep the old recording and all attempts intact. An incomplete
        // triplet is never promoted after a replay re-seek.
        if a.hold_in.is_some() {
            b.hold(
                inputs.len(),
                a.held_row.context("Missing queue row")?,
                a.reason.context("Missing reason")?,
                digest.clone(),
            )?;
            b.validate_all(&q)?;
        } else {
            ensure!(!inputs.len().is_multiple_of(3), "No partial shot to retry");
        }
        let done = inputs.len() / 3 * 3;
        let prior = &inputs[..done];
        b.replay.check()?;
        b.reference.check()?;
        for c in prior {
            c.check()?;
        }
        ensure!(
            install::sha(&spec)? == digest && !p(inputs.len()).exists(),
            "Sequence changed while copying"
        );
        folder(dst)?;
        save(&dst.join("batch.json"), &b)?;
        let new_id = install::sha(&dst.join("batch.json"))?;
        for (i, c) in prior.iter().enumerate() {
            save(&dst.join(format!("step-{i:04}.json")), &(&new_id, c))?;
        }
        // The last incomplete shot might have been held. In that case the
        // new sequence immediately makes its sheet from the complete triples.
        return next(Next {
            dir: dst.clone(),
            image: None,
            step: None,
            retry_in: None,
            hold_in: None,
            held_row: None,
            reason: None,
        });
    }
    if inputs.len() < total {
        let play = if let Some(play) = b.play {
            play
        } else {
            // Support resuming old captures without rewriting their evidence.
            let play =
                replay::play::scan(&b.replay.path, b.match_id, install::identity()?.1.client)?;
            b.replay.check()?;
            play
        };
        check_targets(&q, &b.rows[inputs.len() / 3..], play)?;
    }
    let mut status = report(&b, &q, &inputs)?;
    if let Some(image) = &a.image {
        let n = a.step.context("Supply the expected step")?;
        let cap = Input::new(image)?;
        submit_allowed(&inputs, &cap, n, total)?;
        ensure!(
            cap.sha256 != b.reference.sha256,
            "Calibration is not a capture"
        );
        inputs.push(cap);
        if inputs.len().is_multiple_of(3) {
            let slot = n / 3;
            phase(&q["rows"][b.rows[slot]], &inputs[slot * 3..], &b.reference)?;
        }
        status = report(&b, &q, &inputs)?;
        ensure!(
            install::sha(&spec)? == digest,
            "Sequence changed during capture"
        );
        save(&p(n), &(&digest, &inputs[n]))?;
    }
    if total > 0 && inputs.len() == total {
        b.replay.check()?;
        b.reference.check()?;
        for c in &inputs {
            c.check()?;
        }
        let shots:Vec<_>=inputs.chunks_exact(3).zip(&b.rows).map(|(imgs,idx)|json!({
            "queue":b.queue.path,"row":idx,"before":imgs[0].path,"arrived":imgs[1].path,"image":imgs[2].path
        })).collect();
        let sheet = json!({"reference":b.reference.path,"replay":b.replay.path,"match_id":b.match_id,"shots":shots});
        let file = a.dir.join("sheet.json");
        if !file.exists() {
            save(&file, &sheet)?;
        }
        ensure!(
            sheet == read::<Value>(&file)?,
            "Sheet differs from sequence"
        );
        status["sheet"] = json!(file);
    }
    status["directory"] = json!(&a.dir);
    println!("{status}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn pre_roll_and_dedup_without_executing_queue_text() -> Result<()> {
        let demo = "a".repeat(64);
        let mut q = json!({"match_id":61,"demo":demo,"rows":[{"tick":3840,"engine":6840,"position":[5.,9.,8.],"angles":[9.,-21.],"mode":"fly","clear":15,"pre_roll":3712,"command":"not from operator"}]});
        assert_eq!(seek(&q["rows"][0])?, "demo_gototick 3565");
        validate(&[0], &q, 61, &demo)?;
        for items in [vec![], vec![0, 0], vec![1]] {
            assert!(validate(&items, &q, 61, &demo).is_err());
        }
        assert!(validate(&[0], &q, 62, &demo).is_err());
        assert!(validate(&[0], &q, 61, "different").is_err());
        q["rows"][0]["position"][0] = json!("0; text");
        assert!(validate(&[0], &q, 61, &demo).is_err());
        q["rows"][0]["position"][0] = json!(5.);
        q["rows"][0]["tick"] = json!(90);
        assert!(seek(&q["rows"][0]).is_err());
        Ok(())
    }
    #[test]
    fn held_rows_cannot_replace_completed_steps_or_reappear() -> Result<()> {
        let input = || Input {
            path: PathBuf::new(),
            sha256: "ref".into(),
        };
        let mut b = Batch {
            play: None,
            queue: input(),
            reference: input(),
            replay: input(),
            rows: vec![2, 0, 1],
            match_id: 1,
            held: vec![],
        };
        let row = json!({"tick":3200,"engine":4800,"clear":15,"pre_roll":3072,"mode":"fly","position":[1.,2.,3.],"angles":[9.,90.]});
        let q = json!({"match_id":1,"demo":"ref","rows":vec![row;3]});
        b.validate_all(&q)?;
        assert!(b.hold(4, 2, HoldReason::Scene, "old".into()).is_err());
        b.hold(4, 0, HoldReason::Scene, "old".into())?;
        assert_eq!(b.rows, vec![2, 1]);
        assert!(b.hold(4, 0, HoldReason::Scene, "old".into()).is_err());
        b.validate_all(&q)?;
        b.rows.push(0);
        assert!(b.validate_all(&q).is_err());
        b.rows.pop();
        b.hold(3, 1, HoldReason::Obstruction, "new".into())?;
        assert!(b.hold(3, 2, HoldReason::Timing, "new".into()).is_err());
        assert_eq!(
            report(&b, &q, &[input(), input(), input()])?["stage"],
            "ready_to_verify"
        );
        let mut last = Batch {
            rows: vec![0],
            held: vec![],
            ..b
        };
        last.hold(2, 0, HoldReason::Timing, "none".into())?;
        last.validate_all(&q)?;
        let r = report(&last, &q, &[])?;
        assert_eq!(r["stage"], "all_held");
        assert_eq!(r["held_count"], 1);
        Ok(())
    }

    #[test]
    fn compare_step_and_never_clobber_evidence() -> Result<()> {
        let d = tempfile::tempdir()?;
        let p = d.path().join("item");
        save(&p, &"first")?;
        assert!(save(&p, &"second").is_err());
        assert_eq!(read::<String>(&p)?, "first");
        let prior = [Input::new(&p)?];
        let other = Input {
            path: p.with_extension("other"),
            sha256: "other".into(),
        };
        assert!(submit_allowed(&prior, &prior[0], 1, 3).is_err());
        assert!(submit_allowed(&prior, &other, 0, 3).is_err());
        assert!(submit_allowed(&prior, &other, 1, 1).is_err());
        submit_allowed(&prior, &other, 1, 3)?;
        Ok(())
    }
}
