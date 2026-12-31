use crate::{
    archive,
    dataset::{self, Export},
    library::*,
    studio,
};
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    fs,
    path::{Path, PathBuf},
    process::Command,
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Job {
    matches: Vec<u32>,
    files: Vec<PathBuf>,
    build: String,
    download: bool,
    budget_gib: u32,
    classes: Vec<String>,
    encounters: String,
    max_views: usize,
    study_stride: u16,
    share_scene: bool,
    min_gap: u32,
    start: u32,
    stop: u32,
    size: u32,
    validation: Vec<u32>,
    test: Vec<u32>,
    views: BTreeMap<String, Vec<usize>>,
    plans: BTreeMap<String, PathBuf>,
    reserve_gib: u32,
}

pub struct Selection {
    pub measured: Vec<String>,
    pub review: bool,
    pub requested: Vec<String>,
    extras: Vec<String>,
}

pub fn selection(names: &[String]) -> Result<Selection> {
    let base: Vec<String> = serde_json::from_str(include_str!("../../studio/classes.json"))?;
    let automatic: Vec<String> =
        serde_json::from_value(crate::targets::contract()["measured"].take())?;
    let requested = match names {
        [k] if k == "*" => base.clone(),
        [k] if k == "all" => automatic.clone(),
        [k] if k == "everything" => studio::entities().iter().map(|r| r.0.clone()).collect(),
        _ => names.to_vec(),
    };
    let unique: BTreeSet<_> = requested.iter().collect();
    let measured: Vec<_> = automatic
        .into_iter()
        .filter(|k| unique.contains(k))
        .collect();
    let review = measured.len() != requested.len();
    ensure!(
        !requested.is_empty()
            && requested.len() == unique.len()
            && (!review || unique.is_subset(&studio::entities().iter().map(|r| &r.0).collect())),
        "Unknown or repeated class"
    );
    let extras = measured
        .iter()
        .filter(|k| !base.contains(k))
        .cloned()
        .collect();
    Ok(Selection {
        measured,
        review,
        requested,
        extras,
    })
}

pub(crate) fn lock(dir: &Path) -> Result<fs::File> {
    fs::create_dir_all(dir)?;
    let file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .read(true)
        .open(dir.join(".studio.lock"))?;
    fs2::FileExt::try_lock_exclusive(&file).context("Studio already active")?;
    Ok(file)
}

fn apply_storage_limits(saved: &mut Value, current: &Value) -> Result<()> {
    ensure!(saved.is_object(), "Invalid saved job");
    for key in ["budget_gib", "reserve_gib"] {
        saved[key] = current[key].clone();
    }
    Ok(())
}

fn pin(file: &Path, value: &Value) -> Result<()> {
    if file.try_exists()? {
        ensure!(
            read(file)? == *value,
            "Changed job input {}",
            file.display()
        );
        Ok(())
    } else {
        save(file, value)
    }
}

pub(crate) fn run(cmd: &mut Command) -> Result<()> {
    let status = cmd.status()?;
    ensure!(
        status.success(),
        "{} failed with {status}",
        cmd.get_program().to_string_lossy()
    );
    Ok(())
}

#[derive(Deserialize)]
struct View {
    tick: u32,
    class: String,
    zone: Value,
    #[serde(default)]
    rays: Vec<u32>,
    bystanders: Option<Vec<Bystander>>,
}

pub(crate) type Deficits = BTreeMap<String, u64>;

#[derive(Deserialize)]
struct Bystander {
    class: String,
    clear: usize,
    class_in_scope: Option<bool>,
    transitioning: Option<bool>,
}

fn spread_training_views(selected: &mut Vec<usize>, views: &[View], needs: &Deficits) {
    use std::cmp::Reverse;
    let mut used = BTreeMap::<&str, usize>::new();
    let mut ordered = Vec::with_capacity(selected.len());
    for id in selected.drain(..) {
        let v = &views[id];
        let others = v
            .bystanders
            .iter()
            .flatten()
            .filter(|b| {
                b.clear > 0 && b.class_in_scope == Some(true) && b.transitioning == Some(false)
            })
            .map(|b| b.class.as_str());
        let target = std::iter::once(v.class.as_str())
            .chain(others)
            .filter_map(|key| needs.get(key).filter(|&&n| n > 0).map(|&n| (key, n)))
            .min_by_key(|(key, n)| (used.get(key).copied().unwrap_or_default(), Reverse(*n)));
        let rank = if let Some((key, miss)) = target {
            let count = used.entry(key).or_default();
            *count += 1;
            (*count, Reverse(miss))
        } else {
            (usize::MAX, Reverse(0))
        };
        ordered.push((rank, id));
    }
    ordered.sort_by_key(|&(rank, _)| rank);
    selected.extend(ordered.into_iter().map(|(_, i)| i));
}

