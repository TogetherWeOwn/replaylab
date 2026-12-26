use crate::{
    cloud::{self, Action, Form, Outcome, Quote, Session},
    platform_http::{Http, Key, credential},
};
use anyhow::Result;
use eframe::egui;
use std::sync::mpsc::{self, Receiver, TryRecvError};

enum Reply {
    Connected(String),
    Done(Outcome),
}
enum Command {
    Connect(Key),
    Task(Action),
}

fn execute(form: Form, command: Command) -> Result<Reply> {
    match command {
        Command::Connect(key) => {
            let save = !key.is_empty();
            let api = Http::new(if save { key } else { credential(None)? })?;
            let owner = cloud::account(&api)?;
            if save {
                credential(Some(&api.key))?;
            }
            Ok(Reply::Connected(owner))
        }
        Command::Task(action) => {
            let api = Http::new(credential(None)?)?;
            let state = cloud::state_dir()?;
            Ok(Reply::Done(
                Session {
                    api: &api,
                    state: &state,
                    form: &form,
                }
                .run(action)?,
            ))
        }
    }
}

#[derive(Default)]
pub struct Panel {
    pub open: bool,
    key: Key,
    form: Form,
    quote: Option<Box<Quote>>,
    pending: Option<Receiver<Result<Reply>>>,
    message: String,
}

impl Panel {
    fn submit(&mut self, ctx: &egui::Context, cmd: Command) {
        if self.pending.is_some() {
            return;
        }
        self.quote = None;
        self.message = match &cmd {
            Command::Connect(_) => "Checking account…",
            Command::Task(Action::Prepare) => "Preparing a private project and detection model…",
            Command::Task(Action::Upload) => {
                "Validating and uploading a private detection archive…"
            }
            Command::Task(Action::Start(_)) => "Rechecking approval and requesting training once…",
            _ => "Checking Platform…",
        }
        .into();
        let form = self.form.clone();
        let (tx, rx) = mpsc::channel();
        self.pending = Some(rx);
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(execute(form, cmd));
            ctx.request_repaint();
        });
    }
    fn receive(&mut self) {
        let Some(rx) = &self.pending else { return };
        self.message = match rx.try_recv() {
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => {
                "Worker interrupted. Check remote status before continuing.".into()
            }
            Ok(Err(err)) => format!("{err:#}"),
            Ok(Ok(Reply::Connected(owner))) => {
                self.form.owner = owner;
                "Connected using Windows Credential Manager.".into()
            }
            Ok(Ok(Reply::Done(Outcome::Message(s)))) => s,
            Ok(Ok(Reply::Done(Outcome::Estimated(q)))) => {
                self.quote = Some(q);
                String::new()
            }
        };
        self.pending = None;
    }
    pub fn show(&mut self, ctx: &egui::Context) {
        self.receive();
        if !self.open {
            return;
        }
        let mut open = true;
        egui::Window::new("Ultralytics Platform")
            .open(&mut open)
            .default_width(510.)
            .vscroll(true)
            .show(ctx, |ui| {
                ui.add_enabled_ui(self.pending.is_none(), |ui| {
                    self.controls(ui, ctx);
                });
                if self.pending.is_some() {
                    ui.spinner();
                }
                ui.label(&self.message);
            });
        if !open {
            self.key = Key::default();
            self.quote = None;
        }
        self.open = open;
    }

    fn controls(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        if self.form.owner.is_empty() {
            ui.label("Use a workspace API key once, or leave blank for the saved key.");
            ui.horizontal(|ui| {
                ui.add(
                    egui::TextEdit::singleline(&mut *self.key)
                        .password(true)
                        .hint_text("Workspace API key"),
                );
                if ui.button("Connect").clicked() {
                    let key = std::mem::take(&mut self.key);
                    self.submit(ctx, Command::Connect(key));
                }
            });
            return;
        }
        ui.horizontal(|ui| {
            ui.strong(format!("Workspace · {}", self.form.owner));
            if ui.button("Switch account").clicked() {
                self.form = Form::default();
                self.quote = None;
                self.message.clear();
            }
        });
        if self.form.owner.is_empty() {
            return;
        }
        let before = self.form.clone();
        ui.separator();
        ui.strong("Private detection dataset");
        ui.label("Choose a completed YOLO export. Edits in the open project are excluded until exported.");
        if ui.button("Choose export folder…").clicked()
            && let Some(path) = rfd::FileDialog::new().pick_folder()
        {
            self.form.folder = path;
        }
        ui.monospace(self.form.folder.display().to_string());
        ui.horizontal(|ui| {
            ui.label("Dataset slug");
            ui.text_edit_singleline(&mut self.form.dataset);
        });
        let mut action = None;
        ui.horizontal(|ui| {
            if ui.button("Upload private dataset").clicked() {
                action = Some(Action::Upload)
            }
            if ui.button("Check / reuse").clicked() {
                action = Some(Action::Check)
            }
        });
        ui.separator();
        ui.strong("Detection model");
        egui::Grid::new("training-parameters").show(ui, |ui| {
            let f = &mut self.form;
            for (title, v) in [
                ("Project slug", &mut f.project),
                ("Model slug", &mut f.model),
                ("GPU type", &mut f.gpu),
                ("Base weights", &mut f.weights),
            ] {
                ui.label(title);
                ui.text_edit_singleline(v);
                ui.end_row();
            }
            for (title, v) in [
                ("Epochs", &mut f.epochs),
                ("Image size", &mut f.imgsz),
                ("Batch", &mut f.batch),
            ] {
                ui.label(title);
                ui.add(egui::DragValue::new(v).range(1..=100000));
                ui.end_row();
            }
        });
        if self.form != before {
            self.quote = None;
            self.message.clear();
        }
        ui.horizontal(|ui| {
            if ui
                .button("Create or reuse private project and model")
                .clicked()
            {
                action = Some(Action::Prepare)
            }
        });
        ui.horizontal(|ui| {
            if ui.button("Estimate cost").clicked() {
                action = Some(Action::Estimate)
            }
            if ui.button("Check training").clicked() {
                action = Some(Action::Monitor)
            }
        });
        if let Some(q) = &self.quote {
            ui.colored_label(egui::Color32::GOLD, &q.billing);
            if ui.button("Approve charges and start once").clicked() {
                action = self.quote.take().map(Action::Start);
            }
        }
        if let Some(a) = action {
            self.submit(ctx, Command::Task(a));
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn opening_platform_is_local_even_with_a_workspace() {
        let ctx = egui::Context::default();
        let mut panel = Panel::default();
        for owner in ["", "workspace"] {
            panel.open = true;
            panel.form.owner = owner.into();
            for _ in 0..3 {
                let _ = ctx.run(Default::default(), |ctx| panel.show(ctx));
                assert!(panel.pending.is_none());
                assert!(panel.quote.is_none());
            }
        }
    }
}
