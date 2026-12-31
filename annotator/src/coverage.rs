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
    /// Cap attempts per bounded run (default one) or per continuous collection.
    #[arg(long)]
    pub max_matches: Option<usize>,
    #[arg(long, default_value_t = 0)]
    pub max_downloads: usize,
    #[arg(long, default_value_t = 0)]
    pub discover: usize,
    #[arg(long, default_value_t = 10)]
    pub interval_seconds: u64,
    /// Wait through cooldowns and poll for new IDs until a budget or goal is reached.
    #[arg(long)]
    pub continuous: bool,
    /// Keep looking for new public replays, even after empty pages. The disk limits still apply.
    #[arg(long, requires = "continuous", conflicts_with_all = ["max_pages", "max_downloads"])]
    pub until_covered: bool,
    /// Maximum continuous discovery requests per collection, including throttled responses.
    #[arg(long, default_value_t = 8)]
    pub max_pages: usize,
}

fn similar(a: &[u8], b: &[u8]) -> bool {
    a.iter()
        .zip(b)
        .map(|(x, y)| x.abs_diff(*y) as usize)
        .sum::<usize>()
        <= a.len() * 3
}
fn collection_state(folder: &Path) -> Result<Option<Value>> {
    let file = folder.join("collection.json");
    if file.try_exists()? {
        return read(&file).map(Some);
    }
    if !folder.join("revision.json").try_exists()? {
        return Ok(None);
    }
    let path = folder.canonicalize()?;
    if let Some(versions) = path.parent().filter(|v| v.ends_with("revisions"))
        && let Some(job) = versions.parent()
        && ledger::active(job).as_ref() == Some(&path)
        && job.join("collection.json").try_exists()?
    {
        return read(&job.join("collection.json")).map(Some);
    }
    Ok(None)
}

pub fn has_pending(folder: &Path) -> Result<bool> {
    match collection_state(folder)? {
        Some(state) => review_pending(&state),
        None => Ok(false),
    }
}

pub fn review_folders(job: &Path) -> Result<Vec<PathBuf>> {
    let file = job.join("collection.json");
    if !file.try_exists()? {
        return Ok(vec![]);
    }
    let ids = pending_ids(&read(&file)?)?;
    ids.into_iter().map(|mid| review_folder(job, mid)).collect()
}

fn pending_ids(state: &Value) -> Result<BTreeSet<u32>> {
    let mut ids = BTreeSet::new();
    for (key, reason) in state["pending"]
        .as_object()
        .context("Missing pending queue")?
    {
        if reason == "confirm in Annotate" {
            let mid = key.parse::<u32>()?;
            ensure!(
                mid > 0 && mid.to_string() == *key,
                "Invalid pending recording ID"
            );
            ids.insert(mid);
        }
    }
    Ok(ids)
}

fn review_folder(job: &Path, mid: u32) -> Result<PathBuf> {
    let dir = job.join("waves").join(mid.to_string()).join("for-review");
    ensure!(
        dir.join("review-classes.json").is_file(),
        "Missing pending recording {mid}"
    );
    Ok(dir)
}

fn review_pending(state: &Value) -> Result<bool> {
    Ok(state["pending"]
        .as_object()
        .context("Missing pending queue")?
        .values()
        .any(|v| v == "confirm in Annotate" || v == "capture")
        || state["reason"] == "manual classes require review")
}

pub fn report(job: &Path, selection: Option<&[String]>, goals: &Goals) -> Result<Value> {
    ensure!(
        goals.positives > 0 && goals.instances > 0,
        "Both goals must be positive"
    );
    let root = data::dataset(job);
    let found = root.join("classes.json").try_exists()?;
    // The standalone coverage command also reports holds outside the last
    // published revision. The scheduler must be able to reopen those waves.
    let pending = if selection.is_none()
        && let Some(state) = collection_state(job)?
    {
        let review = review_pending(&state)?;
        Some((
            review,
            state["coverage"]["classes"]
                .as_array()
                .context("Missing coverage")?
                .iter()
                .map(|r| {
                    r["key"]
                        .as_str()
                        .map(str::to_owned)
                        .context("Missing target")
                })
                .collect::<Result<Vec<_>>>()?,
        ))
    } else {
        None
    };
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
            if project.frames.iter().any(data::Frame::pending) {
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
            let measured = (automatic || root.join("revision.json").is_file())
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
            if boxes.is_empty() {
                continue;
            }
            let id = r["id"].as_str().context("Missing ID")?;
            let image = image::open(root.join("images/train").join(format!("{id}.png")))?;
            // PNG metadata and color type do not make a new positive.
            if !seen.insert((
                image.width(),
                image.height(),
                data::hash(image.to_rgb8().as_raw()),
            )) {
                continue;
            }
            let thumb = image.thumbnail_exact(16, 16).to_rgb8().into_raw();
            let group = if r["match"].is_null() {
                &r["group"]
            } else {
                &r["match"]
            };
            let prior = samples
                .entry(
                    group
                        .as_str()
                        .map(str::to_owned)
                        .unwrap_or_else(|| group.to_string()),
                )
                .or_default();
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
            (selection.is_some() || pending.is_some()) && !job.join("active.json").try_exists()?,
            "No verified dataset"
        );
    }
    if let Some(selected) = selection {
        keys = selected.to_vec();
    } else if let Some((review, targets)) = pending.filter(|(review, _)| *review || !found) {
        held |= review;
        keys = targets;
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
    match recent(limit)? {
        Reply::Ready(rows) => Ok(rows),
        Reply::Busy(delay) => anyhow::bail!("Discovery busy. Retry in {delay}s"),
    }
}

enum Reply<T> {
    Ready(T),
    Busy(u64),
}

fn recent(limit: usize) -> Result<Reply<Vec<(u32, u64)>>> {
    ensure!((1..=100).contains(&limit), "Choose 1 to 100 matches");
    let response = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(25))
        .redirect(reqwest::redirect::Policy::none())
        .build()?
        .get("https://api.deadlock-api.com/v1/matches/recently-fetched")
        .header("User-Agent", "ReplayLab/0.1 (offline replay research)")
        .send()?;
    if matches!(response.status().as_u16(), 429 | 503 | 504) {
        let delay = response
            .headers()
            .get("retry-after")
            .and_then(|v| v.to_str().ok()?.parse::<u64>().ok())
            .unwrap_or(600);
        return Ok(Reply::Busy(delay.max(1)));
    }
    let response = response.error_for_status()?;
    let rows: Vec<Value> = serde_json::from_reader(response.take(16 * 1024 * 1024))?;
    Ok(Reply::Ready(
        candidates(&rows, now()?, limit)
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
            .collect(),
    ))
}
fn checkpoint(path: &Path, state: &mut Value, reason: &str) -> Result<()> {
    state["reason"] = json!(reason);
    ledger::replace(path, state)
}
// Production and synthetic runs share the scheduler, checkpoints and evidence checks.
trait Runtime {
    fn client(&self, home: &Path, build: &str) -> Result<u32>;
    fn time(&self) -> Result<u64>;
    fn wait(&mut self) -> Result<()>;
    fn discover(&mut self) -> Result<Reply<Vec<u32>>>;
    fn fetch(&mut self, home: &Path, build: &str, mid: u32, budget: u64) -> Result<Reply<()>>;
    fn render(&mut self, file: &Path, wave: &Path, needs: &batch::Deficits) -> Result<PathBuf>;
}
struct Offline;
fn cooldown(home: &Path) -> Result<u64> {
    let path = home.join("library/retry.json");
    if path.try_exists()? {
        Ok(serde_json::from_value(read(&path)?)?)
    } else {
        Ok(0)
    }
}
impl Runtime for Offline {
    fn client(&self, home: &Path, build: &str) -> Result<u32> {
        let (_, source) = crate::archive::doctor(home, build)?;
        let client: u32 = serde_json::from_value(source["client"].clone())?;
        ensure!(
            profiles()?
                .iter()
                .any(|&(b, v)| source["build"] == b && u64::from(client) == v),
            "Unsupported renderer profile"
        );
        Ok(client)
    }

