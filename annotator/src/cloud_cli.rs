//! Explicit Platform operations for the Studio command line.
use crate::{
    cloud::{self, Action, Form, Outcome, Session},
    platform_http::{Http, Transport, credential},
};
use anyhow::{Result, bail, ensure};
use clap::{Args, Subcommand};
use std::io::{self, IsTerminal, Write};
use std::path::{Path, PathBuf};

#[derive(Subcommand)]
pub enum Command {
    /// Show the workspace connected in the Windows Platform panel.
    Account,
    /// Create or reuse a private project and detection model without training.
    Prepare(Destination),
    /// Create a private dataset and transfer the verified export.
    Upload(Dataset),
    /// Check the saved upload against the local export and the remote version.
    Check(Dataset),
    /// Get a cost estimate without starting a job.
    Estimate(Training),
    /// Show a new estimate and require interactive approval for one paid run.
    Train(Training),
    /// Show the current training state of an existing model.
    Status(Destination),
}

#[derive(Args)]
pub struct Destination {
    owner: String,
    project: String,
    model: String,
}

impl From<Destination> for Form {
    fn from(dest: Destination) -> Self {
        Self {
            owner: dest.owner,
            project: dest.project,
            model: dest.model,
            ..Self::default()
        }
    }
}

#[derive(Args)]
pub struct Dataset {
    /// Completed collection or YOLO export directory.
    folder: PathBuf,
    /// Must match the connected workspace.
    owner: String,
    /// Lowercase dataset slug.
    dataset: String,
}

impl From<Dataset> for Form {
    fn from(dataset: Dataset) -> Self {
        Self {
            folder: dataset.folder,
            owner: dataset.owner,
            dataset: dataset.dataset,
            ..Self::default()
        }
    }
}

#[derive(Args)]
pub struct Training {
    #[command(flatten)]
    dataset: Dataset,
    /// Existing detection project slug.
    project: String,
    /// Existing model slug.
    model: String,
    #[arg(long,default_value_t=Form::default().gpu)]
    gpu: String,
    #[arg(long,default_value_t=Form::default().weights)]
    weights: String,
    #[arg(long,default_value_t=Form::default().epochs)]
    epochs: u32,
    #[arg(long,default_value_t=Form::default().imgsz)]
    imgsz: u32,
    #[arg(long,default_value_t=Form::default().batch)]
    batch: u32,
}

impl From<Training> for Form {
    fn from(t: Training) -> Self {
        Self {
            project: t.project,
            model: t.model,
            gpu: t.gpu,
            weights: t.weights,
            epochs: t.epochs,
            imgsz: t.imgsz,
            batch: t.batch,
            ..t.dataset.into()
        }
    }
}

fn approve(estimate: &str, phrase: &str) -> Result<String> {
    ensure!(
        io::stdin().is_terminal() && io::stdout().is_terminal(),
        "Paid training requires an interactive terminal. Use cloud estimate to preview the cost."
    );
    let mut answer = String::new();
    println!("{estimate}");
    print!("Type {phrase} to approve these charges and start once. Press Enter to cancel. ");
    io::stdout().flush()?;
    io::stdin().read_line(&mut answer)?;
    Ok(answer)
}

impl Command {
    pub fn run(self) -> Result<String> {
        let client = Http::new(credential(None)?)?;
        self.execute(&client, &cloud::state_dir()?, approve)
    }
    pub(super) fn execute(
        self,
        api: &dyn Transport,
        state: &Path,
        accept: impl FnOnce(&str, &str) -> Result<String>,
    ) -> Result<String> {
        let paid = matches!(self, Self::Train(_));
        let (form, action) = match self {
            Self::Account => return Ok(format!("Connected workspace {}", cloud::account(api)?)),
            Self::Upload(d) => (d.into(), Action::Upload),
            Self::Check(d) => (d.into(), Action::Check),
            Self::Estimate(t) | Self::Train(t) => (t.into(), Action::Estimate),
            Self::Status(d) => (d.into(), Action::Monitor),
            Self::Prepare(d) => (d.into(), Action::Prepare),
        };
        let session = Session {
            api,
            state,
            form: &form,
        };
        match session.run(action)? {
            Outcome::Message(message) => Ok(message),
            Outcome::Estimated(quote) => {
                let model = format!("{}/{}/{}", form.owner, form.project, form.model);
                let estimate = format!(
                    "Dataset {}/{}\nModel {model} with {} on {}\n{} epochs, {} px, batch {}\n{}",
                    form.owner,
                    form.dataset,
                    form.weights,
                    form.gpu,
                    form.epochs,
                    form.imgsz,
                    form.batch,
                    quote.billing
                );
                if !paid {
                    return Ok(estimate);
                }
                let phrase = format!("TRAIN {model}");
                let answer = accept(&estimate, &phrase)?;
                if answer.trim_end_matches(['\r', '\n']) != phrase {
                    return Ok("Cancelled. No training request sent.".into());
                }
                let Outcome::Message(message) = session.run(Action::Start(quote))? else {
                    bail!("Unexpected response. Check training status before retrying")
                };
                Ok(message)
            }
        }
    }
}