fn camera_needs(file: &Path, current: &Deficits, selected: &[String]) -> Result<Deficits> {
    // Older camera plans predate quota ranking. Preserve their original order.
    let saved: Deficits = if file.try_exists()? {
        read(file)?
            .get("training_deficits")
            .cloned()
            .map(serde_json::from_value)
            .transpose()?
            .unwrap_or_default()
    } else {
        current.clone()
    };
    ensure!(
        saved
            .iter()
            .all(|(key, n)| *n > 0 && selected.contains(key)),
        "Invalid camera priority"
    );
    Ok(saved)
}

fn choose(
    legacy: bool,
    views: &[View],
    job: &Job,
    mid: u32,
    preferred: &[String],
    ranked: BTreeSet<usize>,
    needs: &Deficits,
) -> Result<Vec<usize>> {
    if let Some(ids) = job.views.get(&mid.to_string()) {
        ensure!(
            !ids.is_empty()
                && ids.iter().all(|i| *i < views.len())
                && ids.iter().collect::<BTreeSet<_>>().len() == ids.len(),
            "Invalid explicit camera"
        );
        return Ok(ids.clone());
    }
    let mut candidates: Vec<_> = (0..views.len())
        .filter(|&i| (job.start..job.stop).contains(&views[i].tick) && !views[i].rays.contains(&0))
        .collect();
    candidates.sort_by_key(|&i| (!preferred.contains(&views[i].class), views[i].tick));
    let mut indices = BTreeMap::new();
    let mut groups = Vec::<VecDeque<usize>>::new();
    for i in candidates {
        let v = &views[i];
        let index = *indices
            .entry((&v.class, v.zone.to_string()))
            .or_insert_with(|| {
                groups.push(VecDeque::new());
                groups.len() - 1
            });
        groups[index].push_back(i);
    }
    let mut selected = vec![];
    let mut last = vec![None; groups.len()];
    while groups.iter().any(|g| !g.is_empty()) {
        for (i, g) in groups.iter_mut().enumerate() {
            let Some(id) = g.pop_front() else { continue };
            if last[i].is_none_or(|t| views[id].tick - t >= job.min_gap) {
                last[i] = Some(views[id].tick);
                selected.push(id);
            }
        }
    }
    selected.sort_by_key(|&i| (!preferred.contains(&views[i].class), !ranked.contains(&i)));
    let limited = !needs.is_empty() && job.max_views > 0 && selected.len() > job.max_views;
    if limited && legacy {
        spread_training_views(&mut selected, views, needs);
    }
    let mut seen = BTreeSet::new();
    let (mut unique, other): (Vec<_>, Vec<_>) = selected
        .into_iter()
        .partition(|&i| seen.insert(views[i].tick));
    unique.extend(other);
    if limited && !legacy {
        spread_training_views(&mut unique, views, needs);
    }
    if job.max_views > 0 {
        unique.truncate(job.max_views)
    }
    Ok(unique)
}

struct Match<'a> {
    root: &'a Path,
    work: &'a Path,
    job: &'a Job,
    keys: &'a Selection,
    needs: &'a Deficits,
    targeted: bool,
    source: &'a Value,
    mid: u32,
    digest: &'a str,
    split: &'static str,
}

fn render_args(cmd: &mut Command, keys: &[String], work: &Path) {
    if keys.iter().map(|key| key.len() + 1).sum::<usize>() > 6000 {
        cmd.arg("--render-class-file")
            .arg(work.join("render-classes.json"));
    } else {
        cmd.arg("--render-classes").arg(keys.join(","));
    }
}

