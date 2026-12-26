use crate::{batch, library::*, player::Player, studio};
use anyhow::{Context as _, Result, ensure};
use eframe::egui::{self, Color32, Context, RichText, Ui, vec2};
use rfd::FileDialog;
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    thread::JoinHandle,
    time::{Duration, Instant},
};

const MINT: Color32 = Color32::from_rgb(89, 225, 182);

#[derive(clap::Args)]
pub struct Launch {
    #[arg(long)]
    profile: Option<PathBuf>,
    #[arg(long)]
    dataset: Option<PathBuf>,
    #[arg(long, num_args=3, value_names=["MATCH", "HERO", "TICK"], conflicts_with_all=["profile", "dataset"])]
    view: Option<Vec<u32>>,
    #[arg(long, requires = "view")]
    hidden: bool,
    #[arg(long, requires="view", value_parser=width)]
    width: Option<u32>,
}

fn width(arg: &str) -> std::result::Result<u32, String> {
    match arg {
        "640" => Ok(640),
        "1280" => Ok(1280),
        _ => Err("Choose a width of 640 or 1280".into()),
    }
}

impl Launch {
    fn configure(&self) -> Result<Desktop> {
        let mut app = Desktop::load(self.profile.as_deref())?;
        if let Some(path) = &self.dataset {
            app.job = path.clone();
        }
        if let Some(view) = &self.view {
            let [mid, hero, tick] = view.as_slice() else {
                anyhow::bail!("Expected MATCH HERO TICK")
            };
            ensure!(
                *mid > 0 && *hero > 0 && *tick >= 9,
                "Invalid match, hero or tick"
            );
            app.player.mid = *mid;
            app.player.hero = *hero;
            app.player.tick = *tick;
            app.player.width = self.width.unwrap_or(640);
            app.player.hidden = self.hidden;
            app.player.frames = 1;
        }
        Ok(app)
    }

    pub fn open(self) -> Result<()> {
        let mut app = self.configure()?;
        let options = eframe::NativeOptions {
            viewport: egui::ViewportBuilder::default()
                .with_inner_size([1220., 790.])
                .with_min_inner_size([940., 620.]),
            ..Default::default()
        };
        eframe::run_native(
            "ReplayLab · Studio",
            options,
            Box::new(move |cc| {
                cc.egui_ctx.set_visuals(egui::Visuals::dark());
                cc.egui_ctx.style_mut(|s| {
                    s.spacing.item_spacing = vec2(10., 8.);
                    s.spacing.button_padding = vec2(12., 7.);
                    s.visuals.selection.bg_fill = Color32::from_rgb(18, 96, 79);
                });
                if self.view.is_some() {
                    app.start_playback(&cc.egui_ctx)?;
                }
                Ok(Box::new(app))
            }),
        )
        .map_err(|e| anyhow::anyhow!("{e}"))
    }
}

enum Finished {
    Plan,
    Available(Vec<(u32, u64)>),
    Fetched(Vec<Recording>),
    Job(PathBuf),
    Playback(Clip),
    Status(String),
}
struct Desktop {
    job: PathBuf,
    profile: Value,
    library: Vec<Recording>,
    public: Vec<(u32, u64)>,
    downloads: std::collections::BTreeSet<u32>,
    catalog: &'static [studio::Entity],
    selected: Vec<String>,
    search: String,
    message: String,
    running: Option<JoinHandle<Result<Finished>>>,
    generating: bool,
    player: Player,
    clip: Option<Clip>,
}
struct Clip {
    _temp: tempfile::TempDir,
    request: Player,
    selected: Vec<String>,
    index: u32,
    texture: Option<egui::TextureHandle>,
    next: Instant,
}

