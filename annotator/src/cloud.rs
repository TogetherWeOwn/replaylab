//! User-driven Platform operations. No connection or polling at application startup.
use crate::{
    data, library,
    platform::{self, Manifest},
    platform_http::{NotFound, Transport, storage_headers},
};
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::{
    fs,
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
};

pub fn state_dir() -> Result<PathBuf> {
    Ok(PathBuf::from(
        std::env::var_os("LOCALAPPDATA")
            .filter(|v| !v.is_empty())
            .context("Missing Windows local application data")?,
    )
    .join("ReplayLab/Platform"))
}

fn slug(s: &str) -> bool {
    (1..=128).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}
fn field<'a>(v: &'a Value, k: &str) -> Result<&'a str> {
    v[k].as_str()
        .filter(|s| slug(s))
        .context("Missing or invalid Platform identifier")
}
pub fn account(api: &dyn Transport) -> Result<String> {
    Ok(field(&api.api("account/summary", None)?, "username")?.to_owned())
}

fn send_file(api: &dyn Transport, file: &Path, id: &str) -> Result<Value> {
    let size = fs::metadata(file)?.len();
    let signed = api.api(
        "upload/signed-url",
        Some(json!({
            "assetType": "datasets", "assetId": id, "filename": "dataset.zip",
            "contentType": "application/zip", "totalBytes": size
        })),
    )?;
    let session = field(&signed, "sessionId")?;
    let mut complete = json!({"sessionId":session});
    if let Some(mp) = signed.get("multipart") {
        let chunk = mp["partSize"]
            .as_u64()
            .filter(|n| *n > 0)
            .context("Invalid part size")?;
        let parts = mp["parts"].as_array().context("Missing parts")?;
        ensure!(
            parts.len() as u64 == size.div_ceil(chunk) && signed.get("uploadUrl").is_none(),
            "Incorrect part count"
        );
        let mut tags = vec![];
        for (i, p) in parts.iter().enumerate() {
            ensure!(p["partNumber"] == i + 1, "Unexpected part order");
            let url = p["url"].as_str().context("Missing part URL")?;
            let headers = storage_headers(url, &json!({}))?;
            let mut reader = fs::File::open(file)?;
            let offset = chunk * i as u64;
            reader.seek(SeekFrom::Start(offset))?;
            let len = chunk.min(size - offset);
            let tag = api
                .put(url, headers, Box::new(reader.take(len)), len)?
                .filter(|s| !s.is_empty())
                .context("Missing part ETag")?;
            tags.push(json!({"partNumber":i+1,"etag":tag}));
        }
        complete["parts"] = json!(tags);
    } else {
        let url = signed["uploadUrl"].as_str().context("Missing upload URL")?;
        let headers = storage_headers(url, &signed["headers"])?;
        ensure!(
            headers
                .get("content-type")
                .is_some_and(|s| s == "application/zip"),
            "Invalid ZIP content type"
        );
        api.put(url, headers, Box::new(fs::File::open(file)?), size)?;
    }
    let done = api.api("upload/complete", Some(complete))?;
    ensure!(
        done["success"] == true
            && done["file"]["size"] == size
            && done["file"]["contentType"] == "application/zip",
        "Upload completion mismatch"
    );
    Ok(json!({"sessionId":session}))
}

#[derive(Clone, PartialEq, Eq)]
pub struct Form {
    pub owner: String,
    pub folder: PathBuf,
    pub dataset: String,
    pub project: String,
    pub model: String,
    pub gpu: String,
    pub weights: String,
    pub epochs: u32,
    pub imgsz: u32,
    pub batch: u32,
}
impl Default for Form {
    fn default() -> Self {
        Self {
            owner: String::new(),
            folder: PathBuf::new(),
            dataset: String::new(),
            project: String::new(),
            model: String::new(),
            gpu: "rtx-4090".into(),
            weights: "yolo26n.pt".into(),
            epochs: 100,
            imgsz: 640,
            batch: 16,
        }
    }
}
#[derive(PartialEq)]
pub struct Quote {
    pub form: Form,
    request: Value,
    dataset: Value,
    revision: String,
    estimate: Value,
    pub billing: String,
}
pub enum Action {
    Prepare,
    Upload,
    Check,
    Estimate,
    Start(Box<Quote>),
    Monitor,
}
pub enum Outcome {
    Message(String),
    Estimated(Box<Quote>),
}