    fn time(&self) -> Result<u64> {
        now()
    }
    fn wait(&mut self) -> Result<()> {
        std::thread::sleep(Duration::from_secs(1));
        Ok(())
    }
    fn discover(&mut self) -> Result<Reply<Vec<u32>>> {
        Ok(match recent(100)? {
            Reply::Ready(rows) => Reply::Ready(rows.into_iter().map(|(id, _)| id).collect()),
            Reply::Busy(delay) => Reply::Busy(delay),
        })
    }
    fn fetch(&mut self, home: &Path, build: &str, mid: u32, budget: u64) -> Result<Reply<()>> {
        let status = native(home, build)?
            .args([
                "fetch",
                "--ids",
                &mid.to_string(),
                "--npcs",
                "--count",
                "1",
                "--max-lookups",
                "1",
                "--budget-gib",
                &budget.to_string(),
            ])
            .stdout(std::process::Stdio::null())
            .status()?;
        if !status.success() {
            let until = cooldown(home)?;
            if until > 0 && until >= now()? {
                return Ok(Reply::Busy(until.saturating_sub(now()?).max(1)));
            }
            anyhow::bail!("Native fetch failed for match {mid}");
        }
        Ok(Reply::Ready(()))
    }
    fn render(&mut self, file: &Path, wave: &Path, needs: &batch::Deficits) -> Result<PathBuf> {
        batch::execute_with_targets(file, Some(wave), true, needs)
    }
}

fn training_needs(stats: &Value) -> Result<batch::Deficits> {
    let measured: BTreeSet<String> =
        serde_json::from_value(crate::targets::contract()["measured"].clone())?;
    let mut out = batch::Deficits::new();
    for row in stats["classes"]
        .as_array()
        .context("Missing coverage rows")?
    {
        let key = row["key"].as_str().context("Missing coverage class")?;
        let missing = row["positive_deficit"]
            .as_u64()
            .context("Missing image deficit")?
            .saturating_add(
                row["instance_deficit"]
                    .as_u64()
                    .context("Missing instance deficit")?,
            );
        if missing > 0 && measured.contains(key) {
            out.insert(key.to_owned(), missing);
        }
    }
    Ok(out)
}

fn split(config: &Value, discovered: bool, id: u32) -> Result<&'static str> {
    let in_list = |key: &str| -> Result<bool> {
        Ok(config[key]
            .as_array()
            .context("Invalid holdouts")?
            .contains(&json!(id)))
    };
    let (val, test) = (in_list("validation")?, in_list("test")?);
    ensure!(!(val && test), "Overlapping holdouts");
    Ok(if val {
        "val"
    } else if test {
        "test"
    } else if discovered {
        // Stable across pages and independent of whether earlier matches were usable.
        match id % 10 {
            8 => "val",
            9 => "test",
            _ => "train",
        }
    } else {
        "train"
    })
}