impl Clip {
    fn image(&self) -> Result<PathBuf> {
        let image = self.request.output.join(format!("{}.png", self.tick()));
        let receipt = read(&image.with_extension("json"))?;
        ensure!(
            receipt["match"] == self.request.mid
                && receipt["hero"] == self.request.hero
                && receipt["tick"] == self.tick()
                && receipt["render_classes"] == json!(self.selected)
                && receipt["png"] == sha(&image)?,
            "Changed preview or selection"
        );
        Ok(image)
    }
    fn tick(&self) -> u32 {
        self.request.tick + self.index * self.request.step
    }
    fn show(&mut self, ui: &mut Ui) -> Result<()> {
        if self.play_due(ui.ctx()) {
            self.advance();
        }
        ui.horizontal(|ui| {
            if ui
                .button(if self.is_playing() { "Pause" } else { "Play" })
                .clicked()
            {
                if self.is_playing() {
                    self.stop()
                } else {
                    if self.index + 1 == self.request.frames {
                        self.index = 0;
                        self.texture = None
                    }
                    self.next = Instant::now();
                }
            }
            if ui
                .add(egui::Slider::new(&mut self.index, 0..=self.request.frames - 1).text("Frame"))
                .changed()
            {
                self.texture = None;
                self.stop();
            }
            ui.label(format!(
                "Match {}   ·   Hero {}   ·   Tick {}",
                self.request.mid,
                self.request.hero,
                self.tick()
            ));
        });
        if self.texture.is_none() {
            let rgba = image::open(self.image()?)?.to_rgba8();
            let size = [rgba.width() as usize, rgba.height() as usize];
            self.texture = Some(ui.ctx().load_texture(
                "playback",
                egui::ColorImage::from_rgba_unmultiplied(size, &rgba),
                egui::TextureOptions::LINEAR,
            ));
        }
        let tex = self.texture.as_ref().unwrap();
        ui.add(
            egui::Image::from_texture(tex)
                .fit_to_exact_size(vec2(ui.available_width(), ui.available_width() * 9. / 16.)),
        );
        Ok(())
    }
    fn is_playing(&self) -> bool {
        self.next.saturating_duration_since(Instant::now()) < Duration::from_secs(3600)
    }
    fn stop(&mut self) {
        self.next = Instant::now() + Duration::from_secs(86400)
    }
    fn play_due(&self, ctx: &Context) -> bool {
        if !self.is_playing() {
            return false;
        }
        let remaining = self.next.saturating_duration_since(Instant::now());
        ctx.request_repaint_after(remaining);
        remaining.is_zero()
    }
    fn advance(&mut self) {
        if self.index + 1 >= self.request.frames {
            self.stop();
            return;
        }
        self.index += 1;
        self.texture = None;
        self.next = Instant::now() + Duration::from_secs_f64(self.request.step as f64 / 64.);
    }
}

