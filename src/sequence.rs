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
struct Batch {
    queue: Input,
    reference: Input,
    replay: Input,
    rows: Vec<usize>,
    match_id: u32,
}
fn seek(row: &Value) -> Result<String> {
    let target: u32 = serde_json::from_value(row["tick"].clone())?;
    let net: u32 = serde_json::from_value(row["engine"].clone())?;
    ensure!(
        (1920..=4_000_000).contains(&target) && row["mode"] == "fly",
        "Expected an in-range free camera target"
    );
    let lead = 275;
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
pub fn start(a: Sequence) -> Result<()> {
    let batch = Batch {
        queue: Input::new(&a.queue)?,
        reference: Input::new(&a.reference)?,
        replay: Input::new(&a.replay)?,
        rows: a.rows,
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
        q["source"] == serde_json::to_value(source)?,
        "Queue is for a different build"
    );
    folder(&a.out)?;
    save(&a.out.join("batch.json"), &batch)?;
    next(Next {
        dir: a.out,
        image: None,
        step: None,
        retry_in: None,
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
        return Ok(
            json!({"stage":"arrived","from":observed.tick,"commands":[command,"getpos"],"ticks":ticks,"console":true}),
        );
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
    let mut out = if slot == batch.rows.len() {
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
    Ok(out)
}

pub fn next(a: Next) -> Result<()> {
    let spec = a.dir.join("batch.json");
    let digest = install::sha(&spec)?;
    let b: Batch = read(&spec)?;
    b.queue.check()?;
    let q: Value = read(&b.queue.path)?;
    validate(&b.rows, &q, b.match_id, &b.replay.sha256)?;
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
    if let Some(dst) = &a.retry_in {
        // Keep the old recording and all attempts intact. An incomplete
        // triplet is never promoted after a replay re-seek.
        ensure!(!inputs.len().is_multiple_of(3), "No partial shot to retry");
        let done = inputs.len() / 3 * 3;
        let prior = &inputs[..done];
        b.replay.check()?;
        b.reference.check()?;
        for c in prior {
            c.check()?;
        }
        let mut status = report(&b, &q, prior)?;
        folder(dst)?;
        save(&dst.join("batch.json"), &b)?;
        let new_id = install::sha(&dst.join("batch.json"))?;
        for (i, c) in prior.iter().enumerate() {
            save(&dst.join(format!("step-{i:04}.json")), &(&new_id, c))?;
        }
        status["directory"] = json!(dst);
        println!("{status}");
        return Ok(());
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
    if inputs.len() == total {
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