impl Collect {
    pub fn run(&self) -> Result<Value> {
        self.run_with(&home()?, &mut Offline)
    }
    fn run_with(&self, home: &Path, rt: &mut impl Runtime) -> Result<Value> {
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

        let mut ids: Vec<u32> = serde_json::from_value(config["matches"].clone())?;
        let mut library = local(home)?;
        let remote = config["download"] == true;
        if self.until_covered {
            ensure!(
                self.continuous && remote && self.discover > 0,
                "--until-covered needs --continuous, --discover and a profile with download enabled"
            );
        }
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
            self.max_matches != Some(0)
                && self.interval_seconds > 0
                && self.discover <= 100
                && self.max_pages > 0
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
        for field in ["budget_gib", "reserve_gib"] {
            state["config"][field] = fixed[field].clone();
        }
        ensure!(state["config"] == fixed, "Collection settings changed");
        let mut done: Vec<u32> = serde_json::from_value(state["done"].clone())?;
        let mut attempted: Vec<u32> = serde_json::from_value(state["downloads"].clone())?;
        let mut pool: Vec<u32> = serde_json::from_value(state["discovered"].clone())?;
        let mut scan_local = ids.is_empty() && (self.discover == 0 || self.until_covered);
        let mut incompatible = BTreeSet::new();
        let mut waves = 0;
        let mut pages: usize = if self.continuous {
            serde_json::from_value(state.get("pages").cloned().unwrap_or(json!(0)))?
        } else {
            0
        };
        let mut held: BTreeSet<u32> =
            serde_json::from_value(state.get("held").cloned().unwrap_or(json!([])))?;
        let mut stale = 0;
        let mut skipped: BTreeSet<u32> =
            serde_json::from_value(state.get("unavailable").cloned().unwrap_or(json!([])))?;
        skipped.retain(|mid| !library.iter().any(|r| r.match_id == *mid));
        if state["splits"].is_null() {
            state["splits"] = json!({});
        }
        ensure!(
            state["splits"].is_object() && state["pending"].is_object(),
            "Invalid collection checkpoint"
        );
        // A killed worker already spent the attempt. Only the native atomic library
        // publication counts as a download. Requeue a missing file within the budget.
        if let Some(mid) = state["fetching"].as_u64() {
            state["pending"][mid.to_string()] = json!("interrupted download");
            state["fetching"] = Value::Null;
        }
        let clients: BTreeMap<u32, u32> = state
            .get("capture_clients")
            .map(|v| serde_json::from_value(v.clone()))
            .transpose()?
            .unwrap_or_default();
        let pending = state["pending"].as_object().unwrap();
        let single = pending.values().filter(|v| *v == "capture").count() == 1;
        let mut resumed = BTreeMap::new();
        let mut dropped = Vec::new();
        for (key, reason) in pending {
            let mid = key.parse::<u32>()?;
            let old_failure = !state["splits"][key].is_null()
                && reason != "confirm in Annotate"
                && !held.contains(&mid);
            if reason != "capture" && !old_failure {
                continue;
            }
            let recording = library.iter().find(|r| r.match_id == mid);
            let queued =
                ids.contains(&mid) || pool.contains(&mid) || (scan_local && recording.is_some());
            if !queued {
                dropped.push(mid);
                continue;
            }
            let recording =
                recording.with_context(|| format!("Restore recording {mid} to finish capture"))?;
            let client = if let Some(&client) = clients.get(&mid) {
                client
            } else {
                let inputs = job.join("waves").join(key).join("work/inputs.json");
                if inputs.try_exists()? {
                    serde_json::from_value(read(&inputs)?["source"]["client"].clone())?
                } else if reason == "capture"
                    && !state["capture_client"].is_null()
                    && (state["capture_error"]["match"] == mid
                        || (single && state["capture_error"].is_null()))
                {
                    serde_json::from_value(state["capture_client"].clone())?
                } else {
                    recording.client
                }
            };
            ensure!(
                recording.client == client && rt.client(home, &build)? == client,
                "Recording {mid} needs its original client {client} to finish capture"
            );
            resumed.insert(mid, client);
        }
        state.as_object_mut().unwrap().remove("capture_client");
        for mid in dropped {
            state["pending"]
                .as_object_mut()
                .unwrap()
                .remove(&mid.to_string());
            if state["capture_error"]["match"] == mid {
                state.as_object_mut().unwrap().remove("capture_error");
            }
        }
        for mid in resumed.keys() {
            state["pending"][mid.to_string()] = json!("capture");
        }
        state["capture_clients"] = json!(resumed);
        let manual = selected
            .iter()
            .filter(|k| crate::targets::manual(k))
            .collect::<Vec<_>>();
        state["manual_only"] = json!(manual);
        let existing = data::dataset(job);
        let current = if existing.join("classes.json").is_file() {
            ledger::keys(&existing)?
        } else {
            Vec::new()
        };
        let mut reserved = ledger::reservations(&current, &state)?;
        ledger::append(&mut reserved, selected.clone());
        state["class_ids"] = json!(reserved);
        ensure!(ids.iter().all(|id| *id > 0), "Invalid match ID");
        let mut waiting = pending_ids(&state)?;
        let mut checked = BTreeMap::new();
        let mut stats = report(job, Some(&selected), &self.goals)?;
        if !current.is_empty() {
            ledger::replace(&job.join("active-classes.json"), &json!(selected))?;
        }
        state["coverage"] = stats.clone();
        let reason = loop {
            let committed = done.len();
            for mid in waiting.clone() {
                let root = review_folder(job, mid)?;
                let wave = root.parent().context("Missing recording")?;
                ensure!(!done.contains(&mid), "Already committed recording {mid}");
                let decision = root.join("replaylab-review.json");
                if !decision.try_exists()? {
                    continue;
                }
                let digest = sha(&decision)?;
                if checked.get(&mid) == Some(&digest) {
                    continue;
                }
                let tmp = tempfile::tempdir_in(wave)?;
                let verified = tmp.path().join("accepted");
                let result = data::Project::collect_wave(&root, &verified)?;
                if result == data::Decision::Pending {
                    checked.insert(mid, digest);
                    continue;
                }
                ensure!(
                    sha(&decision)? == digest,
                    "Review changed during publication. Resume to retry."
                );
                if result == data::Decision::Excluded {
                    held.insert(mid);
                    state["held"] = json!(held);
                } else {
                    ledger::add_wave(job, &verified, &reserved)?;
                    ledger::replace(&job.join("active-classes.json"), &json!(selected))?;
                    done.push(mid);
                }
                waiting.remove(&mid);
                state["done"] = json!(done);
                state["pending"]
                    .as_object_mut()
                    .unwrap()
                    .remove(&mid.to_string());
                checkpoint(&state_path, &mut state, "review committed")?;
            }
            if committed != done.len() {
                stats = report(job, Some(&selected), &self.goals)?;
                state["coverage"] = stats.clone();
            }
            if stats["review_required"] == true || (!waiting.is_empty() && !self.continuous) {
                break "review";
            }
            if manual.len() == selected.len()
                && !manual
                    .iter()
                    .any(|k| k.starts_with("net_") || k.as_str() == "soul_expired")
            {
                break "manual classes require review";
            }
            let publishing = state["pending"]
                .as_object()
                .unwrap()
                .values()
                .any(|r| r == "capture");
            if !publishing && stats["complete"] == true {
                break if waiting.is_empty() {
                    crate::mask_check::verify_retained(&data::dataset(job))?;
                    "complete"
                } else {
                    "review"
                };
            }
            let used = if self.continuous {
                done.len() + held.len() + waiting.len()
            } else {
                waves
            };
            if used
                >= self
                    .max_matches
                    .unwrap_or(if self.continuous { usize::MAX } else { 1 })
            {
                break "wave limit";
            }
            if fs2::available_space(job)? <= reserve || fs2::available_space(home)? <= reserve {
                break "disk reserve";
            }
            if job.join("pause.request").try_exists()? {
                break "paused";
            }
            if scan_local && !library.is_empty() {
                let client = rt.client(home, &build)?;
                for replay in &library {
                    if replay.client == client {
                        if !pool.contains(&replay.match_id) {
                            ids.push(replay.match_id);
                        }
                    } else {
                        incompatible.insert(replay.match_id);
                    }
                }
                state["incompatible_local"] = json!(incompatible);
            }
            scan_local = false;
            let mut queue = ids
                .iter()
                .chain(&pool)
                .copied()
                .filter(|id| {
                    !done.contains(id)
                        && !incompatible.contains(id)
                        && !skipped.contains(id)
                        && !held.contains(id)
                        && !waiting.contains(id)
                })
                .collect::<Vec<_>>();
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
            let next = queue.first().copied();
            let missing = next.is_none_or(|mid| !library.iter().any(|r| r.match_id == mid));
            if missing {
                if next.is_none()
                    && (self.discover == 0
                        || (!self.until_covered
                            && (pages >= if self.continuous { self.max_pages } else { 1 }
                                || stale >= 2)))
                {
                    break "exhausted";
                }
                if let Some(mid) = next {
                    state["pending"]
                        .as_object_mut()
                        .unwrap()
                        .entry(mid.to_string())
                        .or_insert(json!("missing recording"));
                    if !self.continuous && attempted.contains(&mid) {
                        break "verify pending download";
                    }
                }
                if !remote
                    || (!self.until_covered
                        && (next.is_some() || self.continuous)
                        && attempted.len() >= self.max_downloads)
                {
                    break "download limit";
                }
                let last = state["last_request"]
                    .as_u64()
                    .context("Invalid request checkpoint")?;
                let deadline = if last == 0 && state.get("next_request").is_none() {
                    0
                } else {
                    last.saturating_add(self.interval_seconds)
                }
                .max(state["next_request"].as_u64().unwrap_or(0))
                .max(cooldown(home)?);
                if rt.time()? < deadline {
                    state["next_request"] = json!(deadline);
                    checkpoint(&state_path, &mut state, "rate limit")?;
                    if !self.continuous {
                        break "rate limit";
                    }
                    while rt.time()? < deadline && !job.join("pause.request").try_exists()? {
                        rt.wait()?;
                    }
                    continue;
                }
                state["last_request"] = json!(rt.time()?);
                state["next_request"] = json!(rt.time()?.saturating_add(self.interval_seconds));
                let busy = if let Some(mid) = next {
                    // Native staging needs room for a 2 GiB replay plus index overhead.
                    if fs2::available_space(home)? <= reserve.saturating_add(2304 << 20) {
                        break "disk reserve";
                    }
                    let occupied = library
                        .iter()
                        .fold(0u64, |sum, r| sum.saturating_add(r.bytes));
                    if occupied.saturating_add(2304 << 20) > (budget << 30) {
                        break "replay storage budget";
                    }
                    attempted.push(mid);
                    state["downloads"] = json!(attempted);
                    state["fetching"] = json!(mid);
                    checkpoint(&state_path, &mut state, "download pending")?;
                    let reply = match rt.fetch(home, &build, mid, budget) {
                        Ok(r) => r,
                        Err(err) => {
                            state["pending"][mid.to_string()] = json!("download failed");
                            state["fetching"] = Value::Null;
                            checkpoint(&state_path, &mut state, "download failed")?;
                            return Err(err);
                        }
                    };
                    state["fetching"] = Value::Null;
                    library = local(home)?;
                    if library.iter().any(|r| r.match_id == mid) {
                        None
                    } else if let Reply::Busy(delay) = reply {
                        state["pending"][mid.to_string()] = json!("service busy");
                        Some(delay)
                    } else {
                        let note = home.join(format!("library/skipped/{mid}.json"));
                        let reason = if note.try_exists()? {
                            read(&note)?["state"]
                                .as_str()
                                .unwrap_or("unavailable")
                                .to_owned()
                        } else {
                            "unavailable".into()
                        };
                        state["pending"][mid.to_string()] = json!(reason);
                        skipped.insert(mid);
                        state["unavailable"] = json!(skipped);
                        None
                    }
                } else {
                    pages += 1;
                    if self.continuous {
                        state["pages"] = json!(pages);
                    }
                    checkpoint(&state_path, &mut state, "discovery pending")?;
                    match rt.discover()? {
                        Reply::Busy(delay) => Some(delay),
                        Reply::Ready(rows) => {
                            let start = pool.len();
                            for id in rows {
                                if id > 0
                                    && !incompatible.contains(&id)
                                    && !ids.contains(&id)
                                    && !pool.contains(&id)
                                    && !done.contains(&id)
                                {
                                    pool.push(id);
                                    if pool.len() - start == self.discover {
                                        break;
                                    }
                                }
                            }
                            stale = if start == pool.len() { stale + 1 } else { 0 };
                            state["discovered"] = json!(pool);
                            (self.until_covered && stale >= 2).then_some(300)
                        }
                    }
                };
                if let Some(delay) = busy {
                    state["next_request"] = json!(
                        rt.time()?
                            .saturating_add(delay)
                            .max(state["next_request"].as_u64().unwrap())
                    );
                }
                checkpoint(&state_path, &mut state, "queue updated")?;
                continue;
            }
            let mid = next.context("Missing queued match")?;
            ensure!(mid > 0, "Invalid match ID");
            let key = mid.to_string();
            let wave = job.join("waves").join(&key);
            let mut profile = config.clone();
            profile["matches"] = json!([mid]);
            let assigned = if state["splits"][&key].is_null() {
                let name = split(&config, self.continuous && !wave.exists(), mid)?;
                state["splits"][&key] = json!(name);
                name
            } else {
                state["splits"][&key]
                    .as_str()
                    .context("Invalid saved split")?
            };
            ensure!(
                matches!(assigned, "train" | "val" | "test"),
                "Invalid saved split"
            );
            profile["test"] = if assigned == "test" {
                json!([mid])
            } else {
                json!([])
            };
            profile["validation"] = if assigned == "val" {
                json!([mid])
            } else {
                json!([])
            };
            for name in ["views", "plans"] {
                profile[name]
                    .as_object_mut()
                    .context("Invalid plans")?
                    .retain(|k, _| *k == key);
            }
            let needs =
                if self.continuous && assigned == "train" && profile["views"][&key].is_null() {
                    training_needs(&stats)?
                } else {
                    batch::Deficits::new()
                };
            let recording = library
                .iter()
                .find(|r| r.match_id == mid)
                .context("Missing recording")?;
            state["capture_clients"][&key] = json!(recording.client);
            state.as_object_mut().unwrap().remove("capture_error");
            state["pending"][&key] = json!("capture");
            checkpoint(&state_path, &mut state, "capture")?;
            let file = job.join("collection").join(format!("{key}.json"));
            ledger::replace(&file, &profile)?;
            let dest = match rt.render(&file, &wave, &needs) {
                Ok(path) => path,
                Err(e) if self.continuous && e.is::<crate::dataset::NoEligibleFrames>() => {
                    held.insert(mid);
                    state["held"] = json!(held);
                    state["capture_clients"]
                        .as_object_mut()
                        .unwrap()
                        .remove(&key);
                    state["pending"][&key] = json!(e.to_string());
                    checkpoint(&state_path, &mut state, "no eligible frames")?;
                    continue;
                }
                Err(e) => {
                    state["capture_error"] = json!({"match":mid,"message":e.to_string()});
                    checkpoint(&state_path, &mut state, "capture held")?;
                    return Err(e);
                }
            };
            state["capture_clients"]
                .as_object_mut()
                .unwrap()
                .remove(&key);
            if dest.join("review-classes.json").exists() {
                let tmp = tempfile::tempdir_in(&wave)?;
                let verified = tmp.path().join("accepted");
                match data::Project::collect_wave(&dest, &verified)? {
                    data::Decision::Pending => {
                        state["pending"][&key] = json!("confirm in Annotate");
                        waiting.insert(mid);
                        checkpoint(&state_path, &mut state, "review")?;
                        continue;
                    }
                    data::Decision::Excluded => {
                        held.insert(mid);
                        state["held"] = json!(held);
                        state["pending"].as_object_mut().unwrap().remove(&key);
                        checkpoint(&state_path, &mut state, "recording excluded")?;
                        continue;
                    }
                    data::Decision::Confirmed => {
                        ledger::add_wave(job, &verified, &reserved)?;
                    }
                }
            } else {
                ledger::add_wave(job, &dest, &reserved)?;
            }
            ledger::replace(&job.join("active-classes.json"), &json!(selected))?;
            done.push(mid);
            state["done"] = json!(done);
            state["pending"].as_object_mut().unwrap().remove(&key);
            waves += 1;
            stats = report(job, Some(&selected), &self.goals)?;
            state["coverage"] = stats.clone();
            checkpoint(&state_path, &mut state, "wave committed")?;
        };
        if matches!(reason, "review" | "manual classes require review")
            || state["pending"]
                .as_object()
                .unwrap()
                .values()
                .any(|v| v == "confirm in Annotate")
        {
            state["coverage"]["review_required"] = json!(true);
            state["coverage"]["complete"] = json!(false);
        }
        let reason = if !waiting.is_empty()
            && matches!(reason, "wave limit" | "download limit" | "exhausted")
        {
            state["collection_limit"] = json!(reason);
            "review"
        } else {
            state.as_object_mut().unwrap().remove("collection_limit");
            reason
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
        late["match_id"] = json!(13);
        assert!(candidates(std::slice::from_ref(&late), 1510, 2).is_empty());
        assert_eq!(candidates(std::slice::from_ref(&late), 1511, 2), vec![13]);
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

#[cfg(test)]
mod scheduler {
    use super::*;
    use std::collections::VecDeque;
    #[derive(Default)]
    struct Fake {
        targets: Vec<(u32, batch::Deficits)>,
        time: u64,
        pages: VecDeque<Reply<Vec<u32>>>,
        replies: VecDeque<Reply<bool>>,
        requests: Vec<(u64, u32)>,
        pause: Option<PathBuf>,
        crash: bool,
        fail_render: bool,
        client_override: Option<u32>,
        approve: Option<PathBuf>,
    }
    fn recorded_actor(wave: &Path, mid: u32, keys: &Value, img: &Path) -> Result<Value> {
        use flate2::{Compression, write::ZlibEncoder};
        use std::io::Write;
        let work = wave.join("work");
        let batch = work.join(format!("{mid}-00000"));
        let view = batch.join(format!("{mid}/view-000000"));
        let review = view.join("review");
        let cap = view.join("capture");
        let depth = cap.join("depth");
        fs::create_dir_all(&review)?;
        fs::create_dir_all(&depth)?;
        save(
            &work.join(format!("cameras-{mid}.json")),
            &json!({"ids":[0],"render_classes":keys}),
        )?;
        save(
            &batch.join("batch.json"),
            &json!({"client":{"views":[0],"render_classes":keys}}),
        )?;

        let color = image::Rgb([mid as u8, 1, 2]);
        image::RgbImage::from_pixel(1280, 720, color).save(cap.join("frame.png"))?;
        image::RgbImage::from_fn(320, 320, |_, y| {
            if (70..250).contains(&y) {
                color
            } else {
                image::Rgb([114; 3])
            }
        })
        .save(img)?;
        let mut ids = crate::client_depth::Mask::new(1280, 720);
        let mut bytes = vec![0u8; 1280 * 720 * 4];
        for y in 40..680 {
            for x in 320..960 {
                ids.put_pixel(x, y, image::Luma([1]));
                bytes[((y * 1280 + x) * 4) as usize] = 15;
            }
        }
        ids.save(review.join("ids.png"))?;
        let blank = vec![0u8; bytes.len()];
        let encode = |raw: &[u8]| -> Result<_> {
            let mut z = ZlibEncoder::new(vec![], Compression::fast());
            z.write_all(raw)?;
            Ok((z.finish()?, data::hash(raw)))
        };
        let images = [encode(&blank)?, encode(&bytes)?];
        let mut passes = vec![];
        for (i, hidden) in [false, true, true, false, true, false]
            .into_iter()
            .enumerate()
        {
            let encoded = &images[usize::from(i == 0 || hidden)].0;
            fs::write(depth.join(format!("{i}.z")), encoded)?;
            let removed = if hidden { vec![1] } else { vec![] };
            passes.push(
                json!({"step":72+8*i,"removed":removed,"z_sha256":data::hash(encoded),
                "d24s8_sha256":images[usize::from(!hidden)].1}),
            );
        }
        save(
            &cap.join("visibility.json"),
            &json!({"schema":8, "passes":passes,
            "actors":[{"entity":1,"hero":1,"drawable":true}], "color_patches":[],
            "selection":{"classes":keys,"excluded":[]}}),
        )?;
        let camera = json!([20.0, 40.0, 5.0, 0.0, 0.0, 0.0, 106.0]);
        let recording = data::hash(&mid.to_le_bytes());
        let png = sha(&cap.join("frame.png"))?;
        save(
            &cap.join("frame.json"),
            &json!({"source":{"match":mid,"tick":16,"view":0,
            "engine_tick":216,"recording":recording,"pose":[20.0,40.0,5.0,0.0,0.0,0.0]},
            "frame":{"camera":camera,"session_camera":camera,"observer_mode":4,
                "tick":16,"engine_tick":216,"clocks":[216,216,216,216]},
            "png_sha256":png,"visibility_sha256":sha(&cap.join("visibility.json"))?,
            "endpoint_checks":230}),
        )?;
        let mask = sha(&review.join("ids.png"))?;
        let objects = json!([{"id":1,"class":"hero_1","pixels":409600,"bbox":[320,40,960,680]}]);
        save(
            &review.join("client.json"),
            &json!({"mask":mask,"views":[sha(img)?,""],
            "study":{"source":[1280,720],"recording":recording,"tick":16,"camera":camera,
            "group":format!("match-{mid}"), "color_patches":[],"exclusions":[],
            "capture":{"sha256":sha(&cap.join("frame.json"))?},"image":png,"objects":objects}}),
        )?;
        Ok(
            json!({"mask":mask,"recording":recording,"camera":camera,"objects":objects,
            "review":sha(&review.join("client.json"))?,"patches":[]}),
        )
    }

    impl Runtime for Fake {
        fn client(&self, _: &Path, _: &str) -> Result<u32> {
            Ok(self.client_override.unwrap_or(6965))
        }

        fn time(&self) -> Result<u64> {
            Ok(self.time)
        }
        fn wait(&mut self) -> Result<()> {
            self.time += 1;
            if let Some(folder) = &self.approve
                && folder.join("review-classes.json").exists()
            {
                let mut project = data::Project::open(folder)?;
                project.frames[0].boxes.push(data::Label {
                    key: "net_ccitadel_priest_slidetrap".into(),
                    bbox: [4, 7, 30, 39],
                    source: "manual".into(),
                    original_xywh: None,
                });
                project.frames[0].confirmed = true;
                project.save()?;
                self.approve = None;
            }
            if let Some(p) = self.pause.take() {
                fs::write(p, "")?;
            }
            Ok(())
        }
        fn discover(&mut self) -> Result<Reply<Vec<u32>>> {
            self.requests.push((self.time, 0));
            Ok(self.pages.pop_front().expect("unexpected discovery"))
        }
        fn fetch(&mut self, home: &Path, _: &str, mid: u32, budget: u64) -> Result<Reply<()>> {
            assert_eq!(budget, 48);
            self.requests.push((self.time, mid));
            match self.replies.pop_front().expect("unexpected fetch") {
                Reply::Busy(delay) => return Ok(Reply::Busy(delay)),
                Reply::Ready(false) => return Ok(Reply::Ready(())),
                Reply::Ready(true) => {}
            }
            let dir = home.join("library").join(mid.to_string());
            fs::create_dir_all(&dir)?;
            let demo = dir.join(format!("{mid}.dem"));
            let body = b"\x0a\x08PBDEMS2\0\x32\x15citadel_v6965/citadel";
            let bytes = [
                b"PBDEMS2\0".as_slice(),
                &[0; 8],
                &[1, 0, body.len() as u8],
                body,
                &[mid as u8],
            ]
            .concat();
            fs::write(&demo, &bytes)?;
            save(
                &dir.join("verified.json"),
                &json!({"match_id":mid,"client":6965,"sha256":sha(&demo)?,"bytes":bytes.len()}),
            )?;
            if self.crash {
                panic!("crash after atomic publication")
            }
            Ok(Reply::Ready(()))
        }
        fn render(&mut self, file: &Path, wave: &Path, needs: &batch::Deficits) -> Result<PathBuf> {
            let config = read(file)?;
            let mid = config["matches"][0].as_u64().unwrap() as u32;
            let split = split(&config, false, mid)?;
            self.targets.push((mid, needs.clone()));
            ensure!(!self.fail_render, "renderer failed");
            let manual = config["classes"].as_array().unwrap().len() > 1;
            let dir = wave.join(if manual { "for-review" } else { "dataset" });
            if dir.is_dir() {
                return Ok(dir);
            }
            let id = format!("m{mid}-t16-v0");
            let img = dir.join(format!("images/{split}/{id}.png"));
            let txt = dir.join(format!("labels/{split}/{id}.txt"));
            for path in [&img, &txt] {
                fs::create_dir_all(path.parent().unwrap())?;
            }
            let capture = recorded_actor(wave, mid, &config["classes"], &img)?;
            fs::write(&txt, "0 0.500000000 0.500000000 0.500000000 0.500000000\n")?;
            let mut row = json!({"id":id,"match":mid,"tick":16,"view":0,"image":sha(&img)?,"labels":sha(&txt)?,"split":split});
            row.as_object_mut()
                .unwrap()
                .extend(capture.as_object().unwrap().clone());
            fs::write(dir.join("audit.jsonl"), format!("{row}\n"))?;
            let keys = vec!["hero_1".into()];
            save(&dir.join("classes.json"), &json!(keys))?;
            fs::write(
                dir.join("data.yaml"),
                data::source_yaml(&keys, &BTreeSet::from([split])),
            )?;
            let mut report = json!({"source":1,"size":320,"images":{(split):1},"boxes":{"hero_1":1},"render_classes":config["classes"]});
            if manual {
                save(&dir.join("review-classes.json"), &config["classes"])?;
                save(&dir.join("events.json"), &json!([]))?;
                report["proposals"] = json!(0);
                report["event_schema"] = json!(2);
                save(&wave.join("job.json"), &config)?;
            }
            save(&dir.join("report.json"), &report)?;
            Ok(dir)
        }
    }
    fn job(home: &Path) -> Result<Collect> {
        let profile = home.join("profile.json");
        save(
            &profile,
            &json!({"download":true,"classes":["hero_1"],"reserve_gib":1}),
        )?;
        Ok(Collect {
            profile,
            output: home.join("job"),
            goals: Goals {
                positives: 1,
                instances: 1,
            },
            max_matches: None,
            max_downloads: 6,
            discover: 3,
            interval_seconds: 5,
            continuous: true,
            until_covered: false,
            max_pages: 8,
        })
    }

    #[test]
    fn existing_compatible_replays_count_before_discovery_or_disk_limits() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let home = tmp.path();
        let mut c = job(home)?;
        c.until_covered = true;
        c.max_downloads = 0;
        let mut fake = Fake {
            pages: [Reply::Ready(vec![99, 41])].into(),
            replies: [Reply::Ready(true), Reply::Ready(true), Reply::Ready(true)].into(),
            ..Default::default()
        };
        for id in [99, 20] {
            fake.fetch(home, "installed", id, 48)?;
        }
        let prior = home.join("library/99");
        let demo = prior.join("99.dem");
        let mut bytes = fs::read(&demo)?;
        let n = bytes.windows(4).position(|w| w == b"6965").unwrap();
        bytes[n + 3] = b'2';
        fs::write(&demo, bytes)?;
        let info = prior.join("verified.json");
        let mut v = read(&info)?;
        v["client"] = json!(6962);
        v["sha256"] = json!(sha(&demo)?);
        ledger::replace(&info, &v)?;
        fake.requests.clear();
        for _ in 0..2 {
            let s = c.run_with(home, &mut fake)?;
            assert_eq!(s["reason"], "complete");
            assert_eq!(s["done"], json!([20]));
            assert_eq!(s["incompatible_local"], json!([99]));
            assert!(fake.requests.is_empty());
        }
        c.goals.instances = 2;
        let s = c.run_with(home, &mut fake)?;
        assert_eq!(s["reason"], "complete");
        assert_eq!(s["done"], json!([20, 41]));
        assert_eq!(fake.requests, [(0, 0), (5, 41)]);
        assert_eq!(s["splits"], json!({"20":"train","41":"train"}));
        assert_eq!(
            fake.targets,
            [
                (20, batch::Deficits::from([("hero_1".into(), 2)])),
                (41, batch::Deficits::from([("hero_1".into(), 1)])),
            ]
        );
        let queue = c.output.join("collection.json");
        let mut interrupted = read(&queue)?;
        interrupted["pending"]["99"] = json!("capture");
        ledger::replace(&queue, &interrupted)?;
        assert!(
            c.run_with(home, &mut fake)
                .unwrap_err()
                .to_string()
                .contains("original client")
        );
        assert_eq!(read(&queue)?, interrupted);
        assert_eq!(fake.requests, [(0, 0), (5, 41)]);

        c.output = home.join("offline");
        c.discover = 0;
        c.until_covered = false;
        let s = c.run_with(home, &mut fake)?;
        assert_eq!(s["reason"], "complete");
        assert_eq!(s["incompatible_local"], json!([99]));
        assert_eq!(fake.requests, [(0, 0), (5, 41)]);
        assert_eq!(sha(&demo)?, v["sha256"]);
        Ok(())
    }

    #[test]
    fn wait_through_stale_feed_and_resume_without_another_request() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let mut c = job(tmp.path())?;
        c.until_covered = true;
        c.max_downloads = 0;
        c.max_pages = 1;
        let mut fake = Fake {
            pages: [
                Reply::Ready(vec![]),
                Reply::Ready(vec![]),
                Reply::Ready(vec![10]),
            ]
            .into(),
            replies: [Reply::Ready(true)].into(),
            ..Default::default()
        };
        for _ in 0..2 {
            let s = c.run_with(tmp.path(), &mut fake)?;
            assert_eq!(s["reason"], "complete");
            assert_eq!(s["coverage"]["classes"][0]["positives"], 1);
        }
        assert_eq!(fake.requests, [(0, 0), (5, 0), (305, 0), (310, 10)]);
        c.discover = 0;
        assert!(c.run_with(tmp.path(), &mut fake).is_err());
        Ok(())
    }

    #[test]
    fn keep_collecting_without_counting_pending_state_reviews() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let mut c = job(tmp.path())?;
        c.max_matches = Some(2);
        let mut profile = read(&c.profile)?;
        profile["classes"] = json!(["hero_1", "net_ccitadel_priest_slidetrap"]);
        ledger::replace(&c.profile, &profile)?;
        let mut fake = Fake {
            pages: [Reply::Ready(vec![10, 11, 12])].into(),
            replies: [Reply::Ready(true), Reply::Ready(true)].into(),
            ..Default::default()
        };
        for _ in 0..2 {
            let s = c.run_with(tmp.path(), &mut fake)?;
            assert_eq!(s["reason"], "review");
            assert_eq!(s["done"], json!([]));
            assert_eq!(
                s["pending"],
                json!({"10":"confirm in Annotate","11":"confirm in Annotate"})
            );
            assert_eq!(s["coverage"]["review_required"], true);
            assert_eq!(s["coverage"]["classes"][0]["positives"], 0);
            assert!(!c.output.join("active.json").exists());
        }
        assert_eq!(fake.requests, [(0, 0), (5, 10), (10, 11)]);
        assert_eq!(
            review_folders(&c.output)?,
            [
                c.output.join("waves/10/for-review"),
                c.output.join("waves/11/for-review")
            ]
        );
        let folder = c.output.join("waves/10/for-review");
        let mut project = data::Project::open(&folder)?;
        project.frames[0].confirmed = true;
        project.save()?;
        let s = c.run_with(tmp.path(), &mut fake)?;
        assert_eq!(s["done"], json!([10]));
        assert_eq!(s["reason"], "review");
        assert_eq!(s["coverage"]["classes"][0]["positives"], 1);
        assert_eq!(s["coverage"]["classes"][1]["positives"], 0);
        assert_eq!(fake.requests.len(), 3);
        assert!(
            crate::platform::inspect(&c.output)
                .err()
                .unwrap()
                .to_string()
                .contains("pending")
        );
        let folder = c.output.join("waves/11/for-review");
        let revision = data::dataset(&c.output);
        assert!(has_pending(&revision)?);
        assert_eq!(report(&revision, None, &c.goals)?["review_required"], true);
        let blocked = tmp.path().join("pending-subset");
        assert!(crate::dataset::filter(&revision, &blocked, &["hero_1".into()], false).is_err());
        assert!(!blocked.exists());
        assert!(
            crate::platform::inspect(&revision)
                .err()
                .unwrap()
                .to_string()
                .contains("pending")
        );
        let mut project = data::Project::open(&folder)?;
        project.frames[0].boxes.push(data::Label {
            key: "net_ccitadel_priest_slidetrap".into(),
            bbox: [4, 7, 30, 39],
            source: "manual".into(),
            original_xywh: None,
        });
        project.frames[0].confirmed = true;
        project.save()?;
        profile["classes"] = json!(["net_ccitadel_priest_slidetrap", "hero_1"]);
        ledger::replace(&c.profile, &profile)?;
        let s = c.run_with(tmp.path(), &mut fake)?;
        assert_eq!(s["done"], json!([10, 11]));
        assert_eq!(s["reason"], "complete");
        assert_eq!(s["coverage"]["classes"][0]["positives"], 1);
        assert_eq!(s["coverage"]["classes"][1]["positives"], 2);
        assert_eq!(fake.requests.len(), 3);
        let active = data::dataset(&c.output);
        assert!(review_folders(&c.output)?.is_empty());
        assert_eq!(
            ledger::keys(&active)?,
            ["hero_1", "net_ccitadel_priest_slidetrap"]
        );
        assert_eq!(
            fs::read_to_string(active.join("audit.jsonl"))?
                .lines()
                .count(),
            2
        );
        let s = c.run_with(tmp.path(), &mut fake)?;
        assert_eq!(s["reason"], "complete");
        assert_eq!(active, data::dataset(&c.output));
        Ok(())
    }

