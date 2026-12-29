//! Offline map-only worker. All native objects belong to the child process.
use super::ffi::P;

macro_rules! scene_call {
    ($host:expr,$obj:expr,$key:expr,$n:expr,$r:ty $(,$t:ty=>$a:expr)* $(,)?)=>{{
        let (receiver,code)=$host.checked_for($obj,$key,$n)?;
        call!(code,$r,usize=>receiver $(,$t=>$a)*)
    }}
}

fn store<T: Copy>(address: P, value: T) {
    assert!(address >= 0x10000, "Missing scene object");
    unsafe {
        (address as *mut T).write_unaligned(value);
    }
}

mod actors;
mod atmosphere;
mod backdrop;
mod camera;
mod environment;
mod geometry;
mod ledger;
mod map;
mod ownership;
mod resources;

mod frame;
mod layers;
mod lighting;

use super::host::Host;
use crate::{
    engine::{display::Display, profile_digest},
    install::sha,
    read,
    world::PACKAGES,
};
use actors::Cast;
use anyhow::{Context, Result, ensure};
use camera::Viewport;
use frame::Frame;
use geometry::{Actor, Asset, Objects, Props};
use ledger::{CHANNELS, Mount, SNOW, World};
use ownership::{Groups, Omissions, channels, digest};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};

#[derive(Deserialize)]
struct View {
    mode: String,
    position: [f64; 3],
    angles: [f64; 2],
    tick: u32,
    engine: u32,
}
#[derive(Deserialize)]
struct Shot {
    index: usize,
    view: View,
    identities: Vec<(u32, u32, String)>,
    omission_codes: Vec<u32>,
}
#[derive(Deserialize)]
struct Task {
    schema: u32,
    rows: Vec<Shot>,
    width: u32,
    game: PathBuf,
    cache: PathBuf,
    entries: PathBuf,
    display: crate::engine::display::Receipt,
    save_omissions: bool,
}
#[derive(Deserialize)]
struct Motion {
    source: Value,
    ledger: String,
    snapshots: Vec<Actor>,
    assets: BTreeMap<String, Asset>,
    breakables: Props,
}

type Actors<'a> = BTreeMap<u32, Vec<&'a Actor>>;

fn validate<'a>(job: &Task, motion: &'a Motion) -> Result<Actors<'a>> {
    ensure!(
        job.schema == 1 && matches!(job.width, 640 | 1280 | 2560),
        "Unsupported scene request"
    );
    let ticks = job
        .rows
        .iter()
        .map(|r| r.view.tick)
        .collect::<BTreeSet<_>>();
    let mut groups: Actors = BTreeMap::new();
    for a in &motion.snapshots {
        if ticks.contains(&a.tick) {
            groups.entry(a.tick).or_default().push(a);
        }
    }
    let mut indices = BTreeSet::new();
    for s in &job.rows {
        let v = &s.view;
        ensure!(
            indices.insert(s.index)
                && v.mode == "fly"
                && v.position.iter().chain(&v.angles).all(|f| f.is_finite()),
            "Invalid camera"
        );
        let actors = groups
            .get(&v.tick)
            .context("No actors for requested tick")?;
        ensure!(
            actors.iter().all(|a| a.net == v.engine)
                && actors
                    .iter()
                    .map(|a| (a.entity, a.serial, &a.kind))
                    .eq(s.identities.iter().map(|(e, n, k)| (*e, *n, k))),
            "Replay identity or clock mismatch"
        );
        Groups::new(actors.len(), &s.omission_codes)?;
        ensure!(
            !job.save_omissions || s.omission_codes.is_empty(),
            "Individual omissions required"
        );
    }
    Ok(groups)
}

fn save(base: &Path, extension: &str, bytes: &[u8]) -> Result<()> {
    File::create_new(base.with_extension(extension))?.write_all(bytes)?;
    Ok(())
}