impl Match<'_> {
    fn space(&self, count: usize) -> Result<()> {
        ensure!(
            fs2::available_space(self.work)?
                > u64::from(self.job.reserve_gib) * (1 << 30) + count as u64 * (32 << 20),
            "Storage below reserve"
        );
        Ok(())
    }
    fn check(&self, queue: &Value) -> Result<()> {
        ensure!(
            queue["match_id"] == self.mid
                && queue["demo"] == self.digest
                && queue["source"] == *self.source,
            "Changed event or fight plan"
        );
        Ok(())
    }
    fn events(&self, mut output: Option<&mut Export>) -> Result<()> {
        let j = self.job;
        let mid = self.mid;
        let index = self.work.join(format!("index-{mid}"));
        for (key, kind) in [
            ("soul_ready", "orb"),
            ("deadhead", "deadhead"),
            ("soul_closed", "orb"),
        ] {
            if !self.keys.requested.iter().any(|k| k == key) {
                continue;
            }
            self.space(1)?;
            if !index.try_exists()? {
                run(native(self.root, &j.build)?
                    .arg("index")
                    .arg(self.root.join(format!("library/{mid}/{mid}.dem")))
                    .arg(&index)
                    .args(["--npcs", "--event-evidence", "--stride", "8"]))?;
            }
            let folder = self.work.join(format!("{mid}-{key}"));
            let mut cmd = native(self.root, &j.build)?;
            let limit = if j.max_views == 0 {
                128
            } else {
                j.max_views.min(128)
            };
            cmd.arg("event-batch").arg(&index).arg(&folder).args([
                "--match-id",
                &mid.to_string(),
                "--kind",
                kind,
                "--start",
                &j.start.to_string(),
                "--stop",
                &j.stop.to_string(),
                "--limit",
                &limit.to_string(),
            ]);
            if key == "soul_closed" {
                cmd.arg("--before");
            }
            if self.targeted {
                render_args(&mut cmd, &self.keys.requested, self.work);
            }
            if output.is_none() {
                cmd.arg("--plan-only");
            }
            run(&mut cmd)?;
            let plan = read(&folder.join("event-plan.json"))?;
            self.check(&plan)?;
            self.check_render(&plan)?;
            ensure!(
                plan["options"]["kind"] == kind
                    && plan["options"]
                        .get("before")
                        .map_or(Some(false), Value::as_bool)
                        == Some(key == "soul_closed"),
                "Wrong target"
            );
            let planned = plan["rows"].as_array().context("Missing event plan")?;
            println!("Match {mid} · {} {key} candidates", planned.len());
            if let Some(export) = output.as_deref_mut() {
                let doc = read(&folder.join("summary.json"))?;
                let rows = doc["views"].as_array().context("Missing views")?;
                ensure!(
                    doc["source"] == *self.source
                        && doc["matches"] == json!([mid])
                        && doc["demo"] == self.digest
                        && rows.len() == planned.len(),
                    "Incomplete event batch"
                );
                for (i, row) in rows.iter().enumerate() {
                    ensure!(
                        row["view"] == i
                            && (row["status"] == "held"
                                || row["receipt"]["demo_sha256"] == self.digest),
                        "Wrong event receipt"
                    );
                    export.event(&folder, row, &planned[i], key, mid, self.split)?;
                }
                self.pause()?;
            }
        }
        Ok(())
    }
    fn pause(&self) -> Result<()> {
        ensure!(
            !self
                .work
                .parent()
                .unwrap()
                .join("pause.request")
                .try_exists()?,
            "Paused at a batch boundary"
        );
        Ok(())
    }
    fn fights(&self, output: Option<&mut Export>) -> Result<()> {
        if self
            .keys
            .requested
            .iter()
            .all(|k| matches!(k.as_str(), "deadhead" | "soul_ready" | "soul_closed"))
        {
            return Ok(());
        }
        let j = self.job;
        let mid = self.mid;
        let plan = if let Some(path) = j.plans.get(&mid.to_string()) {
            path.clone()
        } else {
            let stride = if j.study_stride > 1 {
                format!("-stride{}", j.study_stride)
            } else {
                String::new()
            };
            let dir = self
                .root
                .join("Studio/plans")
                .join(self.source["build"].to_string())
                .join(format!(
                    "{mid}-{}-{}{stride}",
                    j.encounters,
                    &self.digest[..12]
                ));
            if !dir.try_exists()? {
                fs::create_dir_all(dir.parent().unwrap())?;
                let mut cmd = native(self.root, &j.build)?;
                cmd.arg("offline-plan")
                    .arg(mid.to_string())
                    .arg(&dir)
                    .args(["--encounters", &j.encounters]);
                if j.study_stride > 1 {
                    cmd.args(["--study-part", &format!("1/{}", j.study_stride)]);
                }
                run(&mut cmd)?;
            }
            dir
        };
        let queue = read(&plan.join("queue.json"))?;
        self.check(&queue)?;
        let ranked = queue["rows"]
            .as_array()
            .context("Missing camera rows")?
            .iter()
            .map(|r| Ok(serde_json::from_value(r["study_view"].clone())?))
            .collect::<Result<_>>()?;
        let views: Vec<View> = serde_json::from_reader(fs::File::open(plan.join("views.json"))?)?;
        let receipt = self.work.join(format!("cameras-{mid}.json"));
        let needs = camera_needs(&receipt, self.needs, &self.keys.measured)?;
        let legacy = !needs.is_empty()
            && receipt.try_exists()?
            && read(&receipt)?.get("class_first").is_none();
        let mut ids = choose(legacy, &views, j, mid, &self.keys.measured, ranked, &needs)?;
        println!("Match {mid} · {} cameras", ids.len());
        let Some(export) = output else { return Ok(()) };
        if j.share_scene && ids.len() > 32 {
            ids.sort_by_key(|i| views[*i].tick)
        }
        pin(&receipt, &{
            let mut cameras = json!({"ids":ids,"plan":sha(&plan.join("views.json"))?,"queue":sha(&plan.join("queue.json"))?});
            if self.targeted {
                cameras["render_classes"] = json!(self.keys.requested);
            }
            if !needs.is_empty() {
                cameras["training_deficits"] = json!(needs);
                if !legacy {
                    cameras["class_first"] = json!(true);
                }
            }
            cameras
        })?;
        for (part, group) in ids.chunks(32).enumerate() {
            self.space(group.len())?;
            let dir = self.work.join(format!("{mid}-{part:05}"));
            let file = dir.join("batch.json");
            let shared = j.share_scene
                && group
                    .iter()
                    .map(|i| views[*i].tick)
                    .collect::<BTreeSet<_>>()
                    .len()
                    < group.len();
            let programs = [
                "replaylab-entities.exe",
                "replaylab-studio.exe",
                "replaylab-batch.exe",
                "replaylab.exe",
                "replaylab-previous.exe",
            ];
            let bin = std::env::current_exe()?;
            if file.try_exists()? {
                let prior = read(&file)?;
                self.check_client(&prior, group)?;
                let name = programs
                    .into_iter()
                    .find(|name| {
                        sha(&bin.with_file_name(name))
                            .is_ok_and(|hash| prior["producer_sha256"] == hash)
                    })
                    .context("Restore the producer that began this batch")?;
                run(program(self.root, &j.build, name)?
                    .arg("client-batch")
                    .arg(&dir)
                    .arg("--resume"))?;
            } else {
                if dir.try_exists()? && fs::read_dir(&dir)?.next().is_some() {
                    let recovered = tempfile::Builder::new()
                        .prefix("incomplete-")
                        .tempdir_in(self.work)?
                        .keep();
                    fs::rename(&dir, recovered.join("batch"))?;
                }
                let name = if self.targeted {
                    programs[3]
                } else if !self.keys.extras.is_empty() {
                    programs[0]
                } else if bin.with_file_name(programs[1]).is_file() {
                    programs[1]
                } else if shared && bin.with_file_name(programs[2]).is_file() {
                    programs[2]
                } else {
                    programs[3]
                };
                let mut cmd = program(self.root, &j.build, name)?;
                cmd.arg("client-batch")
                    .arg(&dir)
                    .arg("--plan")
                    .arg(&plan)
                    .arg("--views")
                    .arg(
                        group
                            .iter()
                            .map(usize::to_string)
                            .collect::<Vec<_>>()
                            .join(","),
                    )
                    .arg("--no-spectator-glow");
                if self.targeted {
                    render_args(&mut cmd, &self.keys.requested, self.work);
                }
                if shared {
                    cmd.arg("--share-scene");
                }
                if !self.keys.extras.is_empty() {
                    cmd.arg("--extra-targets").arg(self.keys.extras.join(","));
                }
                run(&mut cmd)?;
            }
            self.check_client(&read(&file)?, group)?;
            let summary = read(&dir.join("summary.json"))?;
            let rows = summary["views"].as_array().context("Missing views")?;
            ensure!(
                summary["matches"] == json!([mid])
                    && summary["source"] == *self.source
                    && rows.len() == group.len(),
                "Incomplete batch"
            );
            for (row, i) in rows.iter().zip(group) {
                ensure!(
                    row["view"] == *i && row["match"] == mid,
                    "Changed view order"
                );
                export.measured(&dir, row, self.source, self.digest, self.split)?;
            }
            self.pause()?;
        }
        Ok(())
    }
    fn check_render(&self, doc: &Value) -> Result<()> {
        let classes = doc
            .get("render_classes")
            .or_else(|| doc["options"].get("render_classes"));
        ensure!(
            classes.cloned() == self.targeted.then(|| json!(self.keys.requested)),
            "Changed or missing renderer selection"
        );
        Ok(())
    }
    fn check_client(&self, doc: &Value, group: &[usize]) -> Result<()> {
        let client = &doc["client"];
        self.check_render(client)?;
        ensure!(
            client["views"] == json!(group)
                && client.get("extra_targets").cloned().unwrap_or(json!([]))
                    == json!(self.keys.extras),
            "Changed cameras or objectives"
        );
        Ok(())
    }
}

