//! Hold the actual spectator camera at the same tick for each repeated depth draw.
use super::{
    actors, boundary,
    capture::{check_entries, digest, save, save_png},
    diagnostics::Listener,
    display::Display,
    document,
    files::Component,
    frames::{Samples, Sequence},
    hero::{Job, Mode, check_install},
    player::{Player, WARMUP, World},
    recording::Recording,
    view::require_view,
    with_client,
};
use crate::install::sha;
use crate::{
    client_receipt::Actor,
    render_filter::{Filter, Item},
};
use anyhow::{Context, Result, ensure};
use flate2::{Compression, write::ZlibEncoder};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::Write,
    path::{Path, PathBuf},
};

struct Draw {
    pixels: Vec<u8>,
    depth: Vec<u8>,
}
struct Follow<'a> {
    entity: u16,
    serial: u32,
    lead: u32,
    mode: Mode,
    layout: &'a Component,
    display: &'a Display,
    hidden: bool,
    selection: Option<&'a actors::Selection>,
    filter: Option<&'a Filter<'a>>,
    excluded: Vec<Actor>,
    items: Vec<Item>,
    primary: Option<Value>,
    draws: BTreeMap<Mode, Draw>,
}
impl Follow<'_> {
    fn phase(&self, step: u32) -> Mode {
        self.mode.passes()[usize::from(step > self.lead + 16)]
    }
}
impl Samples for Follow<'_> {
    fn last_step(&self) -> u32 {
        self.lead + 16 * self.mode.passes().len() as u32
    }
    fn sampled(&self, step: u32) -> bool {
        step > self.lead && step <= self.last_step() && (step - self.lead).is_multiple_of(8)
    }
    fn is_hidden(&self, id: u16) -> bool {
        (self.hidden && self.entity == id)
            || self.excluded.iter().any(|a| a.entity == id)
            || self.items.iter().any(|m| m.entity == id && m.excluded)
    }
    fn begin(&mut self, p: &Player, step: u32) -> Result<()> {
        if step >= self.lead.saturating_sub(2).max(1) {
            self.display.check()?;
            if let (Some(filter), Some(selection)) = (self.filter, self.selection) {
                let hits = selection.hits(p.relative());
                self.items = actors::observe_items(p, filter, hits, self.layout)?;
                self.excluded = actors::cast(p, None, step > self.lead)?
                    .into_iter()
                    .filter(|a| a.drawable && !filter.actor(a, hits))
                    .collect();
                actors::show_items(p, &self.items, self.layout, false)?;
                actors::show(p, &self.excluded, self.layout, false)?;
            }
            if self.phase(step) == Mode::Hidden && !self.is_hidden(self.entity) {
                actors::show_member(p, self.entity, self.serial, self.layout, false)?;
                self.hidden = true;
            }
        }
        Ok(())
    }
    fn restore(&mut self, p: &Player) -> Result<()> {
        if self.hidden {
            actors::show_member(p, self.entity, self.serial, self.layout, true)?;
            self.hidden = false;
        }
        actors::show(p, &self.excluded, self.layout, true)?;
        actors::show_items(p, &self.items, self.layout, true)?;
        self.excluded.clear();
        self.items.clear();
        Ok(())
    }
    fn measure(&mut self, p: &Player, step: u32, frame: &Value, pixels: &[u8]) -> Result<()> {
        self.display.check()?;
        ensure!(
            self.sampled(step) && !self.hidden && self.excluded.is_empty() && self.items.is_empty(),
            "Unfinished hero draw"
        );
        let depth = p.rt.target()?.depth(p.rt.host)?;
        let primary = self.primary.get_or_insert_with(|| frame.clone());
        require_view(
            primary == frame,
            "Camera or subject changed during repeated draws",
        )?;
        let key = self.phase(step);
        if let Some(draw) = self.draws.get(&key) {
            require_view(draw.depth == depth, "Depth changed during the repeat")?;
        } else {
            self.draws.insert(
                key,
                Draw {
                    pixels: pixels.to_vec(),
                    depth,
                },
            );
        }
        Ok(())
    }
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Task {
    pub game: PathBuf,
    pub demo: PathBuf,
    pub mode: Mode,
    pub job: Job,
}