struct Stage<'a> {
    host: &'static Host,
    task: &'a Task,
    assets: &'a BTreeMap<String, Asset>,
    target: &'a Path,
    mount: &'a Mount,
    display: &'a Display,
    map: &'a map::Midtown,
    environment: &'a environment::Environment,
    lighting: &'a mut lighting::Lighting,
    draws: &'a mut layers::Dispatches,
}
impl Stage<'_> {
    fn capture(&mut self, shot: &Shot, actors: &[&Actor], objects: &Objects<'_>) -> Result<Value> {
        let task = self.task;
        let vp = Viewport::new(task.width, task.width * 9 / 16);
        let base = self.target.join(shot.index.to_string());
        let mut cast = Cast::spawn(
            self.host,
            self.environment.snow.is_some(),
            &self.mount.models,
            &task.cache,
            self.assets,
            actors,
            objects,
        )?;
        self.map.update(self.environment)?;
        let view = &shot.view;
        let mut frame = Frame::new(
            self.environment,
            self.lighting,
            self.draws,
            vp,
            view.position,
            view.angles,
        );
        let groups = Groups::new(actors.len(), &shot.omission_codes)?;
        cast.hide(|_| false)?;
        let (hdr, full) = frame.render()?;
        cast.hide(|_| true)?;
        let (background, empty) = frame.render()?;
        let mut omit = Omissions::new(&full, &empty, &hdr, self.display, &groups)?;
        for pass in 0..groups.passes {
            cast.hide(|i| groups.excludes(pass, i))?;
            let (rgb, z) = frame.render()?;
            omit.observe(&rgb, &z)?;
            if task.save_omissions && rgb != hdr {
                save(&base, &format!("without-{}.hdr", pass + 1), &rgb)?;
            }
        }
        let mut masks = omit.decode()?;
        cast.hide(|_| false)?;
        let (again, restored) = frame.render()?;
        masks.checks.restored_color = hdr == again;
        masks.checks.restored_depth = full == restored;
        self.map.flush()?;
        cast.close()?;
        let depth_ids = bytemuck::cast_slice(&masks.depth);
        let colors = bytemuck::cast_slice(&masks.color);
        save(&base, "empty", &background)?;
        save(&base, "hdr", &hdr)?;
        save(&base, "ids", depth_ids)?;
        save(&base, "colorids", colors)?;
        let original = channels(&hdr)?;
        let repeated = if hdr == again {
            original.clone()
        } else {
            channels(&again)?
        };
        Ok(json!({
            "breakables":objects.receipt,"snow":frame.snow,"color_ids":digest(colors),
            "omission_colors":masks.hashes,"ambiguous_color":masks.ambiguous_color,
            "nonfinite_omissions":masks.nonfinite,"channels":original,"restored_channels":repeated,
            "index":shot.index,"passes":groups.passes+3,"omission_codes":shot.omission_codes,
            "check":masks.checks,"color":digest(&hdr),"depth":digest(bytemuck::cast_slice(&full)),
            "restored_color":digest(&again),"restored_depth":digest(bytemuck::cast_slice(&restored)),
            "background_depth":digest(bytemuck::cast_slice(&empty)), "background_color":digest(&background),
            "ids":digest(depth_ids)
        }))
    }
}