pub fn execute(profile: &Path, dest: Option<&Path>, draw: bool) -> Result<PathBuf> {
    execute_with_targets(profile, dest, draw, &Deficits::new())
}

pub(crate) fn execute_with_targets(
    profile: &Path,
    dest: Option<&Path>,
    draw: bool,
    needs: &Deficits,
) -> Result<PathBuf> {
    let root = home()?;
    let mut value = studio::defaults(&[]);
    let raw = read(profile)?;
    value
        .as_object_mut()
        .unwrap()
        .extend(raw.as_object().context("Expected profile")?.clone());
    let mut job: Job = serde_json::from_value(value.clone())?;
    ensure!(!job.download, "Use verified local replays for offline jobs");
    ensure!(
        job.start < job.stop
            && job.study_stride > 0
            && job.budget_gib > 0
            && job.reserve_gib > 0
            && matches!(job.size, 320 | 640 | 1280)
            && matches!(
                job.encounters.as_str(),
                "all" | "troopers" | "neutrals" | "summons"
            )
            && job.validation.iter().all(|id| !job.test.contains(id))
            && job.matches.iter().all(|m| *m > 0)
            && (!job.matches.is_empty() || !job.files.is_empty()),
        "Invalid job settings"
    );
    for path in job.files.iter_mut().chain(job.plans.values_mut()) {
        *path = std::path::absolute(&*path)?;
    }
    value["files"] = json!(job.files);
    value["plans"] = json!(job.plans);
    let mut keys = selection(&job.classes)?;
    let temporary = if dest.is_none() {
        Some(tempfile::tempdir()?)
    } else {
        None
    };
    let out = dest.unwrap_or_else(|| temporary.as_ref().unwrap().path());
    let jobfile = out.join("job.json");
    let active = out.join("active.json").try_exists()?;
    let classes = crate::data::dataset(out).join("classes.json");
    if dest.is_some() && (active || (jobfile.try_exists()? && classes.try_exists()?)) {
        let mut prior = read(&jobfile)?;
        apply_storage_limits(&mut prior, &value)?;
        let changed = prior["classes"] != value["classes"];
        prior["classes"] = value["classes"].clone();
        ensure!(
            prior == value,
            "Only class selection and storage limits can change in an existing job"
        );
        if changed || active {
            return crate::ledger::expand(profile, out);
        }
    }
    let _job = lock(out)?;
    let work = out.join("work");
    let result = out.join(if keys.review { "for-review" } else { "dataset" });
    ensure!(
        jobfile.exists() || (!work.exists() && !result.exists()),
        "Choose a fresh job folder"
    );
    if jobfile.try_exists()? {
        let mut saved = read(&jobfile)?;
        if saved != value {
            apply_storage_limits(&mut saved, &value)?;
            ensure!(saved == value, "Changed job input {}", jobfile.display());
            crate::ledger::replace(&jobfile, &value)?;
        }
    } else {
        save(&jobfile, &value)?;
    }
    let selection_file = work.join("render-classes.json");
    let inputs = work.join("inputs.json");
    let targeted = !inputs.try_exists()? || read(&inputs)?.get("render_classes").is_some();
    if inputs.try_exists()? {
        ensure!(
            selection_file.try_exists()? == targeted,
            "Missing or inconsistent renderer mode"
        );
    }
    if targeted {
        fs::create_dir_all(&work)?;
        pin(&selection_file, &json!(keys.requested))?;
        if inputs.try_exists()? {
            ensure!(
                read(&inputs)?["render_classes"] == json!(keys.requested),
                "Changed renderer inputs"
            );
        }
    } else if keys.measured.is_empty() {
        keys.measured = selection(&["*".into()])?.measured;
    }
    if keys.review {
        ensure!(
            !work.join("inputs.json").exists() || work.join("review-targets.json").exists(),
            "Resume the original review job in its original Studio"
        );
    }
    if result.try_exists()? {
        if keys.review {
            ensure!(
                read(&result.join("review-classes.json"))? == json!(keys.requested),
                "Review selection changed"
            )
        }
        let report = read(&result.join("report.json"))?;
        ensure!(
            report.get("render_classes").cloned() == targeted.then(|| json!(keys.requested)),
            "Changed renderer receipt"
        );
        ensure!(
            read(&result.join("classes.json"))? == json!(keys.measured),
            "Changed export"
        );
        let masks = || crate::mask_check::verify_stage(&result, out);
        let verified = if draw && !keys.review {
            masks()?;
            dataset::verify(&result, true)?
        } else {
            crate::mask_check::alongside(masks, || dataset::verify(&result, false))?
        };
        ensure!(verified["size"] == job.size, "Changed export");
        return Ok(result);
    }
    fs::create_dir_all(&work)?;
    if keys.review {
        pin(&work.join("review-targets.json"), &json!(keys.requested))?;
    }
    if out.join("pause.request").try_exists()? {
        fs::remove_file(out.join("pause.request"))?;
    }
    let _render = lock(&root.join("Studio/render"))?;
    if job.build != "installed" {
        archive::verify(&root, &job.build)?;
    }
    let (_, source) = archive::doctor(&root, &job.build)?;
    ensure!(
        profiles()?
            .into_iter()
            .any(|(b, c)| source["build"] == b && source["client"] == c),
        "Unsupported renderer profile"
    );
    ensure!(
        keys.extras.is_empty() || (source["client"] == 6965 && source["build"] == 27678042),
        "Unsupported objectives"
    );
    let roster = json_output(native(&root, &job.build)?.args(["roster", "--targets"]))?;
    let base: Vec<String> = serde_json::from_str(include_str!("../../studio/classes.json"))?;
    ensure!(
        roster["order"] == json!(base)
            && base.iter().all(|k| roster["names"][k].is_string())
            && roster["client"] == source["client"]
            && roster["build"] == source["build"],
        "Changed target catalogue"
    );
    let mut ids: BTreeSet<_> = job.matches.iter().copied().collect();
    ids.extend(studio::import(
        &root,
        &job.build,
        &job.files,
        job.budget_gib,
    )?);
    ensure!(
        job.validation
            .iter()
            .chain(&job.test)
            .all(|m| ids.contains(m))
            && job
                .views
                .keys()
                .chain(job.plans.keys())
                .all(|k| ids.iter().any(|m| m.to_string() == *k)),
        "Extra match in profile"
    );
    let library = local(&root)?;
    let mut recordings = BTreeMap::new();
    for mid in ids {
        let r = library
            .iter()
            .find(|r| r.match_id == mid)
            .context("Replay missing from library")?;
        ensure!(
            source["client"] == r.client
                && sha(&root.join(format!("library/{mid}/{mid}.dem")))? == r.sha256,
            "Recording changed or wrong version"
        );
        recordings.insert(mid, r.sha256.clone());
    }
    let mut stamp = json!({"source":source,"recordings":recordings});
    if targeted {
        stamp["render_classes"] = json!(keys.requested);
    }
    pin(&inputs, &stamp)?;
    let stage = tempfile::tempdir_in(out)?;
    let mut export = dest
        .map(|_| Export::new(stage.path(), keys.measured.clone(), job.size))
        .transpose()?;
    let matches: Vec<_> = recordings
        .iter()
        .map(|(&mid, digest)| Match {
            root: &root,
            work: &work,
            job: &job,
            keys: &keys,
            needs,
            targeted,
            source: &source,
            mid,
            digest,
            split: if job.validation.contains(&mid) {
                "val"
            } else if job.test.contains(&mid) {
                "test"
            } else {
                "train"
            },
        })
        .collect();
    for m in &matches {
        m.events(export.as_mut())?;
    }
    for m in &matches {
        m.fights(export.as_mut())?;
    }
    if let Some(export) = export {
        ensure!(
            archive::doctor(&root, &job.build)?.1 == source,
            "Game updated during capture"
        );
        export.retain_empty_holds(out)?;
        export.finish(
            &source,
            keys.review.then_some(&keys.requested),
            targeted.then_some(&keys.requested),
        )?;
        dataset::verify(stage.path(), draw && !keys.review)?;
        crate::mask_check::verify_stage(stage.path(), out)?;
        fs::rename(stage.path(), &result)?;
    }
    Ok(result)
}

