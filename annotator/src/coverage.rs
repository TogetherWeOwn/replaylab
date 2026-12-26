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
pub fn report(job: &Path, selection: Option<&[String]>, goals: &Goals) -> Result<Value> {
    ensure!(
        goals.positives > 0 && goals.instances > 0,
        "Both goals must be positive"
    );
    let root = data::dataset(job);
    let found = root.join("classes.json").try_exists()?;
    // The standalone coverage command also reports holds outside the last
    // published revision. The scheduler must be able to reopen those waves.
    let pending = if selection.is_none() && job.join("collection.json").try_exists()? {
        let state = read(&job.join("collection.json"))?;
        let review = state["pending"]
            .as_object()
            .context("Missing pending queue")?
            .values()
            .any(|v| v == "confirm in Annotate")
            || state["reason"] == "manual classes require review";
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
    fn time(&self) -> Result<u64>;
    fn wait(&mut self) -> Result<()>;
    fn discover(&mut self) -> Result<Reply<Vec<u32>>>;
    fn fetch(&mut self, home: &Path, build: &str, mid: u32, budget: u64) -> Result<Reply<()>>;
    fn render(&mut self, file: &Path, wave: &Path) -> Result<PathBuf>;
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
    fn render(&mut self, file: &Path, wave: &Path) -> Result<PathBuf> {
        batch::execute(file, Some(wave), true)
    }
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
        ensure!(state["config"] == fixed, "Collection settings changed");
        let mut done: Vec<u32> = serde_json::from_value(state["done"].clone())?;
        let mut attempted: Vec<u32> = serde_json::from_value(state["downloads"].clone())?;
        let mut pool: Vec<u32> = serde_json::from_value(state["discovered"].clone())?;
        if ids.is_empty() && self.discover == 0 {
            ids.extend(library.iter().map(|r| r.match_id));
        }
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
        let manual = crate::targets::contract()["manual_only"].clone();
        let unsupported = selected
            .iter()
            .filter(|k| manual.as_array().unwrap().contains(&json!(k)))
            .collect::<Vec<_>>();
        state["manual_only"] = json!(unsupported);
        ensure!(ids.iter().all(|id| *id > 0), "Invalid match ID");
        let reason = loop {
            let stats = report(job, Some(&selected), &self.goals)?;
            state["coverage"] = stats.clone();
            if stats["review_required"] == true {
                break "review";
            }
            if !unsupported.is_empty() {
                break "manual classes require review";
            }
            let waiting = state["pending"]
                .as_object()
                .unwrap()
                .iter()
                .filter(|(_, r)| *r == "confirm in Annotate")
                .map(|(key, _)| key.parse::<u32>())
                .collect::<Result<Vec<_>, _>>()?;
            if !waiting.is_empty()
                && waiting
                    .iter()
                    .any(|mid| !ids.contains(mid) && !pool.contains(mid))
            {
                break "review";
            }
            let publishing = state["pending"]
                .as_object()
                .unwrap()
                .values()
                .any(|r| r == "capture");
            if waiting.is_empty() && !publishing && stats["complete"] == true {
                break "complete";
            }
            let used = if self.continuous {
                done.len() + held.len()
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
            let mut queue = ids
                .iter()
                .chain(&pool)
                .copied()
                .filter(|id| !done.contains(id) && !skipped.contains(id) && !held.contains(id))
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
                (waiting.contains(id), record.is_some(), priority)
            };
            queue.sort_by_key(|id| std::cmp::Reverse(score(id)));
            let next = queue.first().copied();
            let missing = next.is_none_or(|mid| !library.iter().any(|r| r.match_id == mid));
            if missing {
                if next.is_none()
                    && (self.discover == 0
                        || pages >= if self.continuous { self.max_pages } else { 1 }
                        || stale >= 2)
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
                    || ((next.is_some() || self.continuous)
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
                            None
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
            state["pending"][&key] = json!("capture");
            checkpoint(&state_path, &mut state, "capture")?;
            let file = job.join("collection").join(format!("{key}.json"));
            ledger::replace(&file, &profile)?;
            let dest = match rt.render(&file, &wave) {
                Ok(path) => path,
                Err(e) if self.continuous && e.is::<crate::dataset::NoEligibleFrames>() => {
                    held.insert(mid);
                    state["held"] = json!(held);
                    state["pending"][&key] = json!(e.to_string());
                    checkpoint(&state_path, &mut state, "no eligible frames")?;
                    continue;
                }
                Err(e) => {
                    state["pending"][&key] = json!(e.to_string());
                    checkpoint(&state_path, &mut state, "capture held")?;
                    return Err(e);
                }
            };
            if dest.join("review-classes.json").exists() {
                let tmp = tempfile::tempdir_in(&wave)?;
                let verified = tmp.path().join("accepted");
                if !data::Project::collect_wave(&dest, &verified)? {
                    state["pending"][&key] = json!("confirm in Annotate");
                    break "review";
                }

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
        time: u64,
        pages: VecDeque<Reply<Vec<u32>>>,
        replies: VecDeque<Reply<bool>>,
        requests: Vec<(u64, u32)>,
        pause: Option<PathBuf>,
        crash: bool,
    }
    impl Runtime for Fake {
        fn time(&self) -> Result<u64> {
            Ok(self.time)
        }
        fn wait(&mut self) -> Result<()> {
            self.time += 1;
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
        fn render(&mut self, file: &Path, wave: &Path) -> Result<PathBuf> {
            let config = read(file)?;
            let mid = config["matches"][0].as_u64().unwrap() as u32;
            let split = split(&config, false, mid)?;
            let dir = wave.join("dataset");
            let id = format!("m{mid}-t1-v0");
            let img = dir.join(format!("images/{split}/{id}.png"));
            let txt = dir.join(format!("labels/{split}/{id}.txt"));
            for path in [&img, &txt] {
                fs::create_dir_all(path.parent().unwrap())?;
            }
            image::RgbImage::from_pixel(320, 320, image::Rgb([mid as u8, 1, 2])).save(&img)?;
            fs::write(&txt, "0 0.500000000 0.500000000 0.500000000 0.500000000\n")?;
            let row = json!({"id":id,"match":mid,"tick":1,"view":0,"image":sha(&img)?,"labels":sha(&txt)?,"split":split,"mask":"b".repeat(64),"objects":[{"class":"hero_1","pixels":5,"bbox":[320,40,960,680]}]});
            fs::write(dir.join("audit.jsonl"), format!("{row}\n"))?;
            let keys = vec!["hero_1".into()];
            save(&dir.join("classes.json"), &json!(keys))?;
            fs::write(
                dir.join("data.yaml"),
                data::source_yaml(&keys, &BTreeSet::from([split])),
            )?;
            save(
                &dir.join("report.json"),
                &json!({"source":1,"size":320,"images":{(split):1},"boxes":{"hero_1":1}}),
            )?;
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
            max_pages: 8,
        })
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
}