pub struct Session<'a> {
    pub api: &'a dyn Transport,
    pub state: &'a Path,
    pub form: &'a Form,
}
impl Session<'_> {
    fn dataset_path(&self) -> String {
        format!("datasets/{}/{}", self.form.owner, self.form.dataset)
    }
    fn model_path(&self) -> Result<String> {
        let f = self.form;
        ensure!(
            slug(&f.project) && slug(&f.model),
            "Enter project and model slugs"
        );
        Ok(format!("models/{}/{}/{}", f.owner, f.project, f.model))
    }
    fn prepare_resource(
        &self,
        path: &str,
        resource: &str,
        name: &str,
        body: Value,
    ) -> Result<Value> {
        let (response, created) = match self.api.api(path, None) {
            Ok(existing) => (existing, None),
            Err(error) if error.is::<NotFound>() => {
                let new = self.api.api(&format!("{resource}s"), Some(body))?;
                ensure!(
                    new["owner"] == self.form.owner
                        && new["project"] == self.form.project
                        && new[resource] == name,
                    "Platform chose a different {resource} name. Check the workspace before continuing"
                );
                let id = field(&new, "id")?.to_owned();
                (self.api.api(path, None)?, Some(id))
            }
            Err(other) => return Err(other),
        };
        let record = &response[resource];
        let id = field(record, "id")?;
        ensure!(
            created.as_ref().is_none_or(|v| v == id)
                && record["owner"] == self.form.owner
                && record["project"] == self.form.project
                && record[resource] == name,
            "The requested {resource} identity could not be verified"
        );
        Ok(record.clone())
    }
    fn prepare(&self) -> Result<Outcome> {
        let f = self.form;
        let model_path = self.model_path()?;
        ensure!(
            f.project.len() <= 100 && f.model.len() <= 100,
            "Project and model names must be at most 100 characters"
        );
        let project = self.prepare_resource(
            &format!("projects/{}/{}", f.owner, f.project),
            "project",
            &f.project,
            json!({"owner": f.owner, "project": f.project, "name": f.project, "visibility":"private"}),
        )?;
        ensure!(
            project["visibility"] == "private" && project["archived"] != true,
            "Choose a private, active project"
        );
        let model = self.prepare_resource(
            &model_path,
            "model",
            &f.model,
            json!({"owner": f.owner, "project": f.project, "model": f.model, "name": f.model, "task": "detect"}),
        )?;
        ensure!(model["task"] == "detect", "Choose a detection model");
        Ok(Outcome::Message(format!(
            "Verified private project and detection model {}/{}/{}. No training started.",
            f.owner, f.project, f.model
        )))
    }
    fn binding(&self) -> PathBuf {
        self.state.join(format!(
            "{}.json",
            data::hash(self.dataset_path().as_bytes())
        ))
    }
    fn upload(&self) -> Result<Outcome> {
        let f = self.form;
        ensure!(
            !self.binding().try_exists()?,
            "Already linked. Check the existing dataset or choose another slug"
        );
        let tmp = tempfile::tempdir()?;
        let zip = tmp.path().join("dataset.zip");
        let m = platform::archive(&f.folder, &zip)?;
        let created = self.api.api(
            "datasets",
            Some(json!({
                "owner": f.owner, "dataset": f.dataset, "name": f.dataset,
                "task": "detect", "format": "yolo", "visibility": "private",
                "classNames": m.classes, "metadata": {"replaylabFingerprint": m.fingerprint}
            })),
        )?;
        let id = field(&created, "id")?;
        ensure!(
            created["owner"] == f.owner && created["dataset"] == f.dataset,
            "Wrong dataset created"
        );
        // A compact 201 is only an identifier. Read back the workspace resource
        // before asking storage for any capability. Reject contradictory echoes.
        let expected = json!({"id":id,"owner":f.owner,"dataset":f.dataset,
            "task":"detect","visibility":"private","classNames":m.classes});
        let verify = |d: &Value| -> Result<()> {
            ensure!(
                expected
                    .as_object()
                    .unwrap()
                    .iter()
                    .all(|(k, v)| d[k] == *v)
                    && d["metadata"]["replaylabFingerprint"] == m.fingerprint
                    && d.get("format").is_none_or(|v| v == "yolo")
                    && d.get("name").is_none_or(|v| v == &f.dataset),
                "Private detection dataset and evidence could not be verified"
            );
            Ok(())
        };
        if [
            "visibility",
            "task",
            "classNames",
            "metadata",
            "name",
            "format",
        ]
        .iter()
        .any(|k| created.get(*k).is_some())
        {
            verify(&created)?;
        }
        let current = self.api.api(&self.dataset_path(), None)?;
        verify(&current["dataset"])?;
        let body = send_file(self.api, &zip, id)?;
        let ingest = self
            .api
            .api(&format!("{}/ingest", self.dataset_path()), Some(body))?;
        ensure!(
            matches!(
                ingest["status"].as_str(),
                Some("queued" | "processing" | "ready")
            ) && field(&ingest, "jobId").is_ok(),
            "Ingest not acknowledged"
        );
        library::save(
            &self.binding(),
            &json!({"owner":f.owner,"dataset":f.dataset,"id":id,"fingerprint":m.fingerprint}),
        )?;
        self.check(&m)
    }
    fn remote(&self, m: &Manifest) -> Result<Option<Value>> {
        let f = self.form;
        let binding = library::read(&self.binding())
            .context("No local upload binding for this workspace and dataset")?;
        let id = field(&binding, "id")?;
        ensure!(
            binding["owner"] == f.owner
                && binding["dataset"] == f.dataset
                && binding["fingerprint"] == m.fingerprint,
            "Local dataset or workspace changed"
        );
        let response = self.api.api(&self.dataset_path(), None)?;
        let d = &response["dataset"];
        ensure!(
            d["id"] == id
                && d["owner"] == f.owner
                && d["dataset"] == f.dataset
                && d["task"] == "detect"
                && d["visibility"] == "private",
            "Remote dataset identity or privacy changed"
        );
        match d["status"].as_str() {
            Some("queued" | "processing") => return Ok(None),
            Some("ready") => (),
            _ => bail!("Dataset failed or status unknown"),
        }
        let splits = &d["splits"];
        ensure!(
            d["metadata"]["replaylabFingerprint"] == m.fingerprint
                && d["classNames"] == json!(m.classes)
                && d["imageCount"] == m.counts.iter().sum::<usize>()
                && d["annotationCount"] == m.annotations
                && splits["labeled"] == m.labeled
                && ["train", "val", "test"]
                    .iter()
                    .zip(m.counts)
                    .all(|(s, n)| splits[*s] == n)
                && splits.as_object().is_some_and(|o| o
                    .keys()
                    .all(|k| matches!(k.as_str(), "train" | "val" | "test" | "labeled"))),
            "Remote fingerprint, classes, annotations or splits differ"
        );
        let stamp = d["updatedAt"]
            .as_str()
            .filter(|s| !s.is_empty())
            .context("Missing dataset revision")?;
        let revision = self.state.join(format!(
            "{}.revision",
            data::hash(self.dataset_path().as_bytes())
        ));
        let current = json!([id, m.fingerprint, stamp]);
        if !revision.try_exists()? {
            library::save(&revision, &current)?;
        }
        ensure!(
            library::read(&revision)? == current,
            "Remote dataset changed since verification"
        );
        Ok(Some(current))
    }
    fn check(&self, m: &Manifest) -> Result<Outcome> {
        Ok(Outcome::Message(if self.remote(m)?.is_some() {
            format!(
                "Verified private dataset · {} classes · train {} / val {} / test {} · {}",
                m.classes.len(),
                m.counts[0],
                m.counts[1],
                m.counts[2],
                &m.fingerprint[..12]
            )
        } else {
            "Ingest processing. Check again before estimating.".into()
        }))
    }
    fn request(&self) -> Result<Value> {
        let f = self.form;
        ensure!(
            slug(&f.gpu)
                && f.weights.strip_suffix(".pt").is_some_and(slug)
                && f.epochs > 0
                && f.imgsz > 0
                && f.batch > 0,
            "Invalid training settings"
        );
        let response = self.api.api(&self.model_path()?, None)?;
        let model = &response["model"];
        ensure!(
            model["task"] == "detect"
                && model["owner"] == f.owner
                && model["project"] == f.project
                && model["model"] == f.model,
            "Model identity or task mismatch"
        );
        Ok(json!({
            "modelId": field(model,"id")?, "gpuType": f.gpu,
            "trainArgs": {
                "model": f.weights, "data": format!("ul://{}/datasets/{}",f.owner,f.dataset),
                "epochs": f.epochs, "imgsz": f.imgsz, "batch": f.batch
            }
        }))
    }
    fn train(&self, approval: Option<Box<Quote>>) -> Result<Outcome> {
        let f = self.form;
        if let Some(q) = &approval {
            ensure!(q.form == *f, "Settings changed. Estimate again");
        }
        let m = platform::inspect(&f.folder)?;
        let dataset = self.remote(&m)?.context("Dataset still processing")?;
        let request = self.request()?;
        let marker = self.state.join(format!(
            "{}.start",
            data::hash(self.model_path()?.as_bytes())
        ));
        let revision = if marker.try_exists()? {
            let last = library::read(&marker)?;
            ensure!(
                last["accepted"] == true,
                "Uncertain previous start. Monitor the model before any further action"
            );
            field(&last, "revision")?.to_owned()
        } else {
            String::new()
        };
        if let Some(q) = approval {
            ensure!(
                q.dataset == dataset && q.request == request && q.revision == revision,
                "Request changed. Estimate again"
            );
            let fresh = self
                .api
                .api("training/start/estimate", Some(request.clone()))?;
            ensure!(
                q.estimate == fresh,
                "Estimate changed. Review a new estimate before starting"
            );
            // Publish a durable pending marker before the only billable call.
            let nonce = data::hash(format!("{:?}", std::time::SystemTime::now()).as_bytes());
            let mut pending = tempfile::NamedTempFile::new_in(self.state)?;
            serde_json::to_writer(&mut pending, &json!({"accepted":false,"revision":nonce}))?;
            pending.as_file().sync_all()?;
            pending.persist(&marker)?;
            let response = self
                .api
                .api("training/start", Some(request.clone()))
                .context("Start uncertain. Do not retry. Monitor this model")?;
            ensure!(
                response["modelId"] == request["modelId"]
                    && response["gpuType"] == f.gpu
                    && response["status"] == "starting",
                "Unconfirmed start. Monitor this model"
            );
            let mut accepted = tempfile::NamedTempFile::new_in(self.state)?;
            serde_json::to_writer(&mut accepted, &json!({"accepted":true,"revision":nonce}))?;
            accepted.as_file().sync_all()?;
            accepted.persist(&marker)?;
            return Ok(Outcome::Message(
                "Start accepted. Check training for progress.".into(),
            ));
        }
        let estimate = self
            .api
            .api("training/start/estimate", Some(request.clone()))?;
        let payer = field(&estimate, "payer")?;
        ensure!(
            payer == f.owner && estimate["gpuType"] == f.gpu,
            "Payer or GPU mismatch"
        );
        let cents = estimate["billing"]["estimatedCostCents"]
            .as_u64()
            .context("Missing billing estimate")?;
        let price = estimate["estimatedCost"]["pricePerHour"]
            .as_f64()
            .filter(|v| *v >= 0.)
            .context("Missing hourly rate")?;
        let replaces = estimate["replacesResults"]
            .as_bool()
            .context("Missing replacement policy")?;
        let billing = format!(
            "Payer {payer} · estimate ${}.{:02} · ${price:.2}/hour · {}\nActual charges depend on duration and can exceed this estimate.",
            cents / 100,
            cents % 100,
            if replaces {
                "Starting clears previous results!"
            } else {
                "No results replaced"
            }
        );
        Ok(Outcome::Estimated(Box::new(Quote {
            form: f.clone(),
            request,
            dataset,
            revision,
            estimate,
            billing,
        })))
    }
    pub fn run(&self, action: Action) -> Result<Outcome> {
        ensure!(
            account(self.api)? == self.form.owner,
            "Connected workspace changed"
        );
        if matches!(action, Action::Monitor) {
            let response = self
                .api
                .api(&format!("{}/training", self.model_path()?), None)?;
            let job = &response["job"];
            ensure!(!job.is_null(), "No training job reported");
            let status = field(job, "status")?;
            ensure!(
                matches!(
                    status,
                    "queued"
                        | "starting"
                        | "running"
                        | "training"
                        | "completed"
                        | "failed"
                        | "cancelled"
                        | "canceled"
                        | "stopped"
                        | "pending"
                        | "paused"
                        | "finished"
                ),
                "Unknown training status"
            );
            let epoch = job["epoch"]
                .as_u64()
                .map(|n| format!(" · epoch {n}"))
                .unwrap_or_default();
            return Ok(Outcome::Message(format!("Training {status}{epoch}")));
        }
        if !matches!(action, Action::Prepare) {
            let name = &self.form.dataset;
            ensure!(
                slug(name)
                    && name.len() <= 100
                    && name
                        .bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
                    && self.form.folder.is_dir(),
                "Choose an export and a lowercase dataset slug"
            );
        }
        fs::create_dir_all(self.state)?;
        let lock = fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(self.state.join("operations.lock"))?;
        fs2::FileExt::try_lock_exclusive(&lock).context("Another Platform operation is running")?;
        match action {
            Action::Prepare => self.prepare(),
            Action::Upload => self.upload(),
            Action::Check => self.check(&platform::inspect(&self.form.folder)?),
            Action::Estimate => self.train(None),
            Action::Start(q) => self.train(Some(q)),
            Action::Monitor => unreachable!(),
        }
    }
}

#[cfg(test)]
#[path = "cloud_tests.rs"]
mod tests;
