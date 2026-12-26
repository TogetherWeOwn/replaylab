use super::*;
use reqwest::header::HeaderMap;
use std::cell::{Cell, RefCell};
use tempfile::TempDir;

#[derive(Default)]
struct Fake {
    calls: RefCell<Vec<(String, Option<Value>)>>,
    project: RefCell<Option<Value>>,
    model: RefCell<Option<Value>>,
    rename: Cell<bool>,
    remote: RefCell<Value>,
    multipart: Cell<bool>,
    compact: Cell<bool>,
    replaced_model: Cell<bool>,
    change: RefCell<Option<(&'static str, Value)>>,
    puts: Cell<usize>,
    uploaded: RefCell<Vec<u8>>,
    archives: RefCell<Vec<Vec<u8>>>,
    settle_after_wait: Cell<bool>,
    fail: Cell<&'static str>,
    cents: Cell<u64>,
}
impl Fake {
    fn count(&self, path: &str) -> usize {
        self.calls
            .borrow()
            .iter()
            .filter(|(p, _)| p == path)
            .count()
    }
}
impl Transport for Fake {
    fn wait_for_ingest(&self, _: u32) -> bool {
        if self.settle_after_wait.replace(false) {
            self.remote.borrow_mut()["status"] = json!("ready");
            return true;
        }
        false
    }