#[test]
fn limited_training_views_include_the_missing_class() -> Result<()> {
    let mut job: Job = serde_json::from_value(studio::defaults(&[1]))?;
    let rare = "neutral_bookmoth";
    let common = "trooper_melee_amber";
    let keys = vec![common.into(), rare.into()];
    let mut views = (0..8)
        .map(|zone| json!({"tick":3000 + zone * 128, "zone":zone,"class":common,"rays":[12,12]}))
        .collect::<Vec<_>>();
    views.push(json!({"tick":5000,"zone":5,"class":rare,"rays":[0,15]}));
    views.push(json!({"tick":5200,"zone":6,"class":rare,"rays":[15,15]}));
    let views: Vec<View> = serde_json::from_value(json!(views))?;
    let ranked = BTreeSet::from_iter(0..8);
    let needs = Deficits::from([(common.into(), 1), (rare.into(), 100)]);
    let picked = choose(false, &views, &job, 1, &keys, ranked.clone(), &needs)?;
    assert!(
        picked.contains(&9),
        "The only clear Bookmoth was dropped: {picked:?}"
    );
    assert!(!picked.contains(&8));
    assert_eq!(picked.len(), 8);
    assert_eq!(picked[0], 9);
    assert_eq!(
        choose(
            false,
            &views,
            &job,
            1,
            &keys,
            ranked.clone(),
            &Deficits::new()
        )?,
        (0..8).collect::<Vec<_>>()
    );
    job.views.insert("1".into(), vec![5, 0]);
    assert_eq!(
        choose(false, &views, &job, 1, &keys, ranked, &needs)?,
        [5, 0]
    );
    Ok(())
}