impl Desktop {
    fn load(profile: Option<&Path>) -> Result<Self> {
        let mut p = studio::defaults(&[]);
        if let Some(path) = profile {
            p.as_object_mut()
                .unwrap()
                .extend(read(path)?.as_object().context("Expected profile")?.clone())
        }
        let names: Vec<String> = serde_json::from_value(p["classes"].clone())?;
        let keys = batch::selection(&names)?;
        let root = home()?;
        let (library, message) = match local(&root) {
            Ok(items) => (
                items,
                "Select local recordings or open an existing job.".into(),
            ),
            Err(e) => (vec![], format!("{e:#}")),
        };
        let mid = p["matches"][0].as_u64().unwrap_or_default() as u32;
        let hero = library
            .iter()
            .find(|r| r.match_id == mid)
            .and_then(|r| r.hero_ids.first())
            .copied()
            .unwrap_or(1);
        Ok(Self {
            job: PathBuf::new(),
            profile: p,
            library,
            public: Vec::new(),
            downloads: Default::default(),
            catalog: studio::entities(),
            selected: keys.requested,
            search: String::new(),
            message,
            running: None,
            generating: false,
            clip: None,
            player: Player {
                mid,
                tick: 1920,
                hero,
                output: PathBuf::new(),
                profile: None,
                build: "installed".into(),
                frames: 8,
                step: 16,
                hidden: false,
                width: 640,
            },
        })
    }
    fn config(&self) -> Result<Value> {
        let mut p = self.profile.clone();
        let original: Vec<String> = serde_json::from_value(p["classes"].clone())?;
        if batch::selection(&original)?.requested != self.selected {
            p["classes"] = json!(self.selected);
        }
        ensure!(!self.selected.is_empty(), "Choose at least one class");
        Ok(p)
    }
    fn launch(&mut self, ctx: &Context, task: impl FnOnce() -> Result<Finished> + Send + 'static) {
        let ctx = ctx.clone();
        self.message = "Working…".into();
        self.running = Some(std::thread::spawn(move || {
            let result = task();
            ctx.request_repaint();
            result
        }));
    }
    fn poll(&mut self, ctx: &Context) {
        let Some(task) = &self.running else { return };
        if !task.is_finished() {
            ctx.request_repaint_after(Duration::from_millis(150));
            return;
        }
        self.generating = false;
        self.message = match self.running.take().unwrap().join() {
            Ok(Ok(Finished::Available(matches))) => {
                self.public = matches;
                self.downloads
                    .retain(|mid| self.public.iter().any(|(id, _)| id == mid));
                format!("{} recent public matches", self.public.len())
            }
            Ok(Ok(Finished::Fetched(records))) => {
                self.library = records;
                self.downloads.clear();
                "Downloads verified. Select recordings and their splits.".into()
            }
            Ok(Ok(Finished::Job(path))) => format!("Ready to review  ·  {}", path.display()),
            Ok(Ok(Finished::Plan)) => {
                "Camera planning complete. See the command output for counts.".into()
            }
            Ok(Ok(Finished::Playback(mut clip))) => {
                clip.stop();
                self.clip = Some(clip);
                "Playback ready".into()
            }
            Ok(Ok(Finished::Status(message))) => message,
            Ok(Err(e)) => format!("{e:#}"),
            Err(_) => "Worker stopped unexpectedly".into(),
        };
    }
    fn start(&mut self, ctx: &Context, generate: bool) -> Result<()> {
        let job = generate.then(|| self.job.clone());
        ensure!(
            !generate || !self.job.as_os_str().is_empty(),
            "Choose a job folder"
        );
        let p = self.config()?;
        self.generating = generate;
        self.launch(ctx, move || {
            let tmp = tempfile::tempdir()?;
            let path = tmp.path().join("profile.json");
            save(&path, &p)?;
            let result = batch::execute(&path, job.as_deref(), true)?;
            Ok(if generate {
                Finished::Job(result)
            } else {
                Finished::Plan
            })
        });
        Ok(())
    }
    fn sources(&mut self, ui: &mut Ui) -> Result<()> {
        ui.heading("Recordings");
        if ui.button("Browse public replays").clicked() {
            self.launch(ui.ctx(), || {
                crate::coverage::browse(30).map(Finished::Available)
            });
        }
        if !self.public.is_empty() {
            egui::ScrollArea::vertical()
                .id_salt("recent-replays")
                .max_height(163.)
                .show(ui, |ui| {
                    for (id, seconds) in &self.public {
                        if self.library.iter().any(|r| r.match_id == *id) {
                            self.downloads.remove(id);
                            ui.weak(format!("{id}  ·  local"));
                            continue;
                        }
                        let mut included = self.downloads.contains(id);
                        if ui
                            .checkbox(
                                &mut included,
                                format!("{id}  ·  {}m {:02}s", seconds / 60, seconds % 60),
                            )
                            .changed()
                        {
                            if included {
                                self.downloads.insert(*id);
                            } else {
                                self.downloads.remove(id);
                            }
                        }
                    }
                });
            let count = self.downloads.len();
            if ui
                .add_enabled(
                    count > 0,
                    egui::Button::new(format!("Download selected ({count})")),
                )
                .clicked()
            {
                let ids = self.downloads.iter().copied().collect::<Vec<_>>();
                let build = self.profile["build"]
                    .as_str()
                    .context("Missing build")?
                    .to_owned();
                let budget = serde_json::from_value(self.profile["budget_gib"].clone())?;
                self.launch(ui.ctx(), move || {
                    studio::download(&ids, &build, budget).map(Finished::Fetched)
                });
            }
            ui.separator();
        }
        if ui.button("Refresh library").clicked() {
            self.library = local(&home()?)?;
        }
        if ui.button("Import recording").clicked()
            && let Some(paths) = FileDialog::new()
                .add_filter("Replay", &["dem"])
                .pick_files()
        {
            let build = self.profile["build"]
                .as_str()
                .context("Missing build")?
                .to_owned();
            let budget = serde_json::from_value(self.profile["budget_gib"].clone())?;
            self.launch(ui.ctx(), move || {
                Ok(Finished::Status(format!(
                    "Imported {:?} · Refresh library",
                    studio::import(&home()?, &build, &paths, budget)?
                )))
            });
        }
        if ui.button("Save installed build").clicked() {
            self.launch(ui.ctx(), move || {
                Ok(Finished::Status(format!(
                    "Saved build {}",
                    crate::archive::archive(&home()?)?
                )))
            });
        }
        if self.library.is_empty() {
            ui.label("Browse recent matches or import a verified .dem file.");
        }
        let mut matches: Vec<u32> = serde_json::from_value(self.profile["matches"].clone())?;
        let mut val: Vec<u32> = serde_json::from_value(self.profile["validation"].clone())?;
        let mut test: Vec<u32> = serde_json::from_value(self.profile["test"].clone())?;
        egui::ScrollArea::vertical()
            .id_salt("records")
            .max_height(ui.available_height() * 0.55)
            .show(ui, |ui| {
                for r in &self.library {
                    let id = r.match_id;
                    let mut active = matches.contains(&id);
                    if ui
                        .checkbox(&mut active, format!("{id}  ·  client {}", r.client))
                        .changed()
                    {
                        if active {
                            matches.push(id);
                            self.player.mid = id;
                            self.player.hero = r.hero_ids.first().copied().unwrap_or(1);
                        } else {
                            matches.retain(|v| *v != id);
                            val.retain(|v| *v != id);
                            test.retain(|v| *v != id);
                        }
                    }
                    if active {
                        ui.horizontal(|ui| {
                            let mut split = if val.contains(&id) {
                                1
                            } else if test.contains(&id) {
                                2
                            } else {
                                0
                            };
                            for (i, key) in ["Train", "Val", "Test"].iter().enumerate() {
                                if ui.selectable_value(&mut split, i, *key).changed() {
                                    val.retain(|v| *v != id);
                                    test.retain(|v| *v != id);
                                    if i == 1 {
                                        val.push(id)
                                    } else if i == 2 {
                                        test.push(id)
                                    }
                                }
                            }
                        });
                    }
                }
            });
        self.profile["matches"] = json!(matches);
        self.profile["validation"] = json!(val);
        self.profile["test"] = json!(test);
        ui.separator();
        ui.heading("Capture");
        let mut build = self.profile["build"]
            .as_str()
            .context("Missing build")?
            .to_owned();
        ui.label("Installed or saved build ID");
        ui.text_edit_singleline(&mut build);
        self.profile["build"] = json!(build);
        for (field, title) in [
            ("start", "First tick"),
            ("stop", "Stop before"),
            ("max_views", "Views per match"),
            ("min_gap", "Min gap"),
            ("study_stride", "Study stride"),
            ("reserve_gib", "Reserve GiB"),
            ("budget_gib", "Library GiB"),
        ] {
            let mut n = self.profile[field]
                .as_u64()
                .context("Invalid tick or limit")?;
            ui.horizontal(|ui| {
                ui.label(title);
                ui.add(egui::DragValue::new(&mut n).range(0..=u32::MAX as u64));
            });
            self.profile[field] = json!(n);
        }
        ui.horizontal(|ui| {
            for n in [320, 640, 1280] {
                ui.selectable_value(&mut self.profile["size"], json!(n), n.to_string());
            }
        });
        Ok(())
    }
    fn classes(&mut self, ui: &mut Ui) {
        ui.heading(format!("Entities  ·  {}", self.selected.len()));
        ui.horizontal(|ui| {
            if ui.button("All").clicked() {
                self.selected = self.catalog.iter().map(|r| r.0.clone()).collect();
            }
            if ui.button("Auto").clicked() {
                self.selected = self
                    .catalog
                    .iter()
                    .filter(|r| r.2)
                    .map(|r| r.0.clone())
                    .collect();
            }
            if ui.button("None").clicked() {
                self.selected.clear();
            }
        });
        ui.horizontal_wrapped(|ui| {
            if ui
                .button("Toggle shootable")
                .on_hover_text(
                    "Add all gun targets, or remove them if all are selected. Keep other choices.",
                )
                .clicked()
            {
                crate::targets::toggle_bullets(&mut self.selected);
            }
            for (label, preset) in [
                ("Small only", "shootable-small"),
                ("Small + souls", "shootable-small-with-souls"),
                ("Open souls", "souls"),
                ("Events", "events"),
            ] {
                if ui.button(label).clicked() {
                    self.selected = crate::targets::preset(preset).expect("known preset");
                }
            }
            if ui.button("Exclude large").clicked() {
                self.selected.retain(|k| !crate::targets::large(k));
            }
        });
        ui.collapsing("State support · 6965 / 27678042", |ui| {
            let spec = crate::targets::contract();
            for text in spec["events"]
                .as_object()
                .unwrap()
                .values()
                .chain(spec["unsupported"].as_array().unwrap())
            {
                ui.label(text.as_str().unwrap());
            }
        });
        ui.small("Small excludes large objectives. Souls adds open shells. Replay states require review.");
        let reset = ui
            .add(
                egui::TextEdit::singleline(&mut self.search).hint_text("Find entity, state or key"),
            )
            .changed();
        let query = self.search.trim().to_ascii_lowercase();
        let shown: Vec<_> = self
            .catalog
            .iter()
            .filter(|(key, name, _)| {
                query.is_empty()
                    || key.contains(&query)
                    || name.to_ascii_lowercase().contains(&query)
            })
            .collect();
        ui.small(format!("{} matches", shown.len()));
        let mut scroll = egui::ScrollArea::vertical().id_salt("catalog");
        if reset {
            scroll = scroll.vertical_scroll_offset(0.);
        }
        scroll.show_rows(
            ui,
            ui.spacing().interact_size.y,
            shown.len(),
            |ui, range| {
                ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Truncate);
                for (key, name, auto) in &shown[range] {
                    let mut selected = self.selected.contains(key);
                    let label = if *auto {
                        name.clone()
                    } else {
                        format!("{name}  ·  review")
                    };
                    if ui
                        .push_id(key, |ui| {
                            ui.checkbox(&mut selected, &label)
                                .on_hover_text(format!("{label}\n{key}"))
                                .changed()
                        })
                        .inner
                    {
                        if selected {
                            self.selected.push(key.clone())
                        } else {
                            self.selected.retain(|s| s != key)
                        }
                    }
                }
            },
        );
    }
    fn start_playback(&mut self, ctx: &Context) -> Result<()> {
        let selected = self.selected.clone();
        ensure!(!selected.is_empty(), "Choose an entity for playback");
        let mut request = self.player.clone();
        request.build = self.profile["build"]
            .as_str()
            .context("Invalid build")?
            .into();
        self.launch(ctx, move || {
            let tmp = tempfile::tempdir()?;
            request.output = tmp.path().join("frames");
            request.render_selected(Some(&selected))?;
            Ok(Finished::Playback(Clip {
                _temp: tmp,
                request,
                selected,
                index: 0,
                texture: None,
                next: Instant::now(),
            }))
        });
        Ok(())
    }
    fn playback(&mut self, ui: &mut Ui) -> Result<()> {
        let ctx = ui.ctx().clone();
        ui.heading("Hero playback");
        let player = &mut self.player;
        ui.horizontal_wrapped(|ui| {
            ui.label("Match");
            ui.add(egui::DragValue::new(&mut player.mid));
            ui.label("Hero");
            ui.add(egui::DragValue::new(&mut player.hero));
            ui.label("Tick");
            ui.add(egui::DragValue::new(&mut player.tick).range(9..=u32::MAX));
        });
        ui.horizontal_wrapped(|ui| {
            ui.label("Frames");
            ui.add(egui::DragValue::new(&mut player.frames).range(1..=150));
            ui.label("Step");
            ui.add(egui::DragValue::new(&mut player.step).range(1..=128));
            ui.checkbox(&mut player.hidden, "Hide hero");
            ui.selectable_value(&mut player.width, 640, "640");
            ui.selectable_value(&mut player.width, 1280, "1280");
        });
        if ui.button("Render clip").clicked() {
            self.start_playback(&ctx)?;
        }
        if self.clip.as_ref().is_some_and(|clip| {
            clip.selected != self.selected
                || clip.request.hidden != self.player.hidden
                || clip.request.build != self.profile["build"]
        }) {
            self.clip = None;
            self.message = "Selection changed. Render the clip again.".into();
        }
        if let Some(clip) = &mut self.clip {
            clip.show(ui)?;
            if ui.button("Save clean frame and receipt").clicked()
                && let Some(path) = FileDialog::new().pick_folder()
            {
                clip.image()?;
                let t = clip.tick();
                for ext in ["png", "json"] {
                    ensure!(
                        !path.join(format!("{t}.{ext}")).exists(),
                        "Choose an unused frame name"
                    )
                }
                for ext in ["png", "json"] {
                    let name = format!("{t}.{ext}");
                    fs::copy(clip.request.output.join(&name), path.join(&name))?;
                }
                self.message = format!("Saved tick {t}");
            }
        }
        Ok(())
    }
    fn workspace(&mut self, ui: &mut Ui) -> Result<()> {
        let ctx = ui.ctx().clone();
        ui.horizontal_wrapped(|ui| -> Result<()> {
            if ui.button("Open profile").clicked()
                && let Some(path) = FileDialog::new()
                    .add_filter("Profile", &["json"])
                    .pick_file()
            {
                *self = Self::load(Some(&path))?;
            }
            if ui.button("Save profile").clicked()
                && let Some(path) = FileDialog::new().set_file_name("profile.json").save_file()
            {
                save(&path, &self.config()?)?;
            }
            if ui.button("Job folder").clicked()
                && let Some(path) = FileDialog::new().pick_folder()
            {
                let file = path.join("job.json");
                if file.exists() {
                    *self = Self::load(Some(&file))?;
                }
                self.job = path;
            }
            Ok(())
        })
        .inner?;
        ui.label(if self.job.as_os_str().is_empty() {
            "Choose an empty job folder or reopen an existing job.".into()
        } else {
            self.job.display().to_string()
        });
        ui.horizontal_wrapped(|ui| -> Result<()> {
            if ui.button("Plan").clicked() {
                self.start(&ctx, false)?;
            }
            if ui
                .button(RichText::new("Generate / resume").color(MINT))
                .clicked()
            {
                self.start(&ctx, true)?;
            }
            if ui.button("Annotate").clicked() {
                let mut cmd = Command::new(std::env::current_exe()?);
                if !self.job.as_os_str().is_empty() {
                    cmd.arg(&self.job);
                }
                cmd.spawn()?;
            }
            if ui.button("Expand IDs").clicked() {
                ensure!(!self.job.as_os_str().is_empty(), "Choose a job");
                let p = self.config()?;
                let job = self.job.clone();
                self.launch(&ctx, move || {
                    let tmp = tempfile::tempdir()?;
                    let profile = tmp.path().join("expand.json");
                    save(&profile, &p)?;
                    Ok(Finished::Job(crate::ledger::expand(&profile, &job)?))
                });
            }
            if ui.button("Coverage report").clicked() {
                ensure!(!self.job.as_os_str().is_empty(), "Choose a job");
                let job = self.job.clone();
                self.launch(&ctx, move || {
                    let stats = crate::coverage::report(
                        &job,
                        None,
                        &crate::coverage::Goals {
                            positives: 1500,
                            instances: 10000,
                        },
                    )?;
                    let path = job.join("coverage.json");
                    crate::ledger::replace(&path, &stats)?;
                    Ok(Finished::Status(format!(
                        "Goals met: {} · {}",
                        stats["complete"],
                        path.display()
                    )))
                });
            }
            if ui.button("Detection ZIP").clicked()
                && let Some(path) = FileDialog::new().set_file_name("dataset.zip").save_file()
            {
                ensure!(!self.job.as_os_str().is_empty(), "Choose a job");
                let job = self.job.clone();
                self.launch(&ctx, move || {
                    Ok(Finished::Status(format!(
                        "Packaged {} images",
                        crate::platform::package(&job, &path)?
                    )))
                });
            }
            if ui.button("Check masks").clicked() {
                ensure!(!self.job.as_os_str().is_empty(), "Choose a job");
                let job = self.job.clone();
                self.launch(&ctx, move || {
                    crate::ledger::inspect(&job, false)?;
                    let result = crate::mask_check::verify(&job, None)?;
                    Ok(Finished::Status(format!(
                        "{} masks checked  ·  {} measured boxes  ·  {} other frames",
                        result["frames"], result["boxes"], result["other_frames"]
                    )))
                });
            }
            if ui.button("Verify").clicked() {
                ensure!(!self.job.as_os_str().is_empty(), "Choose a job");
                let dir = self.job.clone();
                self.launch(&ctx, move || {
                    let report = crate::ledger::inspect(&dir, false)?;
                    Ok(Finished::Status(format!(
                        "Verified images {}  ·  boxes {}{}",
                        report["images"],
                        report["boxes"],
                        if report["review_required"] == true {
                            " · review pending"
                        } else {
                            ""
                        }
                    )))
                });
            }
            Ok(())
        })
        .inner?;
        ui.separator();
        self.playback(ui)
    }
    fn draw(&mut self, ctx: &Context) {
        self.poll(ctx);
        egui::TopBottomPanel::top("brand").show(ctx, |ui| {
            ui.horizontal(|ui| {
                ui.heading("ReplayLab");
                ui.colored_label(MINT, "STUDIO");
                ui.separator();
                ui.label("Offline replay library");
            });
        });
        egui::TopBottomPanel::bottom("activity").show(ctx, |ui| {
            ui.horizontal_wrapped(|ui| {
                if self.running.is_some() {
                    ui.spinner();
                }
                if self.generating && ui.button("Pause after batch").clicked() {
                    self.message = match fs::write(self.job.join("pause.request"), b"pause") {
                        Ok(()) => "Pause requested".into(),
                        Err(e) => e.to_string(),
                    };
                }
                ui.label(&self.message);
            });
        });
        let enabled = self.running.is_none();
        egui::SidePanel::left("library")
            .default_width(243.)
            .show(ctx, |ui| {
                ui.add_enabled_ui(enabled, |ui| {
                    if let Err(e) = egui::ScrollArea::vertical()
                        .id_salt("library-options")
                        .show(ui, |ui| self.sources(ui))
                        .inner
                    {
                        self.message = e.to_string()
                    }
                });
            });
        egui::SidePanel::right("entities")
            .default_width(290.)
            .show(ctx, |ui| {
                ui.add_enabled_ui(enabled, |ui| self.classes(ui));
            });
        egui::CentralPanel::default().show(ctx, |ui| {
            ui.add_enabled_ui(enabled, |ui| {
                egui::ScrollArea::vertical().show(ui, |ui| {
                    if let Err(e) = self.workspace(ui) {
                        self.message = format!("{e:#}")
                    }
                });
            });
        });
    }
}
impl eframe::App for Desktop {
    fn update(&mut self, ctx: &Context, _: &mut eframe::Frame) {
        self.draw(ctx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn launch_view_preserves_match_hero_tick_order_and_requests_one_image() -> Result<()> {
        use clap::Parser;
        #[derive(Parser)]
        struct Gui {
            #[command(flatten)]
            launch: Launch,
        }
        let parse = |s: &str| Gui::try_parse_from(s.split_ascii_whitespace());
        let p = parse("gui --view 160831926 76 37120 --hidden --width 1280")?
            .launch
            .configure()?
            .player;
        assert_eq!(
            (p.mid, p.hero, p.tick, p.frames, p.width, p.hidden),
            (160831926, 76, 37120, 1, 1280, true)
        );
        assert!(parse("gui --view 160831926 76").is_err());
        assert!(parse("gui --view 160831926 76 37120 --dataset old").is_err());
        assert!(parse("gui --view 160831926 76 37120 --width 1920").is_err());
        assert!(parse("gui --view 1 0 2")?.launch.configure().is_err());
        Ok(())
    }
    use egui::{Event, Modifiers, PointerButton, Pos2, RawInput, Rect};
    use std::collections::BTreeMap;

    fn draw_panel(
        app: &mut Desktop,
        ctx: &Context,
        events: Vec<Event>,
        sources: bool,
    ) -> BTreeMap<String, Pos2> {
        let input = RawInput {
            events,
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(400., 780.))),
            ..Default::default()
        };
        ctx.run(input, |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                if sources {
                    app.sources(ui).unwrap()
                } else {
                    app.classes(ui)
                }
            });
        })
        .shapes
        .into_iter()
        .filter_map(|s| {
            let egui::Shape::Text(t) = s.shape else {
                return None;
            };
            Some((t.galley.text().to_owned(), t.pos + t.galley.size() / 2.))
        })
        .collect()
    }
    fn draw(app: &mut Desktop, ctx: &Context, events: Vec<Event>) -> BTreeMap<String, Pos2> {
        draw_panel(app, ctx, events, false)
    }

    fn click(app: &mut Desktop, ctx: &Context, label: &str) {
        click_panel(app, ctx, label, false);
    }

    fn click_panel(app: &mut Desktop, ctx: &Context, label: &str, sources: bool) {
        let pos = draw_panel(app, ctx, vec![], sources)[label];
        for pressed in [true, false] {
            draw_panel(
                app,
                ctx,
                vec![
                    Event::PointerMoved(pos),
                    Event::PointerButton {
                        pos,
                        pressed,
                        button: PointerButton::Primary,
                        modifiers: Modifiers::default(),
                    },
                ],
                sources,
            );
        }
    }

    #[test]
    fn changing_which_heroes_are_drawn_invalidates_the_visible_preview() -> Result<()> {
        let mut app = Desktop::load(None)?;
        app.selected = vec!["hero_6".into()];
        let temp = tempfile::tempdir()?;
        let mut request = app.player.clone();
        request.output = temp.path().to_owned();
        request.mid = 123;
        app.player.mid = request.mid;
        let file = request.output.join(format!("{}.png", request.tick));
        image::RgbImage::new(640, 360).save(&file)?;
        let mut saved = json!({"match":request.mid,"hero":request.hero,"tick":request.tick,
            "render_classes":app.selected,"png":sha(&file)?});
        save(&file.with_extension("json"), &saved)?;
        let clip = Clip {
            _temp: temp,
            request,
            selected: app.selected.clone(),
            index: 0,
            texture: None,
            next: Instant::now(),
        };
        assert_eq!(clip.image()?, file);
        saved["render_classes"] = json!(["hero_2"]);
        fs::write(file.with_extension("json"), serde_json::to_vec(&saved)?)?;
        assert!(clip.image().is_err());
        app.clip = Some(clip);
        app.selected = vec!["hero_2".into()];
        let _ = Context::default().run(Default::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| app.playback(ui).unwrap());
        });
        assert!(app.clip.is_none());
        Ok(())
    }

    #[test]
    fn public_replays_cannot_queue_an_already_local_match() -> Result<()> {
        let mut app = Desktop::load(None)?;
        app.public = vec![(12, 722), (18, 660)];
        app.library.clear();
        let ctx = Context::default();
        draw_panel(&mut app, &ctx, vec![], true);
        click_panel(&mut app, &ctx, "Download selected (0)", true);
        assert!(app.running.is_none());
        click_panel(&mut app, &ctx, "12  ·  12m 02s", true);
        assert_eq!(app.downloads.iter().copied().collect::<Vec<_>>(), [12]);
        app.library.push(serde_json::from_value(
            json!({"match_id":12,"client":6965,"bytes":42,"sha256":"a".repeat(64)}),
        )?);
        let labels = draw_panel(&mut app, &ctx, vec![], true);
        assert!(app.downloads.is_empty());
        assert!(labels.contains_key("12  ·  local"));
        assert!(labels.contains_key("Download selected (0)"));
        assert!(app.running.is_none());
        Ok(())
    }

    #[test]
    fn exclude_large_removes_definitions_types_and_states_from_all() -> Result<()> {
        let mut app = Desktop::load(None)?;
        let ctx = Context::default();
        draw(&mut app, &ctx, vec![]);
        click(&mut app, &ctx, "All");
        let all = app.selected.clone();
        click(&mut app, &ctx, "Exclude large");
        for key in [
            "walker",
            "alt_npc_boss_tier2_weak",
            "npc_barrack_boss_sapphire",
            "npc_super_neutral",
            "net_cnpc_basedefensesentry",
            "net_cnpc_trooperboss__m_npcstate_2",
            "net_cnpc_boss_tier3core",
            "net_ccitadel_destroyable_building__m_bactive_0",
        ] {
            assert!(all.iter().any(|k| k == key), "missing {key}");
            assert!(!app.selected.iter().any(|k| k == key), "kept {key}");
        }
        let once = app.selected.clone();
        for key in [
            "deadhead",
            "soul_ready",
            "npc_shielded_sentry",
            "net_cnpc_trooper__m_npcstate_2",
            "net_ccitadel_priest_slidetrap",
        ] {
            assert!(once.iter().any(|k| k == key), "removed {key}");
        }
        click(&mut app, &ctx, "Exclude large");
        assert_eq!(app.selected, once);
        Ok(())
    }

    #[test]
    fn shootable_switch_keeps_state_choices_and_omits_large_targets() -> Result<()> {
        let mut app = Desktop::load(None)?;
        let ctx = Context::default();
        draw(&mut app, &ctx, vec![]);
        click(&mut app, &ctx, "None");
        app.search = "after the shooting window".into();
        click(
            &mut app,
            &ctx,
            "Soul orb · after the shooting window  ·  review",
        );
        assert_eq!(app.selected, ["soul_expired"]);
        click(&mut app, &ctx, "Toggle shootable");
        assert!(app.selected.iter().any(|k| k == "deadhead"));
        click(&mut app, &ctx, "Toggle shootable");
        assert_eq!(app.selected, ["soul_expired"]);
        click(&mut app, &ctx, "Small + souls");
        assert_eq!(
            app.config()?["classes"],
            json!(crate::targets::preset("shootable-small-with-souls")?)
        );
        app.search = "abrams".into();
        let names = draw(&mut app, &ctx, vec![]);
        let abrams = names
            .keys()
            .find(|row| row.contains("Abrams") && row.contains("shootable"))
            .context("Missing shootable tag")?;
        click(&mut app, &ctx, abrams);
        assert!(
            app.selected
                .iter()
                .all(|k| k != "hero_6" && !crate::targets::large(k))
        );
        Ok(())
    }
}