fn segment(folder: PathBuf, begin: usize, end: usize) -> Result<()> {
    let root = std::env::current_dir()?.canonicalize()?;
    let target = root.join(&folder).canonicalize()?;
    ensure!(
        !folder.is_absolute()
            && folder.components().count() == 1
            && target.is_dir()
            && target.parent() == Some(root.as_path())
            && fs::read_dir(&target)?.next().is_none(),
        "Invalid segment folder"
    );
    let mut task: Task = read(&root.join("job.json"))?;
    ensure!(begin < end && end <= task.rows.len(), "Invalid segment");
    let home = replaylab::home()?.canonicalize()?;
    task.cache = task.cache.canonicalize()?;
    task.entries = task.entries.canonicalize()?;
    ensure!(
        task.cache == home.join("actors").canonicalize()?
            && task.entries.starts_with(&home)
            && task
                .entries
                .file_name()
                .is_some_and(|n| n == "entries.jsonl"),
        "Unexpected asset paths"
    );
    let world: World = read(&root.join("world.json"))?;
    let motion: Motion = read(&root.join("motion.json"))?;
    ensure!(
        world.verified_payloads
            && world.package_order == PACKAGES
            && world.ledger == motion.ledger
            && sha(&task.entries)? == world.ledger
            && world.source == motion.source,
        "Unverified world or motion ledger"
    );
    let rows = validate(&task, &motion)?;
    let entities = atmosphere::metadata(&fs::read_to_string(root.join("entities.txt"))?)?;
    let sky = entities
        .iter()
        .find(|r| r["classname"] == "env_sky")
        .and_then(|r| r["skyname"].as_str())
        .context("Missing sky")?;
    let mut names = BTreeSet::from([sky]);
    if atmosphere::winter(sky) {
        names.insert(SNOW);
    }
    for a in rows.values().flatten() {
        names.insert(
            &motion
                .assets
                .get(&a.assets)
                .context("Unknown actor asset")?
                .model,
        );
    }
    let mut objects = BTreeMap::new();
    for (&tick, actors) in &rows {
        let props = motion.breakables.at(tick, actors[0].net, actors)?;
        names.extend(props.props.iter().map(|p| p.0));
        objects.insert(tick, props);
    }
    let materials = world.world.materials(&task.entries, names)?;
    let color = &task.display;
    ensure!(
        world
            .world
            .files
            .get(&color.asset)
            .is_some_and(|r| r.sha256 == color.asset_sha256),
        "Wrong display source"
    );
    let payload = fs::read(root.join("display.bin"))?;
    ensure!(
        digest(&payload) == color.display_sha256,
        "Display settings changed"
    );
    let display = Display::restore(&payload, (task.width * task.width * 9 / 16) as usize)?;
    drop(payload);
    let mut draws = layers::Dispatches::default();
    let result = super::with_renderer(&task.game, super::Launch::Replay, |host, offline| {
        let mount = materials.verify(host, &world.world)?;
        let adapter = &host.adapter.get().context("No renderer adapter")?.1;
        lighting::observe_materials(host)?;
        let mut resources = resources::Resources::new(host);
        resources.startup()?;
        let mut map = map::Midtown::new(host)?;
        resources.textures(&materials.textures)?;
        let mut light = lighting::Lighting::new(host)?;
        let mut env = environment::Environment::load(host, &entities, &world.world)?;
        light.ready()?;
        let mut frames = vec![];
        let mut stage = Stage {
            host,
            task: &task,
            assets: &motion.assets,
            target: &target,
            mount: &mount,
            display: &display,
            map: &map,
            environment: &env,
            lighting: &mut light,
            draws: &mut draws,
        };
        for request in &task.rows[begin..end] {
            offline.offline()?;
            super::stage("rendering", &format!("camera {}", request.index));
            let tick = request.view.tick;
            frames.push(stage.capture(request, &rows[&tick], &objects[&tick])?);
        }
        env.close()?;
        light.close()?;
        map.close()?;
        resources.close()?;
        host.verify_loaded()?;
        Ok(
            json!({"schema":1,"frames":frames,"requested_textures":materials.textures.len(),
            "unresolved":[], "world_material_gaps":world.world.material_gaps(),"world_unresolved":world.world.unresolved.len(),
            "profile":profile_digest(),"mounted":mount.receipt,"adapter":adapter,"lightmaps":CHANNELS}),
        )
    })?;
    serde_json::to_writer(File::create_new(target.join("result.json"))?, &result)?;
    Ok(())
}

pub(crate) fn run(folder: PathBuf, begin: usize, end: usize) -> Result<()> {
    match segment(folder, begin, end) {
        Err(err) if err.is::<frame::ReadbackError>() => {
            eprintln!("{err:#}");
            std::process::exit(74)
        }
        other => other,
    }
}