#[test]
fn missing_targets_in_the_background_must_be_clear_and_stable() -> Result<()> {
    let mut job: Job = serde_json::from_value(studio::defaults(&[1]))?;
    job.max_views = 1;
    let common = "hero_6";
    let rare = "neutral_bookmoth";
    let keys = vec![common.into(), rare.into()];
    let needs = Deficits::from([(rare.into(), 42)]);
    let mut rows = vec![json!({"class":common,"zone":0,"tick":3000,"rays":[6,20]})];
    for (i, (clear, changing, scope)) in [
        (0, false, true),
        (24, true, true),
        (24, false, false),
        (24, false, true),
    ]
    .into_iter()
    .enumerate()
    {
        rows.push(json!({"class":common,"zone":i+1,"tick":4000+i*128,"rays":[32,34],
             "bystanders":[{"class":rare,"clear":clear,"transitioning":changing,"class_in_scope":scope}]}));
    }
    let views = serde_json::from_value::<Vec<View>>(json!(rows))?;
    assert_eq!(
        choose(
            false,
            &views,
            &job,
            1,
            &keys,
            BTreeSet::from([0, 1, 2, 3]),
            &needs
        )?,
        [4]
    );
    let dir = tempfile::tempdir()?;
    let file = dir.path().join("cameras-1.json");
    assert_eq!(camera_needs(&file, &needs, &keys)?, needs);
    save(&file, &json!({"ids":[4],"training_deficits":needs}))?;
    assert_eq!(
        camera_needs(&file, &Deficits::from([(common.into(), 100)]), &keys)?,
        needs
    );
    assert!(camera_needs(&file, &needs, &[common.into()]).is_err());
    let old = dir.path().join("cameras-2.json");
    save(&old, &json!({"ids":[0]}))?;
    assert!(camera_needs(&old, &needs, &keys)?.is_empty());
    Ok(())
}

