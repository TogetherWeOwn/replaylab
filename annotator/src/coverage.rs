//! Count verified training examples and checkpoint one complete replay at a time.
use crate::{batch, data, ledger, library::*, studio};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::Read,
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

#[derive(clap::Args, Clone)]
pub struct Goals {
    #[arg(long, default_value_t = 1500)]
    pub positives: usize,
    #[arg(long, default_value_t = 10000)]
    pub instances: usize,
}
#[derive(clap::Args)]
pub struct Collect {
    pub profile: PathBuf,
    pub output: PathBuf,
    #[command(flatten)]
    pub goals: Goals,
    #[arg(long, default_value_t = 1)]
    pub max_matches: usize,
    #[arg(long, default_value_t = 0)]
    pub max_downloads: usize,
    #[arg(long, default_value_t = 0)]
    pub discover: usize,
    #[arg(long, default_value_t = 10)]
    pub interval_seconds: u64,
}

fn similar(a: &[u8], b: &[u8]) -> bool {
    a.iter()
        .zip(b)
        .map(|(x, y)| x.abs_diff(*y) as usize)
        .sum::<usize>()
        <= a.len() * 3
}
pub fn report(job: &Path, selection: Option<&[String]>, goals: &Goals) -> Result<Value> {
    ensure!(
        goals.positives > 0 && goals.instances > 0,
        "Both goals must be positive"
    );
    let root = data::dataset(job);
    let found = root.join("classes.json").try_exists()?;
    let mut held = false;
    let mut keys = vec![];
    let mut totals = BTreeMap::<String, (usize, usize)>::new();
    if found {
        let review_job = root.join("review-classes.json").try_exists()?;
        keys = if review_job {
            held = true;
            serde_json::from_value(read(&root.join("review-classes.json"))?)?
        } else {
            ledger::keys(&root)?
        };
        if !held {
            held = ledger::check(&root, &keys)?;
        }
        let automatic = root.join("report.json").try_exists()?;
        if automatic {
            crate::dataset::verify(&root, false)?;
        }
        let project = data::Project::open(&root)?;
        // Preview the exact accepted export, never the projected candidates.
        if root.join("review-classes.json").try_exists()?
            && project.frames.iter().any(|f| f.confirmed)
        {
            let tmp = tempfile::tempdir()?;
            let dest = tmp.path().join("accepted");
            project.export(&dest)?;
            let mut stats = report(&dest, selection, goals)?;
            if project.frames.iter().any(|f| !f.confirmed) {
                stats["review_required"] = json!(true);
                stats["complete"] = json!(false);
            }
            return Ok(stats);
        }
        let mut seen = BTreeSet::new();
        let mut samples = BTreeMap::<String, Vec<Vec<u8>>>::new();
        let mut splits = BTreeMap::new();
        for frame in &project.frames {
            ensure!(
                splits
                    .insert(frame.group_id(), &frame.split)
                    .is_none_or(|s| s == &frame.split),
                "Match crosses splits"
            );
        }
        for line in fs::read_to_string(root.join("audit.jsonl"))?.lines() {
            let r: Value = serde_json::from_str(line)?;
            if (held && !review_job) || r["split"] != "train" {
                continue;
            }
            let measured = automatic
                && r["mask"]
                    .as_str()
                    .is_some_and(|s| s.len() == 64 && s.bytes().all(|c| c.is_ascii_hexdigit()));
            let reviewed = r["boxes"].is_array()
                && (r["reviewed"] == true
                    || (r["evidence"]["kind"] == "measured"
                        && r["boxes"][0]["source"] == "depth"
                        && r["event_original"]["measurement"]["pixels"]
                            .as_u64()
                            .is_some_and(|p| p > 0)));
            if !(measured || reviewed) {
                continue;
            }
            let mut boxes = BTreeMap::<String, BTreeSet<String>>::new();
            for obj in r[if measured { "objects" } else { "boxes" }]
                .as_array()
                .context("Missing annotations")?
            {
                if measured && !obj["pixels"].as_u64().is_some_and(|n| n > 0) {
                    continue;
                }
                let key = obj[if measured { "class" } else { "key" }]
                    .as_str()
                    .context("Missing class")?;
                ensure!(keys.iter().any(|k| k == key), "Unknown annotation");
                boxes
                    .entry(key.into())
                    .or_default()
                    .insert(obj["bbox"].to_string());
            }
            if boxes.is_empty() || !seen.insert(r["image"].to_string()) {
                continue;
            }
            let id = r["id"].as_str().context("Missing ID")?;
            let image = image::open(root.join("images/train").join(format!("{id}.png")))?;
            let thumb = image.thumbnail_exact(16, 16).to_rgb8().into_raw();
            let group = if r["match"].is_null() {
                &r["group"]
            } else {
                &r["match"]
            };
            let prior = samples.entry(group.to_string()).or_default();
            if prior.iter().any(|p| similar(p, &thumb)) {
                continue;
            }
            prior.push(thumb);
            for (key, items) in boxes {
                let entry = totals.entry(key).or_default();
                entry.0 += 1;
                entry.1 += items.len();
            }
        }
    } else {
        ensure!(
            selection.is_some() && !job.join("active.json").try_exists()?,
            "No verified dataset"
        );
    }
    if let Some(selected) = selection {
        keys = selected.to_vec();
    } else if job.join("active-classes.json").try_exists()? {
        keys = serde_json::from_value(read(&job.join("active-classes.json"))?)?;
    }
    let mut complete = !held && !keys.is_empty();
    let mut rows = vec![];
    for key in keys {
        let (p, n) = totals.get(&key).copied().unwrap_or_default();
        complete &= p >= goals.positives && n >= goals.instances;
        rows.push(json!({"key":key,"positives":p,"instances":n,"positive_deficit":goals.positives.saturating_sub(p),"instance_deficit":goals.instances.saturating_sub(n)}));
    }
    Ok(json!({"complete":complete,"review_required":held,"classes":rows}))
}