    fn api(&self, path: &str, body: Option<Value>) -> Result<Value> {
        self.calls.borrow_mut().push((path.into(), body.clone()));
        if self.fail.get() == path {
            bail!("Simulated timeout")
        }
        let b = body.unwrap_or_default();
        Ok(match path {
            "account/summary" => json!({"username":"lab"}),
            "storage" => json!({"usage":{"storage":{"current":1000,
                "limit":if self.fail.get()=="quota" {1024} else {200_000}}}}),
            "projects/lab/private" => {
                let p = self.project.borrow();
                json!({"project":p.as_ref().ok_or(NotFound)?})
            }
            "projects" => {
                assert_eq!(
                    b,
                    json!({"owner":"lab","project":"private","name":"private","visibility":"private"})
                );
                let record =
                    json!({"owner":"lab","project":"private","visibility":"private","id":"p1"});
                assert!(self.project.replace(Some(record)).is_none());
                json!({"owner":"lab","project":"private","id":"p1"})
            }
            "models/lab/private/new" => {
                let m = self.model.borrow();
                json!({"model":m.as_ref().ok_or(NotFound)?})
            }
            "models" => {
                assert_eq!(
                    b,
                    json!({"owner":"lab","project":"private","model":"new","name":"new","task":"detect"})
                );
                let slug = if self.rename.get() { "new-2" } else { "new" };
                let record = json!({"id":"m1","task":"detect","owner":"lab","project":"private","model":slug});
                assert!(self.model.replace(Some(record.clone())).is_none());
                json!({"id":"m1","owner":"lab","project":"private","model":slug})
            }
            "datasets" => {
                assert_eq!(b["visibility"], "private");
                assert_eq!(b["task"], "detect");
                let mut d = self.remote.borrow_mut();
                *d = json!({"owner":"lab","dataset":"demo","id":"d1","visibility":"private","task":"detect","classNames":b["classNames"],"metadata":b["metadata"],"status":"processing","updatedAt":"t1","splits":{"train":1,"val":1,"test":0,"labeled":2},"annotationCount":2,"imageCount":2});
                if let Some((key, value)) = self.change.borrow().as_ref() {
                    if value.is_null() {
                        d.as_object_mut().unwrap().remove(*key);
                    } else {
                        d[key] = value.clone();
                    }
                }
                if self.compact.get()
                    || self
                        .change
                        .borrow()
                        .as_ref()
                        .is_some_and(|(k, _)| *k == "id")
                {
                    json!({"owner":"lab","dataset":"demo","id":"d1","region":"us"})
                } else {
                    d.clone()
                }
            }
            "upload/signed-url" => {
                assert_eq!(b["assetId"], "d1");
                self.uploaded.borrow_mut().clear();
                if self.multipart.get() {
                    json!({"sessionId":"session_1","multipart":{"partSize":b["totalBytes"].as_u64().unwrap()/2+1,"parts":[{"partNumber":1,"url":"https://s3.amazonaws.com/1?sig=private"},{"partNumber":2,"url":"https://s3.amazonaws.com/2?sig=private"}]}})
                } else {
                    json!({"sessionId":"session_1","uploadUrl":"https://s3.amazonaws.com/path?sig=private","headers":{"Content-Type":"application/zip","If-None-Match":"*"}})
                }
            }
            "upload/complete" => {
                assert_eq!(b["sessionId"], "session_1");
                if self.multipart.get() {
                    assert_eq!(
                        b["parts"],
                        json!([{"partNumber":1,"etag":"tag1"},{"partNumber":2,"etag":"tag2"}])
                    )
                }
                json!({"success":true,"file":{"size":self.uploaded.borrow().len(),"contentType":"application/zip"}})
            }
            "datasets/lab/demo/ingest" => {
                let mut archives = self.archives.borrow_mut();
                if self.count("storage") != 0 {
                    let split = ["train", "val"][archives.len()];
                    assert_eq!(b, json!({"sessionId":"session_1","targetSplit":split}));
                } else {
                    assert_eq!(b, json!({"sessionId":"session_1"}));
                }
                archives.push(self.uploaded.borrow().clone());
                if self.count("storage") != 0 {
                    let mut remote = self.remote.borrow_mut();
                    let n = archives.len();
                    remote["imageCount"] = json!(n);
                    remote["annotationCount"] = json!(n);
                    remote["splits"] = json!({"train":1,"val":n-1,"test":0,"labeled":n});
                    remote["updatedAt"] = json!(format!("stamp{n}"));
                    remote["status"] = json!(if n == 1 { "processing" } else { "ready" });
                }
                if self.fail.get() == "lost response" {
                    bail!("Lost response after ingest");
                }
                json!({"jobId":"job1","status":"queued"})
            }
            "datasets/lab/demo" => json!({"dataset":*self.remote.borrow()}),
            "models/lab/project/model" => {
                let id = if self.replaced_model.get() {
                    "m2"
                } else {
                    "m1"
                };
                json!({"model":{"id":id,"task":"detect","owner":"lab","project":"project","model":"model"}})
            }
            "training/start/estimate" => {
                json!({"payer":"lab","gpuType":"rtx-4090","estimatedCost":{"pricePerHour":0.89},"billing":{"estimatedCostCents":self.cents.get()},"replacesResults":true})
            }
            "training/start" => json!({"modelId":"m1","gpuType":"rtx-4090","status":"starting"}),
            "models/lab/project/model/training" => {
                json!({"job":{"status":"running","epoch":7,"console":["hidden-sensitive-content"]}})
            }
            _ => panic!("Unexpected call"),
        })
    }
    fn put(
        &self,
        url: &str,
        headers: HeaderMap,
        mut body: Box<dyn Read + Send>,
        size: u64,
    ) -> Result<Option<String>> {
        self.puts.set(self.puts.get() + 1);
        assert!(!headers.contains_key("authorization"));
        if !self.multipart.get() {
            assert_eq!(headers["if-none-match"], "*");
        }
        if self.fail.get() == "put" {
            bail!("Storage transfer failed")
        }
        let n = body.read_to_end(&mut self.uploaded.borrow_mut())?;
        assert_eq!(n as u64, size);
        Ok(Some(
            if url.contains("/2?") { "tag2" } else { "tag1" }.into(),
        ))
    }
}
struct Fixture {
    _root: TempDir,
    state: PathBuf,
    form: Form,
    api: Fake,
}
impl Fixture {
    fn new() -> Result<Self> {
        let root = tempfile::tempdir()?;
        let folder = root.path().join("export");
        fs::create_dir(&folder)?;
        let classes = vec!["walker".to_string(), "hero_1".to_string()];
        library::save(&folder.join("classes.json"), &json!(classes))?;
        fs::write(
            folder.join("data.yaml"),
            data::yaml(&classes, &["train", "val"].into_iter().collect()),
        )?;
        let mut lines = String::new();
        for (i, s) in ["train", "val"].iter().enumerate() {
            let image = folder.join(format!("images/{s}/a.png"));
            let label = folder.join(format!("labels/{s}/a.txt"));
            fs::create_dir_all(image.parent().unwrap())?;
            fs::create_dir_all(label.parent().unwrap())?;
            let id = format!("a{i}");
            let image = image.with_file_name(format!("{id}.png"));
            let label = label.with_file_name(format!("{id}.txt"));
            image::RgbImage::new(32 + i as u32, 32).save(&image)?;
            fs::write(&label, format!("{i} 0.5 0.5 0.1 0.1\n"))?;
            lines += &format!(
                "{}\n",
                json!({"id":id,"split":s,"match":i+1,"image":library::sha(&image)?,"labels":library::sha(&label)?,"objects":[{"class":classes[i]}]})
            );
        }
        fs::write(folder.join("audit.jsonl"), lines)?;
        let api = Fake::default();
        api.cents.set(178);
        Ok(Self {
            form: Form {
                folder,
                owner: "lab".into(),
                dataset: "demo".into(),
                project: "project".into(),
                model: "model".into(),
                ..Form::default()
            },
            state: root.path().join("state"),
            _root: root,
            api,
        })
    }
    fn run(&self, a: Action) -> Result<Outcome> {
        Session {
            form: &self.form,
            api: &self.api,
            state: &self.state,
        }
        .run(a)
    }
    fn two_parts(&self) -> Result<Outcome> {
        fs::create_dir_all(&self.state)?;
        Session {
            form: &self.form,
            api: &self.api,
            state: &self.state,
        }
        .upload(1000)
    }
    fn ready(&self) -> Result<()> {
        self.run(Action::Upload)?;
        self.api.remote.borrow_mut()["status"] = json!("ready");
        self.run(Action::Check)?;
        Ok(())
    }
    fn quote(&self) -> Result<Box<Quote>> {
        let Outcome::Estimated(q) = self.run(Action::Estimate)? else {
            panic!()
        };
        Ok(q)
    }
}

#[test]
fn command_line_upload_estimate_and_approve_exactly_once() -> Result<()> {
    use clap::Parser;
    #[derive(Parser)]
    struct Parsed {
        #[command(subcommand)]
        op: crate::cloud_cli::Command,
    }
    let f = Fixture::new()?;
    let path = f.form.folder.to_str().unwrap();
    let command = |args: &[&str]| {
        Parsed::try_parse_from(std::iter::once("cloud").chain(args.iter().copied())).map(|v| v.op)
    };
    let no_prompt = |_: &str, _: &str| -> Result<String> { panic!("Unexpected billing prompt") };
    let read = |args: &[&str]| command(args)?.execute(&f.api, &f.state, no_prompt);
    assert_eq!(read(&["account"])?, "Connected workspace lab");
    let dest = ["prepare", "lab", "private", "new"];
    assert!(read(&["prepare", "other", "private", "new"]).is_err());
    assert!(read(&["prepare", "lab", "private", "bad/name"]).is_err());
    assert_eq!(f.api.count("projects"), 0);
    for _ in 0..2 {
        assert!(read(&dest)?.contains("lab/private/new"));
    }
    assert_eq!(f.api.count("projects"), 1);
    assert_eq!(f.api.count("models"), 1);
    assert_eq!(f.api.count("projects/lab/private"), 3);
    assert_eq!(f.api.count("models/lab/private/new"), 3);
    assert_eq!(f.api.count("training/start/estimate"), 0);
    assert!(read(&["upload", path, "other", "demo"]).is_err());
    assert_eq!(f.api.count("datasets"), 0);
    read(&["upload", path, "lab", "demo"])?;
    assert_eq!(f.api.puts.get(), 1);
    f.api.remote.borrow_mut()["status"] = json!("ready");
    read(&["check", path, "lab", "demo"])?;
    let args = [
        "estimate", path, "lab", "demo", "project", "model", "--epochs", "2",
    ];
    let estimate = read(&args)?;
    assert!(
        estimate.contains("$1.78")
            && estimate.contains("2 epochs")
            && estimate.contains("clears previous results")
    );
    assert_eq!(f.api.count("training/start"), 0);
    let mut args = args;
    args[0] = "train";
    for answer in [
        "",
        "yes",
        "TRAIN lab/project/other",
        "TRAIN lab/project/model ",
    ] {
        let result = command(&args)?.execute(&f.api, &f.state, |_, _| Ok(answer.into()))?;
        assert!(result.starts_with("Cancelled"));
    }
    assert!(
        command(&args)?
            .execute(&f.api, &f.state, |_, _| bail!("Input redirected"))
            .is_err()
    );
    assert!(command(&["train", path, "lab", "demo", "project", "model", "--yes"]).is_err());
    assert!(command(&["account", "--api-key", "example"]).is_err());
    assert!(
        command(&args)?
            .execute(&f.api, &f.state, |_, phrase| {
                f.api.cents.set(502);
                Ok(phrase.to_string())
            })
            .is_err()
    );
    assert_eq!(f.api.count("training/start"), 0);
    let starts = command(&args)?.execute(&f.api, &f.state, |message, phrase| {
        assert!(
            message.contains("$5.02")
                && message.contains("lab/demo")
                && message.contains("rtx-4090")
        );
        assert_eq!(phrase, "TRAIN lab/project/model");
        Ok(format!("{phrase}\r\n"))
    })?;
    assert!(starts.contains("accepted"));
    let status = read(&["status", "lab", "project", "model"])?;
    assert!(status.contains("running") && !status.contains("hidden-sensitive"));
    assert_eq!(f.api.count("training/start"), 1);
    assert_eq!(f.api.count("datasets"), 1);
    Ok(())
}

#[test]
fn prepare_checks_private_project_and_never_uses_an_unexpected_model() -> Result<()> {
    let mut f = Fixture::new()?;
    f.form.project = "private".into();
    f.form.model = "new".into();
    f.api.fail.set("projects/lab/private");
    assert!(f.run(Action::Prepare).is_err());
    assert_eq!(f.api.count("projects"), 0);
    f.api.fail.set("");
    let project = json!({"id":"p1","owner":"lab","project":"private","visibility":"private"});
    for (field, invalid) in [
        ("owner", json!("other")),
        ("project", json!("other")),
        ("visibility", json!("public")),
        ("archived", json!(true)),
        ("visibility", Value::Null),
    ] {
        let mut p = project.clone();
        p[field] = invalid;
        f.api.project.replace(Some(p));
        assert!(f.run(Action::Prepare).is_err());
    }
    assert_eq!(f.api.count("models/lab/private/new"), 0);
    f.api.project.replace(Some(project));
    f.api.fail.set("models/lab/private/new");
    assert!(f.run(Action::Prepare).is_err());
    f.api.fail.set("");
    let model = json!({"id":"m1","task":"detect","owner":"lab","project":"private","model":"new"});
    for (field, invalid) in [
        ("model", "different"),
        ("task", "segment"),
        ("owner", "other"),
        ("project", "other"),
    ] {
        let mut m = model.clone();
        m[field] = json!(invalid);
        f.api.model.replace(Some(m));
        assert!(f.run(Action::Prepare).is_err());
    }
    assert_eq!(f.api.count("models"), 0);
    f.api.model.replace(None);
    f.api.rename.set(true);
    assert!(f.run(Action::Prepare).is_err());
    assert_eq!(f.api.count("models"), 1);
    assert_eq!(f.api.count("training/start"), 0);
    assert_eq!(f.api.count("datasets"), 0);
    Ok(())
}
#[test]
fn upload_uses_a_single_id_map_and_survives_interrupted_ingest() -> Result<()> {
    for mode in ["automatic", "processing", "lost response"] {
        let f = Fixture::new()?;
        if mode == "automatic" {
            f.api.settle_after_wait.set(true);
        } else {
            f.api.fail.set(mode);
            assert!(f.two_parts().is_err());
            assert_eq!(f.api.count("datasets/lab/demo/ingest"), 1);
            assert!(f.run(Action::Estimate).is_err());
            assert_eq!(f.api.count("training/start/estimate"), 0);
            f.api.fail.set("");
            f.api.remote.borrow_mut()["status"] = json!("ready");
        }
        let Outcome::Message(summary) = f.two_parts()? else {
            panic!()
        };
        assert!(summary.starts_with("Verified private dataset"));
        assert_eq!(f.api.count("datasets"), 1);
        assert_eq!(f.api.count("datasets/lab/demo/ingest"), 2);
        assert!(f.two_parts().is_err());
        assert_eq!(f.api.puts.get(), 2);
        assert_eq!(f.api.count("training/start"), 0);
        f.run(Action::Check)?;
        for (i, split) in ["train", "val"].iter().enumerate() {
            let archives = f.api.archives.borrow();
            let mut zip = zip::ZipArchive::new(std::io::Cursor::new(&archives[i]))?;
            assert_eq!(zip.len(), 3);
            for name in [
                format!("images/{split}/a{i}.png"),
                format!("labels/{split}/a{i}.txt"),
                "data.yaml".to_owned(),
            ] {
                let mut bytes = vec![];
                zip.by_name(&name)?.read_to_end(&mut bytes)?;
                assert_eq!(bytes, fs::read(f.form.folder.join(name))?);
            }
        }
    }
    Ok(())
}
#[test]
fn no_part_after_a_changed_class_map_split_or_short_quota() -> Result<()> {
    let f = Fixture::new()?;
    f.api.fail.set("quota");
    assert!(f.two_parts().is_err());
    assert_eq!(f.api.count("datasets"), 0);
    for (name, value) in [
        ("splits", json!({"train":0,"val":1,"test":0,"labeled":1})),
        ("annotationCount", json!(0)),
        ("classNames", json!(["hero_1", "walker"])),
        ("visibility", json!("public")),
    ] {
        let f = Fixture::new()?;
        assert!(f.two_parts().is_err());
        f.api.remote.borrow_mut()["status"] = json!("ready");
        f.api.remote.borrow_mut()[name] = value;
        assert!(f.two_parts().is_err());
        assert_eq!(f.api.puts.get(), 1);
        assert_eq!(f.api.count("datasets/lab/demo/ingest"), 1);
    }
    Ok(())
}
#[test]
fn staged_files_still_have_to_match_the_verified_wave() -> Result<()> {
    let f = Fixture::new()?;
    let plan = Plan::read(&f.form.folder, 1000)?;
    let root = &f.form.folder;
    assert_eq!(plan.only_split(0), Some("train"));
    assert_eq!(plan.only_split(1), Some("val"));
    assert!(plan.remaining_bytes(0) > plan.remaining_bytes(1));
    assert_eq!(plan.remaining_bytes(2), 0);
    fs::write(root.join("labels/val/a1.txt"), "0 0.5 0.5 0.1 0.1\n")?;
    assert!(plan.write(1, &root.join("changed.zip")).is_err());
    assert_eq!(f.api.puts.get(), 0);
    Ok(())
}
#[test]
fn the_last_lost_response_cannot_duplicate_an_upload() -> Result<()> {
    let f = Fixture::new()?;
    f.api.fail.set("lost response");
    assert!(f.run(Action::Upload).is_err());
    f.api.fail.set("");
    assert!(f.run(Action::Check).is_err());
    f.api.remote.borrow_mut()["status"] = json!("ready");
    f.run(Action::Upload)?;
    f.run(Action::Check)?;
    assert_eq!(f.api.count("datasets"), 1);
    assert_eq!(f.api.count("upload/signed-url"), 1);
    assert_eq!(f.api.count("datasets/lab/demo/ingest"), 1);
    Ok(())
}
#[test]
fn explicit_upload_processing_reuse_and_monitor() -> Result<()> {
    for multi in [false, true] {
        let f = Fixture::new()?;
        f.api.multipart.set(multi);
        assert!(f.api.calls.borrow().is_empty());
        f.run(Action::Upload)?;
        assert!(f.run(Action::Estimate).is_err());
        assert_eq!(f.api.count("training/start/estimate"), 0);
        f.api.remote.borrow_mut()["status"] = json!("ready");
        f.run(Action::Check)?;
        assert!(f.run(Action::Upload).is_err());
        assert_eq!(f.api.count("datasets"), 1);
        let zip = zip::ZipArchive::new(std::io::Cursor::new(f.api.uploaded.borrow().clone()))?;
        assert_eq!(zip.len(), 5);
        let q = f.quote()?;
        assert!(
            q.billing.contains("$1.78")
                && q.billing.contains("clears")
                && q.billing.contains("duration")
        );
        let duplicate = f.quote()?;
        assert_eq!(f.api.count("training/start"), 0);
        f.run(Action::Start(q))?;
        assert!(f.run(Action::Start(duplicate)).is_err());
        assert_eq!(f.api.count("training/start"), 1);
        let Outcome::Message(status) = f.run(Action::Monitor)? else {
            panic!()
        };
        assert_eq!(status, "Training running · epoch 7");
        let calls = f.api.calls.borrow();
        let body = |name: &str| {
            calls
                .iter()
                .find(|(k, _)| k == name)
                .unwrap()
                .1
                .clone()
                .unwrap()
        };
        assert_eq!(body("training/start"), body("training/start/estimate"));
        assert_eq!(
            body("training/start")["trainArgs"]["data"],
            "ul://lab/datasets/demo"
        );
        for file in fs::read_dir(&f.state)? {
            let s = fs::read_to_string(file?.path())?;
            assert!(
                !s.contains("private")
                    && !s.contains("session_1")
                    && !s.contains("hidden-sensitive-content")
            );
        }
    }
    Ok(())
}
#[test]
fn mismatch_blocks_billing() -> Result<()> {
    let f = Fixture::new()?;
    f.ready()?;
    for (field, v) in [
        ("id", json!("different")),
        ("status", json!("failed")),
        ("classNames", json!(["hero_1", "walker"])),
        ("splits", json!({"train":2,"val":0,"test":0,"labeled":2})),
        ("splits", json!({"train":1,"val":1,"labeled":2})),
        ("splits", json!({"train":1,"val":1,"test":0,"labeled":1})),
        ("updatedAt", json!("t2")),
        ("visibility", json!("public")),
        ("metadata", json!({})),
        ("annotationCount", json!(1)),
    ] {
        let old = f.api.remote.borrow()[field].clone();
        f.api.remote.borrow_mut()[field] = v;
        assert!(f.run(Action::Estimate).is_err(), "{field}");
        f.api.remote.borrow_mut()[field] = old;
    }
    assert_eq!(f.api.count("training/start/estimate"), 0);
    Ok(())
}
#[test]
fn approval_expires_on_changes() -> Result<()> {
    let mut f = Fixture::new()?;
    f.ready()?;
    let q = f.quote()?;
    f.form.epochs += 1;
    assert!(f.run(Action::Start(q)).is_err());
    let q = f.quote()?;
    f.api.cents.set(999);
    assert!(f.run(Action::Start(q)).is_err());
    let q = f.quote()?;
    f.form.owner = "another".into();
    assert!(f.run(Action::Start(q)).is_err());
    f.form.owner = "lab".into();
    let q = f.quote()?;
    fs::write(f.form.folder.join("labels/train/a0.txt"), "")?;
    assert!(f.run(Action::Start(q)).is_err());
    assert_eq!(f.api.count("training/start"), 0);
    Ok(())
}
#[test]
fn uncertain_start_is_durable_and_never_retried() -> Result<()> {
    let f = Fixture::new()?;
    f.ready()?;
    let first = f.quote()?;
    let second = f.quote()?;
    f.api.fail.set("training/start");
    assert!(f.run(Action::Start(first)).is_err());
    f.api.fail.set("");
    assert!(f.run(Action::Start(second)).is_err());
    assert!(f.run(Action::Estimate).is_err());
    f.run(Action::Monitor)?;
    assert_eq!(f.api.count("training/start"), 1);
    Ok(())
}
#[test]
fn storage_failures_never_ingest_or_disclose_url() -> Result<()> {
    for stage in ["put", "upload/complete"] {
        let f = Fixture::new()?;
        f.api.fail.set(stage);
        let Err(e) = f.run(Action::Upload) else {
            panic!()
        };
        assert!(!format!("{e:#}").contains("sig=private"));
        assert_eq!(f.api.count("datasets/lab/demo/ingest"), 0);
    }
    assert!(
        storage_headers(
            "https://s3.amazonaws.com/a",
            &json!({"Authorization":"forbidden"})
        )
        .is_err()
    );
    assert!(storage_headers("http://s3.amazonaws.com/a", &json!({})).is_err());
    assert!(storage_headers("https://s3.amazonaws.com.invalid/a", &json!({})).is_err());
    Ok(())
}

#[test]
fn retraining_revalidates_current_content_and_remote_identity() -> Result<()> {
    let f = Fixture::new()?;
    f.ready()?;
    let q = f.quote()?;
    f.api.remote.borrow_mut()["id"] = json!("d2");
    assert!(f.run(Action::Start(q)).is_err());
    f.api.remote.borrow_mut()["id"] = json!("d1");
    let q = f.quote()?;
    f.run(Action::Start(q))?;
    let q = f.quote()?;
    let label = f.form.folder.join("labels/train/a0.txt");
    fs::write(&label, "0 0.3 0.3 0.1 0.1\n")?;
    let audit = f.form.folder.join("audit.jsonl");
    let mut rows = fs::read_to_string(&audit)?
        .lines()
        .map(serde_json::from_str)
        .collect::<serde_json::Result<Vec<Value>>>()?;
    rows[0]["labels"] = json!(library::sha(&label)?);
    fs::write(&audit, format!("{}\n{}\n", rows[0], rows[1]))?;
    platform::inspect(&f.form.folder)?;
    assert!(f.run(Action::Start(q)).is_err());
    assert!(f.run(Action::Check).is_err());
    assert_eq!(f.api.count("training/start"), 1);
    Ok(())
}

#[test]
fn proposals_and_wrong_replay_claims_block_upload_and_reuse() -> Result<()> {
    for mutate in [
        "manifest",
        "stripped",
        "missing-depth",
        "audit",
        "sidecar",
        "recording",
        "classes",
    ] {
        let f = Fixture::new()?;
        f.ready()?;
        let quote = f.quote()?;
        let root = &f.form.folder;
        let audit = root.join("audit.jsonl");
        let mut rows = fs::read_to_string(&audit)?
            .lines()
            .map(serde_json::from_str)
            .collect::<serde_json::Result<Vec<Value>>>()?;
        match mutate {
            "stripped" => library::save(&root.join("report.json"), &json!({"event_schema":2}))?,
            "missing-depth" => {
                rows[0].as_object_mut().unwrap().remove("objects");
                rows[0]["boxes"] = json!([{"key":"walker","source":"depth","bbox":[14,14,18,18]}]);
                rows[0]["evidence"] = json!({"kind":"measured","mask":"a".repeat(64)});
                rows[0]["event_original"] =
                    json!({"folder":root.join("for-review"),"measurement":{"pixels":16}});
            }
            "manifest" => library::save(&root.join("events.json"), &json!([{"id":"a0"}]))?,
            "audit" => {
                rows[0]["evidence"] =
                    json!({"kind":"proposal","queue":"a".repeat(64),"capture":"b".repeat(64)});
                rows[0]["reviewed"] = json!(true);
            }
            "sidecar" => library::save(
                &root.join("images/train/a0.json"),
                &json!({"png_hash":rows[0]["image"],"requested":{"identity":"orb_window"},"evidence":{"kind":"proposal"}}),
            )?,
            "recording" => rows[1]["match"] = json!(1),
            "classes" => fs::write(root.join("classes.json"), r#"["hero_1","walker"]"#)?,
            _ => unreachable!(),
        };
        fs::write(&audit, format!("{}\n{}\n", rows[0], rows[1]))?;
        assert!(f.run(Action::Check).is_err(), "{mutate}");
        assert!(f.run(Action::Start(quote)).is_err(), "{mutate}");
        let other = f.state.join("fresh");
        let fresh = Session {
            api: &f.api,
            form: &f.form,
            state: &other,
        };
        assert!(fresh.run(Action::Upload).is_err(), "{mutate}");
        assert_eq!(f.api.count("datasets"), 1);
        assert_eq!(f.api.count("upload/signed-url"), 1);
        assert_eq!(f.api.puts.get(), 1);
        assert_eq!(f.api.count("upload/complete"), 1);
        assert_eq!(f.api.count("datasets/lab/demo/ingest"), 1);
        assert_eq!(f.api.count("training/start"), 0);
    }
    Ok(())
}

#[test]
fn replay_reassignment_invalidates_reuse_with_unchanged_pixels() -> Result<()> {
    let f = Fixture::new()?;
    f.ready()?;
    let audit = f.form.folder.join("audit.jsonl");
    let mut rows = fs::read_to_string(&audit)?
        .lines()
        .map(serde_json::from_str)
        .collect::<serde_json::Result<Vec<Value>>>()?;
    rows[0]["match"] = json!(99);
    fs::write(&audit, format!("{}\n{}\n", rows[0], rows[1]))?;
    platform::inspect(&f.form.folder)?;
    assert!(f.run(Action::Check).is_err());
    assert_eq!(f.api.count("datasets"), 1);
    Ok(())
}

#[test]
fn private_detection_evidence_precedes_every_transfer() -> Result<()> {
    for compact in [false, true] {
        for (key, bad) in [
            ("visibility", json!("public")),
            ("visibility", Value::Null),
            ("task", json!("segment")),
            ("task", Value::Null),
            ("owner", json!("other")),
            ("id", json!("wrong")),
            ("dataset", json!("elsewhere")),
            ("classNames", json!(["hero_1", "walker"])),
            ("metadata", json!({})),
            ("format", json!("raw")),
            ("name", json!("other")),
        ] {
            let f = Fixture::new()?;
            f.api.compact.set(compact);
            *f.api.change.borrow_mut() = Some((key, bad));
            assert!(f.run(Action::Upload).is_err(), "{key}");
            assert_eq!(f.api.count("upload/signed-url"), 0, "{key}");
            assert_eq!(f.api.puts.get(), 0);
            assert_eq!(f.api.count("upload/complete"), 0);
            assert_eq!(f.api.count("datasets/lab/demo/ingest"), 0);
        }
    }
    let f = Fixture::new()?;
    f.api.compact.set(true);
    f.run(Action::Upload)?;
    assert_eq!(f.api.puts.get(), 1);
    Ok(())
}

#[test]
fn approval_rechecks_the_model_and_fails_closed_on_transport_errors() -> Result<()> {
    let f = Fixture::new()?;
    f.ready()?;
    let q = f.quote()?;
    f.api.replaced_model.set(true);
    assert!(f.run(Action::Start(q)).is_err());
    f.api.replaced_model.set(false);
    for failure in [
        "datasets/lab/demo",
        "models/lab/project/model",
        "training/start/estimate",
    ] {
        let q = f.quote()?;
        f.api.fail.set(failure);
        assert!(f.run(Action::Start(q)).is_err(), "{failure}");
        f.api.fail.set("");
    }
    assert_eq!(f.api.count("training/start"), 0);
    Ok(())
}