#[test]
fn automatic_class_ids_match_the_full_catalogue() -> Result<()> {
    let measured: Vec<_> = studio::entities()
        .iter()
        .filter(|r| r.2)
        .map(|r| r.0.clone())
        .collect();
    assert_eq!(selection(&["all".into()])?.requested, measured);
    let subset = selection(&["hero_52".into(), "hero_1".into()])?;
    assert_eq!(subset.measured, ["hero_1", "hero_52"]);
    assert!(!subset.review);
    assert!(selection(&["hero_1".into(), "unknown_class".into()]).is_err());
    Ok(())
}

#[test]
fn selection_and_spacing() -> Result<()> {
    let all = selection(&["everything".into()])?;
    assert!(all.review);
    let mut cmd = Command::new("replaylab");
    render_args(&mut cmd, &all.requested, Path::new("filter folder"));
    assert_eq!(
        cmd.get_args().collect::<Vec<_>>(),
        [
            Path::new("--render-class-file").as_os_str(),
            Path::new("filter folder")
                .join("render-classes.json")
                .as_os_str()
        ]
    );
    assert_eq!(all.requested.len(), studio::entities().len());
    assert_eq!(all.measured, selection(&["all".into()])?.measured);
    assert!(selection(&["deadhead".into(), "deadhead".into()]).is_err());
    let mut job: Job = serde_json::from_value(studio::defaults(&[1]))?;
    let views: Vec<_> = [(100, 1), (101, 1), (200, 1), (100, 2), (300, 2)]
        .into_iter()
        .map(|(tick, zone)| View {
            tick,
            class: "hero_1".into(),
            zone: json!(zone),
            rays: vec![1, 1],
            bystanders: None,
        })
        .collect();
    let ranked = BTreeSet::from([3]);
    assert_eq!(
        choose(
            false,
            &views,
            &job,
            1,
            &all.measured,
            ranked.clone(),
            &Deficits::new()
        )?,
        [3, 4, 2, 0]
    );
    job.views.insert("1".into(), vec![1, 1]);
    assert!(
        choose(
            false,
            &views,
            &job,
            1,
            &all.measured,
            ranked,
            &Deficits::new()
        )
        .is_err()
    );
    Ok(())
}