fn now() -> Result<u64> {
    Ok(SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs())
}
fn candidates(rows: &[Value], time: u64, limit: usize) -> Vec<u32> {
    let mut ids = vec![];
    for r in rows {
        if let (Some(start), Some(duration), Some(mid)) = (
            r["start_time"].as_u64(),
            r["duration_s"].as_u64(),
            r["match_id"].as_u64().and_then(|i| u32::try_from(i).ok()),
        ) && mid > 0
            && r["match_mode"] == 1
            && r["game_mode"] == 1
            && duration >= 600
            && start.saturating_add(duration).saturating_add(900) <= time
        {
            ids.push((start, mid));
        }
    }
    ids.sort_unstable_by(|a, b| b.cmp(a));
    let mut seen = BTreeSet::new();
    ids.into_iter()
        .map(|(_, i)| i)
        .filter(|i| seen.insert(*i))
        .take(limit)
        .collect()
}
pub fn browse(limit: usize) -> Result<Vec<(u32, u64)>> {
    ensure!((1..=100).contains(&limit), "Choose 1 to 100 matches");
    let response = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(25))
        .redirect(reqwest::redirect::Policy::none())
        .build()?
        .get("https://api.deadlock-api.com/v1/matches/recently-fetched")
        .header("User-Agent", "ReplayLab/0.1 (offline replay research)")
        .send()?
        .error_for_status()?;
    let rows: Vec<Value> = serde_json::from_reader(response.take(16 * 1024 * 1024))?;
    Ok(candidates(&rows, now()?, limit)
        .into_iter()
        .map(|id| {
            (
                id,
                rows.iter()
                    .find(|r| r["match_id"] == id)
                    .and_then(|r| r["duration_s"].as_u64())
                    .unwrap_or_default(),
            )
        })
        .collect())
}
fn checkpoint(path: &Path, state: &mut Value, reason: &str) -> Result<()> {
    state["reason"] = json!(reason);
    ledger::replace(path, state)
}
impl Collect {
    pub fn run(&self) -> Result<Value> {
        let job = &self.output;
        let _lock = batch::lock(&job.join("collection"))?;
        let state_path = job.join("collection.json");
        let mut config = studio::defaults(&[]);
        config.as_object_mut().unwrap().extend(
            read(&self.profile)?
                .as_object()
                .context("Invalid profile")?
                .clone(),
        );
        let selected = batch::selection(&serde_json::from_value::<Vec<String>>(
            config["classes"].clone(),
        )?)?
        .requested;
        let home = home()?;
        let mut ids: Vec<u32> = serde_json::from_value(config["matches"].clone())?;
        let mut library = local(&home)?;
        let remote = config["download"] == true;
        let build = config["build"]
            .as_str()
            .context("Missing build")?
            .to_owned();
        let reserve = config["reserve_gib"]
            .as_u64()
            .filter(|n| *n > 0 && *n <= u32::MAX as u64)
            .context("Invalid reserve")?
            << 30;
        let budget = config["budget_gib"]
            .as_u64()
            .filter(|n| *n > 0 && *n <= u32::MAX as u64)
            .context("Invalid budget")?;
        ensure!(
            self.max_matches > 0
                && self.interval_seconds > 0
                && self.discover <= 100
                && (remote || (self.discover == 0 && self.max_downloads == 0))
                && config["files"] == json!([]),
            "Use match IDs and explicit download permission for bounded discovery"
        );
        config["download"] = json!(false);
        let mut fixed = config.clone();
        for key in ["matches", "classes"] {
            fixed.as_object_mut().unwrap().remove(key);
        }
        let mut state = if state_path.try_exists()? {
            read(&state_path)?
        } else {
            json!({"config":fixed,"done":[],"downloads":[],"pending":{},"discovered":[],"last_request":0})
        };
        ensure!(state["config"] == fixed, "Collection settings changed");
        let mut done: Vec<u32> = serde_json::from_value(state["done"].clone())?;
        let mut attempted: Vec<u32> = serde_json::from_value(state["downloads"].clone())?;
        let mut pool: Vec<u32> = serde_json::from_value(state["discovered"].clone())?;
        if ids.is_empty() && self.discover == 0 {
            ids.extend(library.iter().map(|r| r.match_id));
        }
        let mut waves = 0;
        let rate = |s: &Value| -> Result<bool> {
            Ok(
                now()?.saturating_sub(s["last_request"].as_u64().context("Invalid checkpoint")?)
                    >= self.interval_seconds,
            )
        };
        let mut discovered = false;
        ensure!(ids.iter().all(|id| *id > 0), "Invalid match ID");
        let reason = loop {
            let stats = report(job, Some(&selected), &self.goals)?;
            state["coverage"] = stats.clone();
            if stats["review_required"] == true {
                break "review";
            }
            if stats["complete"] == true {
                break "complete";
            }
            if waves >= self.max_matches {
                break "wave limit";
            }
            if fs2::available_space(job)? <= reserve || fs2::available_space(&home)? <= reserve {
                break "disk reserve";
            }
            if job.join("pause.request").try_exists()? {
                break "paused";
            }
            let mut queue = ids
                .iter()
                .chain(&pool)
                .copied()
                .filter(|id| !done.contains(id))
                .collect::<Vec<_>>();
            if queue.is_empty() && self.discover > 0 && !discovered {
                if !rate(&state)? {
                    break "rate limit";
                }
                state["last_request"] = json!(now()?);
                checkpoint(&state_path, &mut state, "discovery pending")?;
                for (id, _) in browse(self.discover)? {
                    if !pool.contains(&id) {
                        pool.push(id);
                    }
                }
                state["discovered"] = json!(pool);
                discovered = true;
                continue;
            }
            let score = |id: &u32| {
                let record = library.iter().find(|r| r.match_id == *id);
                let mut priority = 0u64;
                if let Some(r) = record {
                    for hero in &r.hero_ids {
                        if let Some(row) = stats["classes"]
                            .as_array()
                            .unwrap()
                            .iter()
                            .find(|r| r["key"] == format!("hero_{hero}"))
                        {
                            priority = priority
                                .saturating_add(row["positive_deficit"].as_u64().unwrap())
                                .saturating_add(row["instance_deficit"].as_u64().unwrap());
                        }
                    }
                }
                (record.is_some(), priority)
            };
            queue.sort_by_key(|id| std::cmp::Reverse(score(id)));
            let Some(mid) = queue.first().copied() else {
                break "exhausted";
            };
            ensure!(mid > 0, "Invalid match ID");
            let key = mid.to_string();
            if !library.iter().any(|r| r.match_id == mid) {
                state["pending"][&key] = json!("missing recording");
                if !remote || attempted.len() >= self.max_downloads {
                    break "download limit";
                }
                if attempted.contains(&mid) {
                    break "verify pending download";
                }
                if !rate(&state)? {
                    break "rate limit";
                }
                attempted.push(mid);
                state["downloads"] = json!(attempted);
                state["last_request"] = json!(now()?);
                checkpoint(&state_path, &mut state, "download pending")?;
                ensure!(
                    native(&home, &build)?
                        .args([
                            "fetch",
                            "--ids",
                            &key,
                            "--npcs",
                            "--count",
                            "1",
                            "--max-lookups",
                            "1",
                            "--budget-gib",
                            &budget.to_string()
                        ])
                        .status()?
                        .success(),
                    "Download failed"
                );
                library = local(&home)?;
                continue;
            }
            let wave = job.join("waves").join(&key);
            let mut profile = config.clone();
            profile["matches"] = json!([mid]);
            for split in ["test", "validation"] {
                profile[split]
                    .as_array_mut()
                    .context("Invalid split")?
                    .retain(|v| *v == mid);
            }
            for name in ["views", "plans"] {
                profile[name]
                    .as_object_mut()
                    .context("Invalid plans")?
                    .retain(|k, _| *k == key);
            }
            state["pending"][&key] = json!("capture");
            checkpoint(&state_path, &mut state, "capture")?;
            let file = job.join("collection").join(format!("{key}.json"));
            ledger::replace(&file, &profile)?;
            let dest = match batch::execute(&file, Some(&wave), true) {
                Ok(path) => path,
                Err(e) => {
                    state["pending"][&key] = json!(e.to_string());
                    checkpoint(&state_path, &mut state, "capture held")?;
                    return Err(e);
                }
            };
            if dest.join("review-classes.json").exists() {
                let project = data::Project::open(&dest)?;
                if project.frames.iter().any(|f| !f.confirmed) {
                    state["pending"][&key] = json!("confirm in Annotate");
                    break "review";
                }
                let tmp = tempfile::tempdir_in(&wave)?;
                let verified = tmp.path().join("accepted");
                project.export(&verified)?;
                ledger::add_wave(job, &verified, &selected)?;
            } else {
                ledger::add_wave(job, &dest, &selected)?;
            }
            ledger::replace(&job.join("active-classes.json"), &json!(selected))?;
            done.push(mid);
            state["done"] = json!(done);
            state["pending"].as_object_mut().unwrap().remove(&key);
            waves += 1;
            checkpoint(&state_path, &mut state, "wave committed")?;
        };
        checkpoint(&state_path, &mut state, reason)?;
        Ok(state)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn sparse_candidates_and_duplicates() {
        let row =
            json!({"match_mode":1,"game_mode":1,"duration_s":600,"start_time":10,"match_id":12});
        let mut late = row.clone();
        late["start_time"] = json!(11);
        let mut invalid = row.clone();
        invalid["match_id"] = json!(0);
        assert_eq!(
            candidates(&[late, row.clone(), invalid, row], 1510, 2),
            vec![12]
        );
        assert!(similar(&[100, 99], &[101, 98]));
        assert!(!similar(&[1, 2], &[20, 40]));
    }
}
