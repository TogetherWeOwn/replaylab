use crate::{archive, batch, library::*};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs,
    io::{BufRead, BufReader},
    path::{Path, PathBuf},
};

#[derive(clap::Args, Clone)]
pub struct Player {
    #[arg(value_name = "MATCH")]
    pub mid: u32,
    pub tick: u32,
    pub hero: u32,
    pub output: PathBuf,
    #[arg(long, default_value = "installed")]
    pub build: String,
    #[arg(long, default_value_t = 1)]
    pub frames: u32,
    #[arg(long, default_value_t = 1)]
    pub step: u32,
    #[arg(long)]
    pub hidden: bool,
    #[arg(long, default_value_t = 640)]
    pub width: u32,
    /// Hide everything outside the profile's class selection before drawing the preview.
    #[arg(long)]
    pub profile: Option<PathBuf>,
}

impl Player {
    fn mode(&self) -> &'static str {
        if self.hidden { "hidden" } else { "visible" }
    }
    pub fn render(&self) -> Result<()> {
        let selected = self
            .profile
            .as_deref()
            .map(|file| -> Result<_> {
                let names: Vec<String> = serde_json::from_value(read(file)?["classes"].clone())?;
                Ok(batch::selection(&names)?.requested)
            })
            .transpose()?;
        self.render_selected(selected.as_deref())
    }

    pub fn render_selected(&self, selected: Option<&[String]>) -> Result<()> {
        ensure!(
            selected.is_none_or(|keys| !keys.is_empty()),
            "Choose an entity for playback"
        );
        ensure!(
            self.hero > 0
                && self.mid > 0
                && self.tick >= 9
                && self.frames > 0
                && self.step > 0
                && matches!(self.width, 640 | 1280),
            "Invalid playback range or width"
        );
        let last = self
            .step
            .checked_mul(self.frames - 1)
            .and_then(|d| self.tick.checked_add(d))
            .context("Tick overflow")?;
        let root = home()?;
        let _lock = batch::lock(&root.join("Studio/render"))?;
        let output = std::path::absolute(&self.output)?;
        ensure!(!output.try_exists()?, "Choose a new playback folder");
        let parent = output.parent().context("Missing parent")?;
        fs::create_dir_all(parent)?;
        let (game, source) = archive::doctor(&root, &self.build)?;
        ensure!(
            !parent.canonicalize()?.starts_with(&game),
            "Keep playback outside the game"
        );
        let rec = local(&root)?
            .into_iter()
            .find(|r| r.match_id == self.mid)
            .context("Replay missing")?;
        ensure!(source["client"] == rec.client, "Wrong client");
        let tracks = root.join("Studio/tracks");
        fs::create_dir_all(&tracks)?;
        let track = tracks.join(format!("{}.jsonl", self.mid));
        if !track.try_exists()? {
            batch::run(
                native(&root, &self.build)?
                    .arg("hero-track")
                    .arg(self.mid.to_string())
                    .arg(&track),
            )?;
        }
        let mut lines = BufReader::new(fs::File::open(&track)?).lines();
        let header: Value = serde_json::from_str(&lines.next().context("Empty track")??)?;
        ensure!(
            header["match"] == self.mid
                && header["client"] == rec.client
                && header["recording"] == rec.sha256
                && header["stride"] == 1
                && header["offset"] == 0
                && header["tick_rate"] == 64,
            "Track does not match recording"
        );
        let mut ticks = BTreeMap::new();
        for line in lines {
            let row: Value = serde_json::from_str(&line?)?;
            let tick: u32 = serde_json::from_value(row["tick"].clone())?;
            if tick > last {
                break;
            }
            if tick < self.tick || !(tick - self.tick).is_multiple_of(self.step) {
                continue;
            }
            let mut candidates = row["heroes"]
                .as_array()
                .context("Missing roster")?
                .iter()
                .filter(|h| h["hero"] == self.hero);
            let mut event = candidates
                .next()
                .with_context(|| format!("Hero unavailable at tick {tick}"))?
                .clone();
            event["tick"] = json!(tick);
            event["engine_tick"] = row["engine_tick"].clone();
            ensure!(
                candidates.next().is_none() && ticks.insert(tick, event).is_none(),
                "Ambiguous hero sample"
            );
        }
        ensure!(
            ticks.len() == self.frames as usize,
            "Missing hero ticks in requested interval"
        );
        let tmp = tempfile::tempdir_in(parent)?;
        let captures = tmp.path().join("captures");
        let mut command = native(&root, &self.build)?;
        command.arg("hero-batch").arg(&track);
        if let Some(keys) = selected {
            let file = tmp.path().join("render-classes.json");
            save(&file, &json!(keys))?;
            command.arg("--render-class-file").arg(file);
        }
        batch::run(
            command
                .args([
                    "--every",
                    &self.step.to_string(),
                    "--offset",
                    &(self.tick % self.step).to_string(),
                    "--start",
                    &self.tick.to_string(),
                    "--stop",
                    &(u64::from(last) + 1).to_string(),
                    "--heroes",
                    &self.hero.to_string(),
                    "--visibility",
                    self.mode(),
                    "--width",
                    &self.width.to_string(),
                    "--render",
                    "--out",
                ])
                .arg(&captures),
        )?;
        let stage = tmp.path().join("frames");
        fs::create_dir(&stage)?;
        for entry in fs::read_dir(captures)? {
            let dir = entry?.path();
            if !dir.is_dir() {
                continue;
            }
            self.collect(&dir, &stage, &header, &source, &mut ticks, selected)?;
        }
        ensure!(ticks.is_empty(), "Missing playback images");
        fs::rename(stage, output)?;
        Ok(())
    }

    fn collect(
        &self,
        dir: &Path,
        stage: &Path,
        header: &Value,
        source: &Value,
        ticks: &mut BTreeMap<u32, Value>,
        selected: Option<&[String]>,
    ) -> Result<()> {
        let file = dir.join("review.json");
        ensure!(
            sha(&file)? == read(&dir.join("seal.json"))?,
            "Changed playback receipt"
        );
        let report = read(&file)?;
        let job = &report["job"];
        ensure!(
            job.get("render").map(|r| &r["classes"]) == selected.map(|s| json!(s)).as_ref(),
            "Playback selection changed"
        );
        ensure!(
            job["header"] == *header
                && job["installation"]["build"] == source["build"]
                && job["width"] == self.width
                && job["visibility"] == self.mode()
                && report["status"] == "review"
                && report["labels_produced"] == 0,
            "Held or unrelated playback frames"
        );
        let events = job["events"].as_array().context("Missing events")?;
        let frames = report["frames"].as_array().context("Missing frames")?;
        ensure!(events.len() == frames.len(), "Incomplete playback");
        for (event, row) in events.iter().zip(frames) {
            let t: u32 = serde_json::from_value(event["tick"].clone())?;
            let f = &row["frame"];
            ensure!(
                ticks.remove(&t).as_ref() == Some(event)
                    && f["tick"] == t
                    && f["engine_tick"] == event["engine_tick"]
                    && f["subjects"][0]["entity"] == event["entity"]
                    && f["subjects"][0]["serial"] == event["serial"]
                    && f["observer_mode"] == 2
                    && f["camera"].is_array()
                    && f["camera"] == f["session_camera"],
                "Wrong playback actor or clock"
            );
            let mode = self.mode();
            let image = stage.join(format!("{t}.png"));
            fs::copy(dir.join(format!("{t}-{mode}.png")), &image)?;
            let digest = sha(&image)?;
            ensure!(
                row["images"][mode] == digest
                    && image::image_dimensions(&image)? == (self.width, self.width * 9 / 16),
                "Changed playback image"
            );
            save(
                &stage.join(format!("{t}.json")),
                &json!({"match":self.mid,"tick":t,"hero":self.hero,"width":self.width,"mode":mode,"camera":f["camera"],"objects":null,"png":digest,"recording":header["recording"],"event":event,"render_classes":selected}),
            )?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn accept_only_previews_with_the_ordered_selection_that_was_drawn() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        let image = root.join("19628-visible.png");
        image::RgbImage::new(640, 360).save(&image)?;
        let header = json!({"match":160831735,"recording":"9".repeat(64)});
        let source = json!({"build":27678042});
        let event = json!({"entity":95,"serial":300,"tick":19628,"engine_tick":23390});
        let camera = json!([10, 20, 30, 40, 50, 0, 106]);
        let frame = json!({"tick":19628,"engine_tick":23390,"subjects":[event],"observer_mode":2,"camera":camera,"session_camera":camera});
        let selected = vec![
            "trooper_medic_sapphire".to_owned(),
            "trooper_ranged_sapphire".to_owned(),
        ];
        let report = json!({"status":"review","labels_produced":0,"job":{"events":[event],"header":header,"installation":source,
            "width":640,"visibility":"visible","render":{"classes":selected}},
            "frames":[{"frame":frame,"images":{"visible":sha(&image)?}}]});
        let receipt = root.join("review.json");
        save(&receipt, &report)?;
        save(&root.join("seal.json"), &json!(sha(&receipt)?))?;
        let out = root.join("verified");
        fs::create_dir(&out)?;
        let player = Player {
            mid: 160831735,
            tick: 19628,
            hero: 6,
            output: out.clone(),
            build: "installed".into(),
            frames: 1,
            step: 1,
            hidden: false,
            width: 640,
            profile: None,
        };
        let mut ticks = BTreeMap::from([(19628, event)]);
        for wrong in [
            None,
            Some(&["hero_6".into()][..]),
            Some(&[selected[1].clone(), selected[0].clone()][..]),
        ] {
            let err = player
                .collect(root, &out, &header, &source, &mut ticks, wrong)
                .unwrap_err();
            assert!(err.to_string().contains("Playback selection changed"));
            assert!(fs::read_dir(&out)?.next().is_none());
        }
        player.collect(root, &out, &header, &source, &mut ticks, Some(&selected))?;
        assert!(ticks.is_empty());
        assert_eq!(
            read(&out.join("19628.json"))?["render_classes"],
            json!(selected)
        );
        assert_eq!(sha(&out.join("19628.png"))?, sha(&image)?);
        Ok(())
    }
}