pub(crate) fn follow_worker() -> Result<()> {
    let Task {
        game,
        demo,
        mode,
        job,
    } = serde_json::from_value(document(Path::new("job.json"))?)?;
    let result = Path::new("result");
    check_entries(result, [])?;
    job.check()?;
    ensure!(
        (job.config.visibility == mode || job.config.visibility.passes().contains(&mode))
            && (mode != Mode::Both || job.events.len() == 1),
        "Invalid visibility sequence"
    );
    boundary::closed()?;
    let h = &job.config.header;
    let build = job.config.installation.build;
    let width = job.config.width;
    let height = width * 9 / 16;
    check_install(&game, &job.config)?;
    let path = std::env::current_dir()?.join("playback.dem");
    std::io::copy(&mut File::open(&demo)?, &mut File::create_new(&path)?)?;
    let first = job.events[0].shot(h, build);
    let recording = Recording::inspect(&path, &first, None, None)?;
    let mut selection = job.config.render.clone();
    if let Some(keys) = &mut selection {
        let catalog = crate::npc::Catalog::current(&crate::home()?)?;
        ensure!(
            keys.units == catalog.render_units(&keys.classes),
            "Changed playback unit selection"
        );
        let shots = job
            .events
            .iter()
            .map(|event| event.shot(h, build))
            .collect::<Vec<_>>();
        keys.resolve(&path, &shots)?;
    }
    let filter = selection.as_ref().map(actors::Selection::filter);
    ensure!(
        recording.last_tick >= job.events.last().unwrap().tick,
        "Follow tick outside replay"
    );
    let mut records = BTreeMap::new();
    for &pass in mode.passes() {
        fs::create_dir(result.join(pass.name()))?;
        records.insert(pass, Vec::new());
    }
    let mode = super::Launch::Replay;
    let (groups, modules, checks, messages) = with_client(&game, width, mode, |rt, endpoints| {
        ensure!(
            rt.host.files.build == build
                && rt.host.files.version == h.client
                && rt.host.files.extended,
            "Client changed"
        );
        let log = Listener::start(rt)?;
        let entry = super::player::Entry {
            lead: WARMUP,
            trace: false,
            trial: Default::default(),
        };
        let groups = World::playback(rt, &path, &recording, &first, entry, |world| {
            Display::with(rt, true, |display| {
                let p = &world.player;
                let layout = actors::layout(p)?;
                let mut held = None;
                for e in &job.events {
                    let shot = e.shot(h, build);
                    endpoints.check()?;
                    let lead = shot
                        .tick
                        .checked_sub(p.relative())
                        .context("Reversed follow clock")?;
                    ensure!(
                        (1..=128).contains(&lead) && (held.is_some() || lead == WARMUP),
                        "Invalid follow clock"
                    );
                    let mut probe = Follow {
                        entity: e.subject.entity,
                        serial: e.subject.serial,
                        lead,
                        mode,
                        layout: &layout,
                        display: display.context("Missing display checks")?,
                        hidden: false,
                        selection: selection.as_ref(),
                        filter: filter.as_ref(),
                        excluded: Vec::new(),
                        items: Vec::new(),
                        primary: None,
                        draws: BTreeMap::new(),
                    };
                    let frame = Sequence {
                        world,
                        messages: &log,
                        shot: &shot,
                        follow: Some((e.subject.hero, e.subject.team)),
                        advance_free: false,
                        held: held.as_ref(),
                    }
                    .capture(
                        endpoints,
                        Some(&mut probe),
                        None,
                        Default::default(),
                    )?;
                    log.check()?;
                    ensure!(
                        probe.primary.as_ref() == Some(&frame.frame),
                        "Unsettled replay"
                    );
                    held = Some(frame.held);
                    for (pass, rows) in &mut records {
                        let draw = probe.draws.remove(pass).context("Missing follow sample")?;
                        let base = result.join(pass.name()).join(e.tick.to_string());
                        let png = base.with_extension("png");
                        save_png(&png, width, height, &draw.pixels)?;
                        if job.config.visibility == Mode::Both {
                            let mut z = ZlibEncoder::new(
                                File::create_new(base.with_extension("z"))?,
                                Compression::fast(),
                            );
                            z.write_all(&draw.depth)?;
                            z.finish()?;
                        }
                        rows.push(json!({"frame":frame.frame,"png":sha(&png)?,"depth":digest(&draw.depth)}));
                    }
                }
                endpoints.check()?;
                Ok(world.groups.clone())
            })
        })?;
        let modules = rt.host.verify_loaded()?;
        endpoints.check()?;
        Ok((groups, modules, endpoints.checks, log.snapshot()?))
    })?;
    check_install(&game, &job.config)?;
    ensure!(
        sha(&path)? == h.recording && sha(&demo)? == h.recording,
        "Recording changed"
    );
    for (pass, rows) in records {
        save(
            &result.join(pass.name()).join("capture.json"),
            &json!({"mode":pass,"records":rows,"modules":modules,"endpoint_checks":checks,"groups":groups,"warnings":messages.warnings,"missing":messages.missing,"glow":false}),
        )?;
    }
    Ok(())
}