    #[test]
    fn excluding_a_whole_recording_clears_the_review_without_counting_a_negative() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let mut c = job(tmp.path())?;
        c.max_matches = Some(1);
        let mut profile = read(&c.profile)?;
        profile["classes"] = json!(["hero_1", "net_ccitadel_priest_slidetrap"]);
        ledger::replace(&c.profile, &profile)?;
        let mut fake = Fake {
            pages: [Reply::Ready(vec![10, 11])].into(),
            replies: [Reply::Ready(true), Reply::Ready(true)].into(),
            ..Default::default()
        };
        assert_eq!(c.run_with(tmp.path(), &mut fake)?["reason"], "review");
        let folder = c.output.join("waves/10/for-review");
        let mut project = data::Project::open(&folder)?;
        project.frames[0].decide(data::Decision::Excluded);
        project.save()?;
        assert_eq!(
            data::Project::open(&folder)?.frames[0].decision(),
            data::Decision::Excluded
        );
        for _ in 0..2 {
            let s = c.run_with(tmp.path(), &mut fake)?;
            assert_eq!(s["pending"], json!({}));
            assert_eq!(s["done"], json!([]));
            assert_eq!(s["held"], json!([10]));
            assert_eq!(s["coverage"]["classes"][0]["positives"], 0);
            assert_eq!(s["coverage"]["review_required"], false);
            assert!(!c.output.join("active.json").exists());
        }
        c.max_matches = Some(2);
        let next = c.run_with(tmp.path(), &mut fake)?;
        assert_eq!(next["pending"], json!({"11":"confirm in Annotate"}));
        assert_eq!(fake.requests, [(0, 0), (5, 10), (10, 11)]);
        Ok(())
    }

    #[test]
    fn accept_an_annotation_saved_while_the_collector_is_running() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let c = job(tmp.path())?;
        let mut profile = read(&c.profile)?;
        profile["classes"] = json!(["hero_1", "net_ccitadel_priest_slidetrap"]);
        ledger::replace(&c.profile, &profile)?;
        let mut fake = Fake {
            pages: [Reply::Ready(vec![10, 11])].into(),
            replies: [Reply::Ready(true)].into(),
            approve: Some(c.output.join("waves/10/for-review")),
            ..Default::default()
        };
        let state = c.run_with(tmp.path(), &mut fake)?;
        assert_eq!(state["done"], json!([10]));
        assert_eq!(state["reason"], "complete");
        assert_eq!(state["coverage"]["classes"][1]["positives"], 1);
        assert!(review_folders(&c.output)?.is_empty());
        assert_eq!(fake.requests, [(0, 0), (5, 10)]);
        Ok(())
    }

    #[test]
    fn add_reviewed_class_after_automatic_match() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let mut c = job(tmp.path())?;
        c.max_matches = Some(2);
        let mut fake = Fake {
            pages: [Reply::Ready(vec![10, 11])].into(),
            replies: [Reply::Ready(true), Reply::Ready(true)].into(),
            ..Default::default()
        };
        assert_eq!(c.run_with(tmp.path(), &mut fake)?["reason"], "complete");
        let first = data::dataset(&c.output);
        let label = "labels/train/m10-t16-v0.txt";
        let original = sha(&first.join(label))?;
        let automatic = tmp.path().join("automatic-subset");
        crate::dataset::filter(&first, &automatic, &["hero_1".into()], false)?;
        assert_eq!(sha(&automatic.join(label))?, original);
        assert_eq!(
            crate::dataset::verify(&automatic, false)?["boxes"],
            json!({"hero_1":1})
        );
        let mut profile = read(&c.profile)?;
        profile["classes"] = json!(["net_ccitadel_priest_slidetrap", "hero_1"]);
        ledger::replace(&c.profile, &profile)?;
        assert_eq!(c.run_with(tmp.path(), &mut fake)?["reason"], "review");
        let folder = c.output.join("waves/11/for-review");
        let mut project = data::Project::open(&folder)?;
        project.frames[0].boxes.push(data::Label {
            key: "net_ccitadel_priest_slidetrap".into(),
            bbox: [4, 7, 30, 39],
            source: "manual".into(),
            original_xywh: None,
        });
        project.frames[0].confirmed = true;
        project.save()?;
        let s = c.run_with(tmp.path(), &mut fake)?;
        assert_eq!(s["reason"], "complete");
        let second = data::dataset(&c.output);
        let summary = ledger::inspect(&c.output, true)?;
        assert_eq!(summary["images"], json!({"train":2}));
        assert_eq!(
            summary["boxes"],
            json!({"hero_1":2,"net_ccitadel_priest_slidetrap":1})
        );
        assert!(
            second
                .join("previews/train-m11-review-000000.png")
                .is_file()
        );
        assert_ne!(first, second);
        assert_eq!(sha(&second.join(label))?, original);
        assert_eq!(
            ledger::keys(&second)?,
            ["hero_1", "net_ccitadel_priest_slidetrap"]
        );
        assert_eq!(s["coverage"]["classes"][0]["positives"], 1);
        assert_eq!(s["coverage"]["classes"][1]["positives"], 2);
        let subset = tmp.path().join("reviewed-subset");
        crate::dataset::filter(
            &second,
            &subset,
            &["net_ccitadel_priest_slidetrap".into()],
            true,
        )?;
        let filtered = ledger::inspect(&subset, false)?;
        assert_eq!(filtered["images"], json!({"train":1}));
        assert_eq!(
            filtered["boxes"],
            json!({"net_ccitadel_priest_slidetrap":1})
        );
        let reviewed = "labels/train/m11-review-000000.txt";
        let text = fs::read_to_string(second.join(reviewed))?;
        let coordinates = text.lines().find_map(|s| s.strip_prefix("1 ")).unwrap();
        assert_eq!(
            fs::read_to_string(subset.join(reviewed))?,
            format!("0 {coordinates}\n")
        );
        assert!(
            subset
                .join("previews/train-m11-review-000000.png")
                .is_file()
        );
        assert_eq!(fs::read_to_string(second.join(reviewed))?, text);
        assert_eq!(sha(&second.join(label))?, original);
        let both = tmp.path().join("measured-and-reviewed");
        crate::dataset::filter(&second, &both, &["hero_1".into()], false)?;
        assert_eq!(ledger::inspect(&both, false)?["boxes"], json!({"hero_1":2}));
        assert!(!both.join("previews").exists());
        assert_eq!(sha(&both.join(label))?, original);
        let all = tmp.path().join("both-classes");
        let reversed = ["net_ccitadel_priest_slidetrap".into(), "hero_1".into()];
        crate::dataset::filter(&second, &all, &reversed, false)?;
        assert_eq!(ledger::keys(&all)?, ledger::keys(&second)?);
        assert_eq!(ledger::inspect(&all, false)?, summary);
        assert_eq!(fs::read_to_string(all.join(reviewed))?, text);
        let expanded_subset = ledger::expand(&c.profile, &both)?;
        assert_eq!(
            ledger::inspect(&expanded_subset, false)?["review_required"],
            true
        );
        profile["classes"] = json!(["hero_6", "hero_1"]);
        ledger::replace(&c.profile, &profile)?;
        let expanded = ledger::expand(&c.profile, &c.output)?;
        assert_eq!(
            ledger::keys(&expanded)?,
            ["hero_1", "net_ccitadel_priest_slidetrap", "hero_6"]
        );
        assert!(!ledger::check(&expanded, &ledger::keys(&expanded)?)?);
        assert_eq!(sha(&expanded.join(label))?, original);
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let png = "images/train/m10-t16-v0.png";
            let inode = |dir: &Path, name: &str| fs::metadata(dir.join(name)).map(|m| m.ino());
            assert_ne!(
                inode(&first, png)?,
                inode(&c.output.join("waves/10/dataset"), png)?
            );
            assert_eq!(inode(&first, png)?, inode(&expanded, png)?);
            assert_ne!(inode(&first, label)?, inode(&expanded, label)?);
        }
        profile["classes"] = json!(["hero_1"]);
        ledger::replace(&c.profile, &profile)?;
        assert_eq!(c.run_with(tmp.path(), &mut fake)?["reason"], "complete");
        assert_eq!(
            report(&c.output, None, &c.goals)?["classes"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        assert_eq!(expanded, data::dataset(&c.output));
        Ok(())
    }

    #[test]
    fn expansion_keeps_pending_ids_and_can_resume_after_a_budget_change() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let mut c = job(tmp.path())?;
        c.max_matches = Some(2);
        let mut fake = Fake {
            pages: [Reply::Ready(vec![10, 11])].into(),
            replies: [Reply::Ready(true), Reply::Ready(true)].into(),
            ..Default::default()
        };
        assert_eq!(c.run_with(tmp.path(), &mut fake)?["reason"], "complete");
        let mut profile = read(&c.profile)?;
        profile["classes"] = json!(["net_ccitadel_priest_slidetrap", "hero_1"]);
        ledger::replace(&c.profile, &profile)?;
        assert_eq!(c.run_with(tmp.path(), &mut fake)?["reason"], "review");
        profile["classes"] = json!(["hero_6", "hero_1"]);
        profile["budget_gib"] = json!(70);
        ledger::replace(&c.profile, &profile)?;
        let expanded = ledger::expand(&c.profile, &c.output)?;
        let keys = ledger::keys(&expanded)?;
        assert_eq!(keys, ["hero_1", "net_ccitadel_priest_slidetrap", "hero_6"]);
        let mut state = c.run_with(tmp.path(), &mut fake)?;
        assert_eq!(state["reason"], "review");
        assert_eq!(state["class_ids"], json!(keys));
        assert_eq!(state["config"]["budget_gib"], 70);
        state["class_ids"] = json!(["hero_6", "hero_1"]);
        ledger::replace(&c.output.join("collection.json"), &state)?;
        assert!(c.run_with(tmp.path(), &mut fake).is_err());
        assert!(ledger::expand(&c.profile, &c.output).is_err());
        assert_eq!(ledger::keys(&data::dataset(&c.output))?, keys);
        Ok(())
    }

    #[test]
    fn delayed_fetch_busy_unavailable_fresh_page_and_holdouts() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let c = job(tmp.path())?;
        let mut fake = Fake {
            pages: [
                Reply::Ready(vec![7, 7, 18]),
                Reply::Busy(12),
                Reply::Ready(vec![7, 18, 19, 20]),
            ]
            .into(),
            replies: [
                Reply::Ready(false),
                Reply::Busy(9),
                Reply::Ready(true),
                Reply::Ready(true),
                Reply::Ready(true),
            ]
            .into(),
            ..Fake::default()
        };
        let state = c.run_with(tmp.path(), &mut fake)?;
        assert_eq!(
            fake.requests,
            [
                (0, 0),
                (5, 7),
                (10, 18),
                (19, 18),
                (24, 0),
                (36, 0),
                (41, 19),
                (46, 20)
            ]
        );
        assert_eq!(state["reason"], "complete");
        assert_eq!(state["pending"]["7"], "unavailable");
        assert_eq!(
            fake.targets,
            [
                (18, batch::Deficits::new()),
                (19, batch::Deficits::new()),
                (20, batch::Deficits::from([("hero_1".into(), 2)])),
            ]
        );
        assert_eq!(
            state["splits"],
            json!({"18":"val","19":"test","20":"train"})
        );
        assert_eq!(state["coverage"]["classes"][0]["instances"], 1);
        assert_eq!(state["done"], json!([18, 19, 20]));
        Ok(())
    }

    #[test]
    fn pause_restart_crash_and_durable_limits() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let mut c = job(tmp.path())?;
        let pause = c.output.join("pause.request");
        let mut fake = Fake {
            pages: [Reply::Ready(vec![10, 11])].into(),
            replies: [Reply::Ready(true)].into(),
            pause: Some(pause.clone()),
            ..Fake::default()
        };
        let state = c.run_with(tmp.path(), &mut fake)?;
        assert_eq!(state["reason"], "paused");
        assert_eq!(fake.time, 1);
        fs::remove_file(pause)?;
        c.max_downloads = 1;
        fake.crash = true;
        assert!(
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(
                || c.run_with(tmp.path(), &mut fake)
            ))
            .is_err()
        );
        assert_eq!(read(&c.output.join("collection.json"))?["fetching"], 10);
        fake.crash = false;
        c.goals.instances = 2;
        let state = c.run_with(tmp.path(), &mut fake)?;
        assert_eq!(state["reason"], "download limit");
        assert_eq!(state["done"], json!([10]));
        c.max_matches = Some(1);
        assert_eq!(c.run_with(tmp.path(), &mut fake)?["reason"], "wave limit");
        assert_eq!(fake.requests, [(0, 0), (5, 10)]);
        Ok(())
    }

    #[test]
    fn bounded_rate_hold_resume_and_stale_exhaustion() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let mut c = job(tmp.path())?;
        c.continuous = false;
        let mut fake = Fake {
            pages: [
                Reply::Ready(vec![7]),
                Reply::Ready(vec![7]),
                Reply::Ready(vec![]),
            ]
            .into(),
            replies: [Reply::Ready(false)].into(),
            ..Fake::default()
        };
        assert_eq!(c.run_with(tmp.path(), &mut fake)?["reason"], "rate limit");
        c.continuous = true;
        c.max_downloads = 1;
        assert_eq!(
            c.run_with(tmp.path(), &mut fake)?["reason"],
            "download limit"
        );
        c.max_downloads = 2;
        let state = c.run_with(tmp.path(), &mut fake)?;
        assert_eq!(state["reason"], "exhausted");
        assert_eq!(state["coverage"]["complete"], false);
        assert_eq!(state["pending"]["7"], "unavailable");
        assert_eq!(fake.requests, [(0, 0), (5, 7), (10, 0), (15, 0)]);
        Ok(())
    }
    #[test]
    fn reserve_missing_publication_and_page_budget_survive_restart() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let mut c = job(tmp.path())?;
        let mut fake = Fake::default();
        let profile = read(&c.profile)?;
        let mut full = profile.clone();
        full["reserve_gib"] = json!(u32::MAX);
        ledger::replace(&c.profile, &full)?;
        assert_eq!(c.run_with(tmp.path(), &mut fake)?["reason"], "disk reserve");
        assert!(fake.requests.is_empty());
        ledger::replace(&c.profile, &profile)?;
        c.output = tmp.path().join("fresh");
        c.max_pages = 1;
        fake.pages.push_back(Reply::Ready(vec![10]));
        fake.pause = Some(c.output.join("pause.request"));
        let mut state = c.run_with(tmp.path(), &mut fake)?;
        fs::remove_file(c.output.join("pause.request"))?;
        state["downloads"] = json!([10]);
        state["fetching"] = json!(10);
        ledger::replace(&c.output.join("collection.json"), &state)?;
        c.max_downloads = 1;
        let interrupted = c.run_with(tmp.path(), &mut fake)?;
        assert_eq!(interrupted["pending"]["10"], "interrupted download");
        assert_eq!(interrupted["reason"], "download limit");
        c.max_downloads = 3;
        fake.replies.push_back(Reply::Ready(false));
        let result = c.run_with(tmp.path(), &mut fake)?;
        assert_eq!(result["downloads"], json!([10, 10]));
        assert_eq!(result["reason"], "exhausted");
        assert_eq!(fake.requests, [(0, 0), (5, 10)]);
        Ok(())
    }

    #[test]
    fn expansion_keeps_automatic_holdouts() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let c = job(tmp.path())?;
        let mut profile = read(&c.profile)?;
        profile["matches"] = json!([18, 19, 10]);
        ledger::replace(&c.profile, &profile)?;
        let mut fake = Fake {
            replies: [Reply::Ready(true), Reply::Ready(true), Reply::Ready(true)].into(),
            ..Fake::default()
        };
        let state = c.run_with(tmp.path(), &mut fake)?;
        assert_eq!(
            state["splits"],
            json!({"18":"val","19":"test","10":"train"})
        );
        profile["classes"] = json!(["hero_6", "hero_1"]);
        ledger::replace(&c.profile, &profile)?;
        let root = ledger::expand(&c.profile, &c.output)?;
        assert_eq!(ledger::keys(&root)?, ["hero_1", "hero_6"]);
        for (mid, split) in [(18, "val"), (19, "test"), (10, "train")] {
            let path = format!("labels/{split}/m{mid}-t16-v0.txt");
            assert_eq!(
                fs::read(root.join(&path))?,
                fs::read(c.output.join(format!("waves/{mid}/dataset")).join(path))?
            );
        }
        profile["test"] = json!([18]);
        ledger::replace(&c.profile, &profile)?;
        assert!(ledger::expand(&c.profile, &c.output).is_err());
        Ok(())
    }

    #[test]
    fn capture_error_keeps_original_client() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let mut c = job(tmp.path())?;
        c.discover = 0;
        let mut fake = Fake {
            fail_render: true,
            replies: [Reply::Ready(true)].into(),
            ..Fake::default()
        };
        fake.fetch(tmp.path(), "installed", 20, 48)?;
        assert_eq!(
            c.run_with(tmp.path(), &mut fake).unwrap_err().to_string(),
            "renderer failed"
        );
        fake.fail_render = false;
        fake.client_override = Some(6962);
        assert!(
            c.run_with(tmp.path(), &mut fake)
                .unwrap_err()
                .to_string()
                .contains("original client")
        );
        let checkpoint = c.output.join("collection.json");
        let mut state = read(&checkpoint)?;
        assert_eq!(state["pending"]["20"], "capture");
        assert_eq!(state["capture_error"]["message"], "renderer failed");
        state["pending"]["20"] = json!("renderer failed");
        state.as_object_mut().unwrap().remove("capture_clients");
        ledger::replace(&checkpoint, &state)?;
        assert!(
            c.run_with(tmp.path(), &mut fake)
                .unwrap_err()
                .to_string()
                .contains("original client")
        );
        fake.client_override = None;
        assert_eq!(c.run_with(tmp.path(), &mut fake)?["done"], json!([20]));
        Ok(())
    }

    #[test]
    fn remove_failed_match_without_discarding_its_wave() -> Result<()> {
        for (legacy, missing) in [(false, false), (true, false), (false, true), (true, true)] {
            let tmp = tempfile::tempdir()?;
            let home = tmp.path();
            let mut c = job(home)?;
            c.discover = 0;
            let mut fake = Fake {
                replies: [Reply::Ready(true), Reply::Ready(true)].into(),
                fail_render: true,
                ..Fake::default()
            };
            for mid in [22, 20] {
                fake.fetch(home, "installed", mid, 48)?;
            }
            let mut profile = read(&c.profile)?;
            profile["matches"] = json!([22]);
            ledger::replace(&c.profile, &profile)?;
            assert_eq!(
                c.run_with(home, &mut fake).unwrap_err().to_string(),
                "renderer failed"
            );
            let path = c.output.join("collection.json");
            if legacy {
                let mut state = read(&path)?;
                state["pending"]["22"] = json!("renderer failed");
                for key in ["capture_error", "capture_clients"] {
                    state.as_object_mut().unwrap().remove(key);
                }
                ledger::replace(&path, &state)?;
            }
            if missing {
                fs::rename(home.join("library/22"), home.join("offline-22"))?;
            }
            let saved = c.output.join("collection/22.json");
            let before = sha(&saved)?;
            profile["matches"] = json!([20]);
            ledger::replace(&c.profile, &profile)?;
            fake.fail_render = false;
            for _ in 0..2 {
                let state = c.run_with(home, &mut fake)?;
                assert_eq!(state["done"], json!([20]));
                assert_eq!(state["pending"], json!({}));
                assert!(!has_pending(&c.output)?);
                assert_eq!(sha(&saved)?, before);
            }
            assert_eq!(
                fake.targets.iter().map(|r| r.0).collect::<Vec<_>>(),
                [22, 20]
            );
        }
        Ok(())
    }

    #[test]
    fn discovered_capture_stays_pinned_with_an_explicit_list() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let home = tmp.path();
        let c = job(home)?;
        let mut fake = Fake {
            pages: [Reply::Ready(vec![22])].into(),
            replies: [Reply::Ready(true)].into(),
            fail_render: true,
            ..Fake::default()
        };
        assert_eq!(
            c.run_with(home, &mut fake).unwrap_err().to_string(),
            "renderer failed"
        );
        let mut profile = read(&c.profile)?;
        profile["matches"] = json!([20]);
        ledger::replace(&c.profile, &profile)?;
        fake.client_override = Some(6962);
        let path = c.output.join("collection.json");
        let before = sha(&path)?;
        assert!(
            c.run_with(home, &mut fake)
                .unwrap_err()
                .to_string()
                .contains("original client")
        );
        assert_eq!(sha(&path)?, before);
        Ok(())
    }

    #[test]
    fn old_collection_client_belongs_only_to_the_last_attempt() -> Result<()> {
        for error in [json!({"match":22,"message":"wrong version"}), Value::Null] {
            let tmp = tempfile::tempdir()?;
            let home = tmp.path();
            let mut c = job(home)?;
            c.discover = 0;
            let mut profile = read(&c.profile)?;
            profile["matches"] = json!([20]);
            ledger::replace(&c.profile, &profile)?;
            let mut fake = Fake {
                replies: [Reply::Ready(true)].into(),
                fail_render: true,
                ..Fake::default()
            };
            fake.fetch(home, "installed", 20, 48)?;
            assert_eq!(
                c.run_with(home, &mut fake).unwrap_err().to_string(),
                "renderer failed"
            );
            let path = c.output.join("collection.json");
            let mut old = read(&path)?;
            old.as_object_mut().unwrap().remove("capture_clients");
            old["pending"]["22"] = json!("capture");
            old["splits"]["22"] = json!("train");
            old["capture_client"] = json!(6962);
            old["capture_error"] = error;
            ledger::replace(&path, &old)?;
            fake.fail_render = false;
            fake.client_override = Some(6962);
            assert!(
                c.run_with(home, &mut fake)
                    .unwrap_err()
                    .to_string()
                    .contains("original client 6965")
            );
            assert_eq!(read(&path)?, old);
            fake.client_override = None;
            let state = c.run_with(home, &mut fake)?;
            assert_eq!(state["done"], json!([20]));
            assert_eq!(state["pending"], json!({}));
            assert_eq!(state["capture_clients"], json!({}));
            assert!(state.get("capture_client").is_none());
        }
        Ok(())
    }
}