#[test]
fn same_tick_can_cover_two_missing_classes() -> Result<()> {
    let mut job: Job = serde_json::from_value(studio::defaults(&[1]))?;
    job.max_views = 2;
    let keys = ["trooper_melee_amber", "hero_1", "neutral_bookmoth"].map(String::from);
    let views: Vec<View> = serde_json::from_value(json!([
        {"tick":3000,"zone":0,"class":keys[0],"rays":[12,12]},
        {"tick":4000,"zone":1,"class":keys[1],"rays":[12,12]},
        {"tick":4000,"zone":2,"class":keys[2],"rays":[12,12]}
    ]))?;
    let needs = Deficits::from([(keys[1].clone(), 2), (keys[2].clone(), 1)]);
    assert_eq!(
        choose(true, &views, &job, 1, &keys, BTreeSet::new(), &needs)?,
        [1, 0]
    );
    assert_eq!(
        choose(false, &views, &job, 1, &keys, BTreeSet::new(), &needs)?,
        [1, 2]
    );
    assert_eq!(
        choose(
            false,
            &views,
            &job,
            1,
            &keys,
            BTreeSet::new(),
            &Deficits::new()
        )?,
        [0, 1]
    );
    Ok(())
}

#[test]
fn interrupted_wave_can_change_storage_limits_only() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let out = tmp.path().join("wave");
    fs::create_dir(&out)?;
    let mut config = studio::defaults(&[20]);
    config["classes"] = json!(["hero_1"]);
    let file = out.join("job.json");
    save(&file, &config)?;
    let profile = tmp.path().join("profile.json");
    config["budget_gib"] = json!(70);
    config["reserve_gib"] = json!(3);
    save(&profile, &config)?;
    fs::create_dir_all(out.join("work"))?;
    save(&out.join("work/render-classes.json"), &json!(["hero_6"]))?;
    let err = execute(&profile, Some(&out), true).unwrap_err();
    assert!(err.to_string().contains("render-classes.json"), "{err}");
    assert_eq!(read(&file)?, config);
    config["start"] = json!(123);
    crate::ledger::replace(&profile, &config)?;
    assert!(
        execute(&profile, Some(&out), true)
            .unwrap_err()
            .to_string()
            .contains("job.json")
    );
    Ok(())
}
