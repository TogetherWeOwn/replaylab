//! Take a batch of observed clocks, poses and screenshots. Keep the
//! requested values and the actual observations separate until validation.
use crate::*;
use anyhow::Context;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Deserialize)]
struct Round {
    status: String,
    frames: usize,
    queues: Vec<QueueRef>,
}
#[derive(Deserialize)]
struct QueueRef {
    queue: String,
    queue_sha256: String,
    rows: usize,
    match_id: u32,
    replay: PathBuf,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Sheet {
    collection_sha256: String,
    shots: Vec<Shot>,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Shot {
    match_id: u32,
    row: usize,
    observed: Option<Observation>,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Observation {
    image: PathBuf,
    before: String,
    after: String,
    getpos: String,
}
#[derive(clap::Args)]
pub struct Ingest {
    /// Round directory containing collection.json and the individual queues.
    pub round: PathBuf,
    /// Fresh output for pending captures grouped by match.
    pub out: PathBuf,
    /// Completed copy of observations.json. Omit to draft an empty sheet.
    #[arg(long)]
    pub observations: Option<PathBuf>,
}
fn clock(line: &str) -> Result<(u32, u32)> {
    let s = line.trim().strip_prefix("[Demo] ").unwrap_or(line.trim());
    let s = s
        .strip_prefix("Demo paused at engine time ")
        .context("Expected a complete replay pause line")?;
    let (a, b) = s
        .split_once(", demo tick ")
        .context("Missing recorded tick")?;
    let engine = a.parse::<u32>()?;
    let tick = b.parse::<u32>()?;
    ensure!(engine > 0 && tick > 0, "Invalid clock");
    Ok((engine, tick))
}
fn observed(o: &Observation) -> Result<(u32, u32, u32)> {
    let (from_engine, start) = clock(&o.before)?;
    let (end_engine, end) = clock(&o.after)?;
    ensure!(
        end.checked_sub(start)
            .is_some_and(|v| v >= 128 && from_engine.checked_add(v) == Some(end_engine)),
        "Playback clocks disagree or pre-roll is too short"
    );
    Ok((start, end_engine, end))
}
pub fn run(args: Ingest) -> Result<()> {
    ensure!(!args.out.exists(), "Use a fresh destination");
    let file = args.round.join("collection.json");
    let sha = install::sha(&file)?;
    let r: Round = read(&file)?;
    ensure!(
        r.status == "pending_pixel_review" && r.frames > 0,
        "No pending captures"
    );
    let mut source = BTreeMap::new();
    let mut shots = vec![];
    for q in &r.queues {
        ensure!(
            q.match_id > 0
                && q.queue == format!("{}.json", q.match_id)
                && source.insert(q.match_id, q).is_none(),
            "Invalid queue reference"
        );
        let p = args.round.join(&q.queue);
        ensure!(install::sha(&p)? == q.queue_sha256, "Queue changed");
        let batch: Value = read(&p)?;
        ensure!(
            batch["match_id"] == q.match_id
                && batch["rows"].as_array().is_some_and(|a| a.len() == q.rows),
            "Invalid queue contents"
        );
        for row in 0..q.rows {
            shots.push(Shot {
                match_id: q.match_id,
                row,
                observed: None,
            });
        }
    }
    ensure!(shots.len() == r.frames, "Incomplete collection");
    let parent = args
        .out
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    fs::create_dir_all(parent)?;
    let stage = tempfile::tempdir_in(parent)?;
    let dest = stage.path();
    if let Some(path) = args.observations {
        let sheet: Sheet = read(&path)?;
        ensure!(
            sheet.collection_sha256 == sha && sheet.shots.len() == shots.len(),
            "Use the matching, complete sheet"
        );
        let mut digests = BTreeSet::new();
        let base = path.parent().unwrap_or(Path::new("."));
        for (request, record) in shots.iter().zip(sheet.shots) {
            let id = request.match_id;
            ensure!(
                id == record.match_id && record.row == request.row,
                "Changed shot order"
            );
            if let Some(o) = record.observed {
                let (from, engine_tick, demo_tick) = observed(&o)?;
                let q = source[&id];
                let image = base.join(&o.image);
                ensure!(
                    digests.insert(install::sha(&image)?),
                    "Duplicate screenshot"
                );
                capture::capture(capture::Capture {
                    queue: args.round.join(&q.queue),
                    row: record.row,
                    image,
                    out: dest.join(id.to_string()),
                    demo_tick,
                    engine_tick,
                    from,
                    match_id: id,
                    view: "clean".into(),
                    getpos: Some(o.getpos),
                    replay: q.replay.clone(),
                })
                .with_context(|| format!("Shot {} in match {id}", record.row))?;
            }
        }
        ensure!(!digests.is_empty(), "No observations supplied");
        write(
            &dest.join("receipt.json"),
            &serde_json::json!({"state":"pending_pixel_review","collection_sha256":sha,"observations_sha256":install::sha(&path)?,"frames":digests.len(),"screenshots":digests}),
        )?;
        println!(
            "{} validated captures. {} unfilled. No labels.",
            digests.len(),
            r.frames - digests.len()
        );
    } else {
        write(
            &dest.join("observations.json"),
            &Sheet {
                collection_sha256: sha,
                shots,
            },
        )?;
        println!("{} empty observation records", r.frames);
    }
    fs::rename(dest, &args.out)?;
    Ok(())
}
#[test]
fn separate_reported_clocks_from_targets() {
    let mut observation = Observation {
        image: "shot.png".into(),
        before: "[Demo] Demo paused at engine time 14877, demo tick 8192".into(),
        after: "Demo paused at engine time 15005, demo tick 8320".into(),
        getpos: String::new(),
    };
    assert_eq!(observed(&observation).unwrap(), (8192, 15005, 8320));
    observation.after = "Demo paused at engine time 15006, demo tick 8320".into();
    assert!(observed(&observation).is_err());
    observation.after = "Demo paused at engine time 15004, demo tick 8319".into();
    assert!(observed(&observation).is_err());
    assert!(clock("demo_gototick 8191").is_err());
}
