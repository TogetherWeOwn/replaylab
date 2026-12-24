//! Source 2 stills are review evidence. Only a separate, complete visual review
//! may turn a frame into an exhaustively labelled training sample.
use crate::{content, install, npc, plan::fights::review, read, replay, world, write};
use anyhow::{Context, Result, bail, ensure};
use clap::Args;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::process::Command;

#[path = "engine_batch.rs"]
pub(crate) mod batch;
#[path = "engine_display.rs"]
mod display;
#[path = "engine_visibility.rs"]
pub(crate) mod visibility;

#[derive(Args)]
pub(crate) struct Options {
    /// Output of offline-plan for the installed build.
    plan: PathBuf,
    /// New directory for PNGs, instance masks and the evidence manifest.
    out: PathBuf,
    /// Zero-based queue rows, comma-separated. Default to the entire queue.
    #[arg(long, value_delimiter = ',')]
    rows: Vec<usize>,
    /// Width at 16:9. Use 640 or 1280 for diagnostic passes, 2560 for review.
    #[arg(long, default_value_t = 2560)]
    width: u32,
    /// Check one actor per omission for comparison against grouped rendering.
    #[arg(long)]
    individual: bool,
    /// Recheck every camera in a new engine process with one omission per actor.
    #[arg(long, conflicts_with = "individual")]
    confirm: bool,
}

#[derive(Deserialize)]
struct Motion {
    snapshots: Vec<Pose>,
    assets: BTreeMap<String, Model>,
}
#[derive(Deserialize)]
struct Pose {
    tick: u32,
    net: u32,
    entity: u32,
    serial: u32,
    kind: String,
    assets: String,
    mesh_group_mask: String,
    #[serde(default)]
    projections: Vec<Projection>,
}
#[derive(Deserialize)]
struct Model {
    model: String,
    model_id: String,
    model_sha256: String,
}
#[derive(Deserialize)]
struct Projection {
    camera: crate::pose::Camera,
    unbounded_xyxy: Option<[f64; 4]>,
    actor_sightlines: Option<Samples>,
}
#[derive(Deserialize)]
struct Samples {
    front_centers_xyxy_in_source: Option<[f64; 4]>,
    front_samples: Option<u64>,
}
#[derive(Serialize)]
struct Request<'a> {
    index: usize,
    view: &'a Value,
    identities: Vec<(u32, u32, &'a str)>,
    actors: Vec<Value>,
    omission_codes: Vec<u32>,
}
#[derive(Deserialize)]
struct Render {
    #[serde(flatten)]
    info: RenderInfo,
    frames: Vec<Rendered>,
}

#[derive(Deserialize, PartialEq)]
struct RenderInfo {
    schema: u32,
    adapter: String,
    lightmaps: Vec<String>,
    mounted: Mount,
    requested_textures: usize,
    world_material_gaps: BTreeMap<String, Vec<String>>,
    world_unresolved: usize,
    unresolved: Vec<String>,
    profile: String,
}
#[derive(Serialize, Deserialize, PartialEq)]
struct Breakables {
    engine: u32,
    vaults: usize,
    vault_actors: Vec<[u32; 2]>,
    active: usize,
    inactive: usize,
    held: usize,
    other_subclasses: usize,
    bind_pose: usize,
}
pub(crate) const VISIBILITY_SCHEMA: u32 = 3;

#[derive(Serialize, Deserialize, PartialEq)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
enum Snow {
    Inactive,
    Active {
        depth_sha256: String,
        surface_sha256: String,
        stable: bool,
    },
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Rendered {
    index: usize,
    breakables: Breakables,
    snow: Snow,
    passes: usize,
    color_ids: String,
    omission_colors: Vec<String>,
    ambiguous_color: u64,
    nonfinite_omissions: u64,
    channels: [String; 4],
    restored_channels: [String; 4],
    omission_codes: Vec<u32>,
    check: Checks,
    color: String,
    depth: String,
    restored_color: String,
    restored_depth: String,
    background_depth: String,
    background_color: String,
    ids: String,
}
#[derive(Serialize, Deserialize)]
struct Checks {
    nearer: u64,
    overlaps: u64,
    unowned: u64,
    outside: u64,
    foreground: u64,
    restored_color: bool,
    restored_depth: bool,
}

impl Rendered {
    fn holds(&self, foreground: u64) -> BTreeSet<&'static str> {
        let mut holds = BTreeSet::new();
        if self.breakables.held > 0 {
            holds.insert("unresolved_breakable");
        }
        if let Snow::Active {
            depth_sha256,
            surface_sha256,
            stable,
        } = &self.snow
            && (!stable
                || [depth_sha256, surface_sha256].iter().any(|digest| {
                    digest.len() != 64 || !digest.bytes().all(|b| b.is_ascii_hexdigit())
                }))
        {
            holds.insert("unstable_snow_occlusion");
        }
        let c = &self.check;
        if self.ambiguous_color > 0 {
            holds.insert("ambiguous_color_ownership");
        }
        if self.nonfinite_omissions > 0 {
            holds.insert("nonfinite_omission");
        }
        if !c.restored_color
            || self.color != self.restored_color
            || self.channels != self.restored_channels
        {
            if self.channels[..3] == self.restored_channels[..3]
                && self.channels[3] != self.restored_channels[3]
            {
                holds.insert("alpha_drift");
            } else {
                holds.insert("color_drift");
            }
        }
        if !c.restored_depth || self.depth != self.restored_depth {
            holds.insert("depth_drift");
        }
        if [c.nearer, c.overlaps, c.unowned, c.outside] != [0; 4] || c.foreground != foreground {
            holds.insert("inconsistent_depth");
        }
        holds
    }

    pub(crate) fn differences(&self, repeat: &Self, count: usize) -> BTreeSet<&'static str> {
        let mut reasons = BTreeSet::new();
        if !repeat.omission_codes.is_empty()
            || repeat
                .verify(self.index, count, self.check.foreground)
                .is_err()
        {
            reasons.insert("repeat_incomplete_or_unstable");
        }
        if self.breakables != repeat.breakables || self.snow != repeat.snow {
            reasons.insert("repeat_scenery");
        }
        if self.depth != repeat.depth || self.background_depth != repeat.background_depth {
            reasons.insert("repeat_depth");
        }
        if self.color != repeat.color
            || self.background_color != repeat.background_color
            || self.channels != repeat.channels
            || (self.omission_codes.is_empty() && self.omission_colors != repeat.omission_colors)
        {
            reasons.insert("repeat_color");
        }
        if self.ids != repeat.ids || self.color_ids != repeat.color_ids {
            reasons.insert("repeat_ownership");
        }
        reasons
    }

    pub(crate) fn check_scene(
        &self,
        view: &Value,
        actors: impl Iterator<Item = [u32; 2]>,
    ) -> Result<()> {
        let drawn = actors.collect::<BTreeSet<_>>();
        let ids = &self.breakables.vault_actors;
        ensure!(
            view["engine"] == self.breakables.engine
                && self.breakables.bind_pose <= self.breakables.active
                && ids.len() == self.breakables.vaults
                && ids.len() <= self.breakables.active
                && ids
                    .iter()
                    .all(|v| v[0] != 0 && !drawn.iter().any(|a| a[0] == v[0]))
                && ids.iter().map(|k| k[0]).collect::<BTreeSet<_>>().len() == ids.len(),
            "Inconsistent breakable evidence"
        );
        let watch: Vec<crate::plan::fights::Bystander> =
            serde_json::from_value(view["comparison"]["bystanders"].clone())?;
        ensure!(
            crate::plan::fights::represented(
                &watch,
                |key| drawn.contains(&key),
                |key| ids.contains(&key)
            ),
            "Incomplete camera cast"
        );
        Ok(())
    }

    pub(crate) fn verify(&self, index: usize, count: usize, foreground: u64) -> Result<()> {
        ensure!((1..65535).contains(&count), "Invalid actor count");
        if !self.omission_codes.is_empty() {
            ensure!(
                self.omission_codes == omission_codes(count)?,
                "Unrecognized omission groups"
            );
        }
        ensure!(
            self.index == index
                && self.omission_colors.len() + 3 == self.passes
                && self.passes == passes(count, &self.omission_codes)
                && self.holds(foreground).is_empty(),
            "Invalid camera or depth evidence for row {index}"
        );
        for hash in [
            &self.color,
            &self.depth,
            &self.background_color,
            &self.background_depth,
            &self.ids,
            &self.color_ids,
        ]
        .into_iter()
        .chain(&self.channels)
        .chain(&self.omission_colors)
        {
            ensure!(
                hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit()),
                "Invalid pass digest"
            );
        }
        Ok(())
    }
}

fn number(n: &Value) -> Result<u32> {
    n.as_u64()
        .and_then(|v| v.try_into().ok())
        .context("Missing or invalid frame identity")
}
fn chosen(rows: &[usize], n: usize) -> Result<Vec<usize>> {
    ensure!(n > 0, "No compatible encounters in this recording");
    if rows.is_empty() {
        return Ok((0..n).collect());
    }
    let mut seen = BTreeSet::new();
    ensure!(
        rows.iter().all(|i| *i < n && seen.insert(*i)),
        "Unknown or repeated row, expected unique indices from 0 to {}",
        n - 1
    );
    Ok(rows.to_vec())
}

// Equal weight makes the intersection of two distinct signatures invalid.
// A tied depth can then only hold a frame, never invent a third identity.
fn omission_codes(count: usize) -> Result<Vec<u32>> {
    ensure!((1..65535).contains(&count), "Invalid actor count");
    if count <= 4 {
        return Ok(Vec::new());
    }
    for bits in 4..=20 {
        let codes = (1u32..1u32 << bits)
            .filter(|id| id.count_ones() == bits / 2)
            .take(count)
            .collect::<Vec<_>>();
        if codes.len() == count {
            return Ok(codes);
        }
    }
    bail!("Actor set too large")
}

fn passes(count: usize, codes: &[u32]) -> usize {
    let masks = codes.iter().max().map_or(count, |v| v.ilog2() as usize + 1);
    masks + 3
}

fn actor_class(a: &replay::Actor, id: &str) -> Result<Option<String>> {
    let key = if a.kind == "CCitadelPlayerPawn" {
        let current = a.hero_model.as_ref().and_then(|m| m.current.as_deref());
        if a.living_hero() {
            ensure!(
                current == Some(id),
                "Replay hero model changed for {}. Observed {:?}, motion {}",
                a.entity,
                current,
                id
            );
        }
        if !a.living_hero() || !a.known_form() {
            return Ok(None);
        }
        format!("hero_{}", a.hero.context("Missing hero")?)
    } else {
        let Some(unit) = a.unit.as_ref() else {
            return Ok(None);
        };
        if !a.review_candidate() || !a.known_form() || unit.reason.is_some() {
            return Ok(None);
        }
        ensure!(
            unit.model.as_deref() == Some(id),
            "Replay NPC model changed for {}. Observed {:?}, motion {}",
            a.entity,
            unit.model,
            id
        );
        let Some(key) = unit.class.as_ref() else {
            return Ok(None);
        };
        key.clone()
    };
    Ok(npc::target(&key).then_some(key))
}

fn request<'a>(
    index: usize,
    view: &'a Value,
    frame: &replay::Frame,
    motion: &'a Motion,
    individual: bool,
) -> Result<Request<'a>> {
    ensure!(
        view["mode"] == "fly" && view["tick"] == frame.tick && view["engine"] == frame.net,
        "Replay clocks differ"
    );
    let comparison = &view["comparison"];
    let mut actors = Vec::new();
    let mut identities = Vec::new();
    let mut targets = [false; 2];
    let mut used = BTreeSet::new();
    for pose in motion.snapshots.iter().filter(|s| s.tick == frame.tick) {
        let key = [pose.entity, pose.serial];
        let actor = frame
            .actors
            .iter()
            .find(|a| [a.entity, a.serial] == key && a.kind == pose.kind)
            .context("Replay entity identity changed")?;
        ensure!(
            pose.net == frame.net && used.insert(pose.entity),
            "Repeated or stale snapshot"
        );
        let asset = motion
            .assets
            .get(&pose.assets)
            .context("Missing actor model")?;
        let source = actor_class(actor, &asset.model_id)?;
        let label = source.as_deref().map(npc::visual);
        if comparison["hero"] == json!(key) {
            targets[0] = true;
        }
        if comparison["unit"] == json!(key) {
            ensure!(
                label.is_none() || comparison["class"] == json!(label),
                "Unit class changed"
            );
            targets[1] = true;
        }
        let projection = pose
            .projections
            .iter()
            .find(|p| json!(p.camera.pose) == comparison["pose"]);
        let samples = projection.and_then(|p| p.actor_sightlines.as_ref());
        identities.push((key[0], key[1], pose.kind.as_str()));
        actors.push(json!({"actor":key,"team":actor.team,"source":source,"class":label,
              "mesh_group_mask":pose.mesh_group_mask,"model":asset.model,"model_sha256":asset.model_sha256,
              "geometry_xyxy_2560":projection.and_then(|p|p.unbounded_xyxy),
              "front_samples":samples.and_then(|s|s.front_samples),
              "front_centers_xyxy_2560":samples.and_then(|s|s.front_centers_xyxy_in_source)
        }));
    }
    ensure!(targets == [true, true], "Missing intended subject");
    let omission_codes = if individual {
        vec![]
    } else {
        omission_codes(actors.len())?
    };
    Ok(Request {
        index,
        view,
        actors,
        identities,
        omission_codes,
    })
}

const CHILD: &[(&str, &str)] = &[
    (
        "profile.json",
        include_str!("../native_replay/profile.json"),
    ),
    (
        "engine_host.py",
        include_str!("../native_replay/engine_host.py"),
    ),
    ("actors.py", include_str!("../native_replay/actors.py")),
    (
        "environment.py",
        include_str!("../native_replay/environment.py"),
    ),
    (
        "perspective.py",
        include_str!("../native_replay/perspective.py"),
    ),
    ("layers.py", include_str!("../native_replay/layers.py")),
    ("scene.py", include_str!("../native_replay/scene.py")),
    ("render.py", include_str!("../native_replay/render.py")),
];

pub(crate) fn profile_digest() -> String {
    use sha2::{Digest, Sha256};
    format!(
        "{:x}",
        Sha256::digest(include_bytes!("../native_replay/profile.json"))
    )
}

#[derive(Deserialize)]
struct Profile {
    verified_client: u32,
    modules: BTreeMap<String, String>,
}

#[derive(Serialize)]
struct Compatibility {
    profile: String,
    verified_client: u32,
    components: usize,
    changed: BTreeMap<String, Option<String>>,
}

impl Compatibility {
    fn inspect(game: &Path, profile: Profile) -> Result<Self> {
        let root = game.join("bin/win64");
        let mut changed = BTreeMap::new();
        let components = profile.modules.len();
        ensure!(components > 0, "Empty component profile");
        for (name, digest) in profile.modules {
            let file = root.join(format!("{name}.dll"));
            let observed = file.is_file().then(|| install::sha(&file)).transpose()?;
            if observed.as_ref() != Some(&digest) {
                changed.insert(name, observed);
            }
        }
        Ok(Self {
            profile: profile_digest(),
            verified_client: profile.verified_client,
            components,
            changed,
        })
    }

    fn check(&self) -> Result<()> {
        ensure!(
            self.changed.is_empty(),
            "Unverified engine components {}. Asset preparation is available but rendering needs a compatible profile.",
            self.changed.keys().cloned().collect::<Vec<_>>().join(", ")
        );
        Ok(())
    }
}

fn compatible(game: &Path) -> Result<Compatibility> {
    Compatibility::inspect(
        game,
        serde_json::from_str(include_str!("../native_replay/profile.json"))?,
    )
}

pub(crate) fn doctor(citadel: &Path, source: &install::Source) -> Result<()> {
    let check = compatible(citadel.parent().context("Game root")?)?;
    const PROBE: &str = concat!(
        "import struct,sys; print(sys.version.split()[0]); ",
        "sys.exit(not (sys.version_info >= (3,11) and struct.calcsize('P')==8))"
    );
    let result = Command::new("python")
        .args(["-I", "-B", "-c", PROBE])
        .output();
    println!(
        "{}",
        serde_json::to_string_pretty(&json!({"source":source,"native":check,
        "components_match":check.changed.is_empty(),
        "python":result.as_ref().ok().map(|r|String::from_utf8_lossy(&r.stdout).trim().to_owned()),
        "python_compatible":result.as_ref().is_ok_and(|r|r.status.success()),
        "scope":"File identity and Python only. Render one still to test the adapter and GPU."}))?
    );
    check.check()?;
    ensure!(
        result.is_ok_and(|r| r.status.success()),
        "Requires Python 3.11+ x64 on PATH"
    );
    Ok(())
}

#[derive(Serialize, Deserialize, PartialEq)]
pub(crate) struct Mount {
    midtown: Payload,
    additional: Payload,
}

#[derive(Serialize, Deserialize, PartialEq)]
struct Payload {
    files: usize,
    bytes: u64,
    sha256: String,
}

impl Mount {
    pub(crate) fn check(&self) -> Result<()> {
        for payload in [&self.midtown, &self.additional] {
            ensure!(
                payload.files > 0
                    && payload.bytes > 0
                    && payload.sha256.len() == 64
                    && payload.sha256.bytes().all(|v| v.is_ascii_hexdigit()),
                "Incomplete mounted resources"
            );
        }
        Ok(())
    }
}

fn prepare_child(work: &Path, game: &Path) -> Result<()> {
    for (name, data) in CHILD {
        fs::write(work.join(name), data)?;
    }
    let result = Command::new(install::vrf()?)
        .arg("-i")
        .arg(game.join("citadel/maps/dl_midtown.vpk"))
        .args([
            "-f",
            "maps/dl_midtown/entities/default_ents.vents_c",
            "-d",
            "-o",
            "-",
            "-q",
        ])
        .current_dir(work)
        .output()?;
    ensure!(
        result.status.success() && !result.stdout.is_empty(),
        "Unable to read Midtown environment"
    );
    fs::write(work.join("entities.txt"), result.stdout)?;
    Ok(())
}

const PASS_LIMIT: usize = 128;

fn segments(costs: impl IntoIterator<Item = usize>) -> Vec<Range<usize>> {
    let mut groups = Vec::new();
    let mut current = 0..0;
    let mut total = 0;
    for cost in costs {
        if total + cost > PASS_LIMIT && !current.is_empty() {
            let start = current.end;
            groups.push(current);
            current = start..start;
            total = 0;
        }
        total += cost;
        current.end += 1;
    }
    if !current.is_empty() {
        groups.push(current);
    }
    groups
}

fn invoke(work: &Path, rows: &Range<usize>) -> Result<(tempfile::TempDir, Render)> {
    let mut retried = false;
    let (dir, result) = loop {
        let target = tempfile::tempdir_in(work)?;
        const BOOT: &str = concat!(
            "import sys, pathlib; root=pathlib.Path.cwd(); sys.path.insert(0,str(root)); ",
            "from render import main; main(root, sys.argv[1:])"
        );
        let result = Command::new("python")
            .args(["-I", "-B", "-c", BOOT])
            .arg(
                target
                    .path()
                    .file_name()
                    .context("Missing segment folder")?,
            )
            .arg(rows.start.to_string())
            .arg(rows.end.to_string())
            .current_dir(work)
            .output()
            .context("Start Python 3.11+ x64 for Source 2")?;
        if result.status.code() != Some(74) || retried {
            break (target, result);
        }
        eprintln!(
            "GPU readback interrupted at requests {rows:?}. Retrying once in a new renderer."
        );
        retried = true;
    };
    if !result.status.success() {
        let errors = String::from_utf8_lossy(&result.stderr);
        let events = String::from_utf8_lossy(&result.stdout);
        let last = events
            .lines()
            .rev()
            .find(|l| l.starts_with("{\"event\""))
            .unwrap_or("");
        bail!(
            "Standalone renderer exited {}. Last event {}. {}",
            result.status,
            last,
            errors
                .chars()
                .rev()
                .take(1800)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect::<String>()
        );
    }
    let render: Render = read(&dir.path().join("result.json"))?;
    ensure!(
        render.info.schema == 1 && render.info.profile == profile_digest(),
        "Native adapter changed"
    );
    Ok((dir, render))
}

type IdMask = image::ImageBuffer<image::Luma<u16>, Vec<u16>>;

fn segment(raw: &[u8], w: u32, h: u32, count: usize) -> Result<IdMask> {
    ensure!(
        raw.len() == w as usize * h as usize * 2,
        "Incomplete instance surface"
    );
    let values = raw
        .chunks_exact(2)
        .map(|p| u16::from_le_bytes([p[0], p[1]]))
        .collect::<Vec<_>>();
    ensure!(
        values.iter().all(|&id| usize::from(id) <= count),
        "Unknown actor in instance surface"
    );
    IdMask::from_raw(w, h, values).context("Mask shape")
}

fn color_support(
    full: &image::RgbImage,
    empty: &image::RgbImage,
    mask: &IdMask,
) -> Result<(IdMask, u64)> {
    ensure!(
        full.dimensions() == empty.dimensions() && full.dimensions() == mask.dimensions(),
        "Incompatible visibility surfaces"
    );
    let mut support = mask.clone();
    let mut outside = 0;
    for ((a, b), id) in full.pixels().zip(empty.pixels()).zip(support.pixels_mut()) {
        if a == b {
            id[0] = 0;
        } else if id[0] == 0 {
            outside += 1;
        }
    }
    Ok((support, outside))
}

fn checked_surface(path: &Path, expected: &str) -> Result<Vec<u8>> {
    use sha2::{Digest, Sha256};
    let data = fs::read(path)?;
    ensure!(
        format!("{:x}", Sha256::digest(&data)) == expected,
        "Surface checksum failed"
    );
    Ok(data)
}

fn publish(
    work: &Path,
    out: &Path,
    req: &Request<'_>,
    frame: &Rendered,
    width: u32,
    display: &display::Display,
) -> Result<Value> {
    use install::sha;
    let height = width * 9 / 16;
    frame.check_scene(
        req.view,
        req.identities.iter().map(|&(id, serial, _)| [id, serial]),
    )?;
    ensure!(
        frame.index == req.index
            && frame.omission_colors.len() + 3 == frame.passes
            && frame.omission_codes == req.omission_codes
            && frame.passes == passes(req.actors.len(), &req.omission_codes),
        "Wrong or incomplete camera passes"
    );
    let name = format!("view-{:04}", req.index);
    let image = format!("{name}.png");
    let instances = format!("{name}.ids.png");
    let color_mask = format!("{name}.rgb-ids.png");
    let path = work.join(req.index.to_string());
    let (rgb, bad) = display.raster(
        &checked_surface(&path.with_extension("hdr"), &frame.color)?,
        width,
        height,
    )?;
    let mask = segment(
        &checked_surface(&path.with_extension("ids"), &frame.ids)?,
        width,
        height,
        req.actors.len(),
    )?;
    let (background, background_bad) = display.raster(
        &checked_surface(&path.with_extension("empty"), &frame.background_color)?,
        width,
        height,
    )?;
    let colors = segment(
        &checked_surface(&path.with_extension("colorids"), &frame.color_ids)?,
        width,
        height,
        req.actors.len(),
    )?;
    let wrong_owner = colors
        .iter()
        .zip(mask.iter())
        .filter(|(color, depth)| **color != 0 && color != depth)
        .count();
    let identified = crate::dataset::bounds(&colors);
    colors.save(out.join(&color_mask))?;
    let (support, outside_color) = color_support(&rgb, &background, &mask)?;
    let color_regions = crate::dataset::bounds(&support);
    let regions = crate::dataset::bounds(&mask);
    rgb.save(out.join(&image))?;
    mask.save(out.join(&instances))?;
    let mut holds = frame.holds(regions.values().map(|r| r.1).sum());
    if wrong_owner > 0 {
        holds.insert("color_owner_differs");
    }
    if bad > 0 || background_bad > 0 {
        holds.insert("nonfinite_color");
    }
    if outside_color != 0 {
        holds.insert("color_outside_mask");
    }
    let mut actors = req.actors.clone();
    let mut inspect_ivy = Vec::new();
    for (i, actor) in actors.iter_mut().enumerate() {
        let region = regions.get(&((i + 1) as u16));
        let pixels = region.map_or(0, |r| r.1);
        actor["instance"] = json!(i + 1);
        actor["pixels"] = json!(pixels);
        actor["xyxy"] = json!(region.map(|r| r.0));
        let color_region = color_regions.get(&((i + 1) as u16));
        actor["changed_pixels"] = json!(color_region.map_or(0, |r| r.1));
        actor["changed_xyxy"] = json!(color_region.map(|r| r.0));
        let omitted = identified.get(&((i + 1) as u16));
        actor["omitted_pixels"] = json!(omitted.map_or(0, |r| r.1));
        actor["omitted_xyxy"] = json!(omitted.map(|r| r.0));
        if actor["xyxy"] != actor["omitted_xyxy"] {
            holds.insert("omission_bounds_differ");
        }
        if actor["xyxy"] != actor["changed_xyxy"] {
            holds.insert("color_depth_disagree");
        }
        if pixels > 0 && actor["class"].is_null() {
            holds.insert("unknown_visible_form");
        }
        if pixels > 0 && actor["class"] == "hero_20" {
            inspect_ivy.push(actor["actor"].clone());
        }
    }
    for role in ["hero", "unit"] {
        let key = &req.view["comparison"][role];
        if !actors
            .iter()
            .any(|a| &a["actor"] == key && a["pixels"] != 0 && !a["class"].is_null())
        {
            holds.insert("missing_participant");
        }
    }
    if req.view["held_peers"] != 0 {
        holds.insert("unresolved_peer");
    }
    if width != 2560 {
        holds.insert("preview_size");
    }
    if regions
        .values()
        .any(|([l, t, r, b], _)| (r - l) * 320 < width || (b - t) * 320 < width)
    {
        holds.insert("subpixel_at_320");
    }
    let mut previews = BTreeMap::new();
    if width == 2560 {
        let full = image::DynamicImage::ImageRgb8(rgb);
        for size in [320u32, 640] {
            let path = out.join(format!("{name}.{size}.png"));
            crate::dataset::training_view(&full, size).save(&path)?;
            previews.insert(size, sha(&path)?);
        }
    }
    Ok(
        json!({"row":req.index,"view":req.view,"image":image,"mask":instances,
        "image_sha256":sha(&out.join(&image))?,"mask_sha256":sha(&out.join(&instances))?,
        "color_mask":color_mask,"color_mask_sha256":sha(&out.join(&color_mask))?,"wrong_owner":wrong_owner,
        "actors":actors,"inspect_ivy":inspect_ivy,"holds":holds,"review_views":previews,"nonfinite_channels":bad,"background_nonfinite":background_bad,"outside_color":outside_color,"native":frame}),
    )
}

fn confirm(
    work: &Path,
    expected: &RenderInfo,
    requests: &[Request<'_>],
    frames: &mut [Value],
    display: &display::Display,
) -> Result<usize> {
    let mut total = 0;
    for rows in segments(requests.iter().map(|r| r.actors.len() + 3)) {
        let (dir, rerun) = invoke(work, &rows)?;
        ensure!(
            &rerun.info == expected && rerun.frames.len() == rows.len(),
            "Confirmation changed the rendering inputs"
        );
        for (i, repeat) in rows.zip(rerun.frames) {
            let req = &requests[i];
            ensure!(
                repeat.index == req.index && repeat.omission_codes.is_empty(),
                "Expected individual confirmation of row {}",
                req.index
            );
            let path = dir.path().join(req.index.to_string());
            for (ext, digest) in [
                ("hdr", &repeat.color),
                ("empty", &repeat.background_color),
                ("ids", &repeat.ids),
                ("colorids", &repeat.color_ids),
            ] {
                ensure!(
                    install::sha(&path.with_extension(ext))? == *digest,
                    "Damaged confirmation surface"
                );
            }
            let frame = &mut frames[i];
            let primary: Rendered = serde_json::from_value(frame["native"].clone())?;
            let reasons = primary.differences(&repeat, req.actors.len());
            frame["holds"]
                .as_array_mut()
                .context("Missing hold list")?
                .extend(reasons.into_iter().map(Value::from));
            visibility::measure(&path, frame, &repeat, display)?;
            total += repeat.passes;
            frame["confirmation"] = json!(repeat);
        }
    }
    Ok(total)
}

impl Options {
    pub(crate) fn run(self, home: &Path) -> Result<()> {
        ensure!(
            matches!(self.width, 640 | 1280 | 2560),
            "Choose a supported width: 640, 1280 or 2560"
        );
        ensure!(!self.out.exists(), "Choose a new render directory");
        let parent = self
            .out
            .parent()
            .filter(|v| !v.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let stage = tempfile::tempdir_in(parent)?;
        let scratch = tempfile::tempdir_in(parent)?;
        let work = scratch.path();
        let queue = review::engine_queue(&self.plan)?;
        let source: install::Source = serde_json::from_value(queue["source"].clone())?;
        let mid = number(&queue["match_id"])?;
        let rows = queue["rows"].as_array().context("No queued views")?;
        let selected = chosen(&self.rows, rows.len())?;
        let inputs = install::Study::open(home, None)?;
        ensure!(
            inputs.source == source,
            "Rebuild the plan for the installed game version"
        );
        let install::Origin::Installed(citadel) = &inputs.origin else {
            bail!("Requires installed assets")
        };
        let game = citadel.parent().context("Missing game root")?;
        compatible(game)?.check()?;
        let recording = replay::Recording::open(home, mid, source.client)?;
        ensure!(
            queue["demo"] == recording.digest(),
            "Recorded match differs"
        );
        install::build(home, false, false)?;
        inputs.check()?;
        let study: Value = read(&self.plan.join("study.json"))?;
        ensure!(
            study["schema"] == 6
                && queue["study_sha256"] == install::sha(&self.plan.join("study.json"))?,
            "Expected verified offline plan"
        );
        world::write(&inputs, &work.join("world.json"))?;
        ensure!(
            study["sha256"]["world.json"] == install::sha(&work.join("world.json"))?,
            "Installed world differs. Use offline-plan with the live installation"
        );
        let ledger = content::prepare(home, citadel, &source, false)?
            .dir
            .join("entries.jsonl");
        fs::copy(self.plan.join("motion.json"), work.join("motion.json"))?;
        ensure!(
            study["sha256"]["motion.json"] == install::sha(&work.join("motion.json"))?,
            "Motion changed"
        );
        let ticks = selected
            .iter()
            .map(|&i| number(&rows[i]["tick"]))
            .collect::<Result<Vec<_>>>()?;
        let index = work.join("index");
        replay::index_study(&inputs, &recording.path, &index, ticks, inputs.catalog()?)?;
        let idx: replay::Index = read(&index.join("index.json"))?;
        ensure!(
            idx.match_id == mid && idx.demo == recording.digest() && idx.client == source.client,
            "Replay index changed"
        );
        let motion: Motion = read(&work.join("motion.json"))?;
        let mut requests = Vec::new();
        for i in selected {
            let view = &rows[i];
            let f = idx
                .frames
                .iter()
                .find(|f| view["tick"] == f.tick)
                .context("Missing replay tick")?;
            idx.active()?.check(f.tick)?;
            requests.push(request(i, view, f, &motion, self.individual)?);
        }
        prepare_child(work, game)?;
        let verified: Value = read(&work.join("world.json"))?;
        let (display, color) = display::Display::prepare(work, game, &verified, self.width)?;
        let prepare_job = |rows: &[Request<'_>], save_omissions: bool| {
            let job = json!({"schema":1,"width":self.width,"game":game,"entries":ledger,
                "cache":home.join("actors"),"rows":rows,"display":color,"save_omissions":save_omissions});
            write(&work.join("job.json"), &job)
        };
        prepare_job(&requests, false)?;
        let mut frames = Vec::new();
        let mut total = 0;
        let mut first = None;
        let costs = requests
            .iter()
            .map(|r| passes(r.actors.len(), &r.omission_codes));
        for rows in segments(costs) {
            let (dir, render) = invoke(work, &rows)?;
            ensure!(render.frames.len() == rows.len(), "Incomplete native batch");
            let info = render.info;
            if let Some(expected) = &first {
                ensure!(
                    expected == &info,
                    "Native adapter or resources changed between batches"
                );
            } else {
                info.mounted.check()?;
                let map = &info.mounted.midtown;
                ensure!(
                    verified["world"]["sha256_files"] == map.sha256
                        && verified["world"]["bytes"] == map.bytes
                        && verified["world"]["files"]
                            .as_object()
                            .is_some_and(|files| files.len() == map.files),
                    "Mounted map differs from the verified study"
                );
                ensure!(
                    info.unresolved.is_empty(),
                    "Missing actor or lighting dependencies"
                );
                first = Some(info);
            }
            for (req, frame) in requests[rows].iter().zip(&render.frames) {
                frames.push(publish(
                    dir.path(),
                    stage.path(),
                    req,
                    frame,
                    self.width,
                    &display,
                )?);
                total += frame.passes;
            }
        }
        let result = first.context("No requests rendered")?;
        if self.confirm {
            for req in &mut requests {
                req.omission_codes.clear();
            }
            prepare_job(&requests, self.width == 2560)?;
            total += confirm(work, &result, &requests, &mut frames, &display)?;
        }
        recording.check()?;
        inputs.check()?;
        ensure!(
            queue == review::engine_queue(&self.plan)?,
            "Study changed during render"
        );
        let summary = json!({"schema":1,"status":"native_review_only","labels_produced":0,"match_id":mid,
            "demo":idx.demo,"source":source,"profile":result.profile,"study_sha256":queue["study_sha256"],
            "active_play":true,"visibility_schema":VISIBILITY_SCHEMA,"confirmation_requested":self.confirm,"producer_sha256":install::sha(&std::env::current_exe()?)?,"queue_sha256":install::sha(&self.plan.join("queue.json"))?,"capture_size":[self.width,self.width*9/16],
            "projection":"horizontal focal length 0.375 times width, free camera",
            "color":color,"boxes":"half-open source xyxy",
            "adapter":result.adapter,"lightmaps":result.lightmaps,
            "mounted":result.mounted,"requested_textures":result.requested_textures,"unresolved_textures_or_models":result.unresolved,
            "unresolved_world_references":result.world_unresolved,"unresolved_material_inputs":result.world_material_gaps,
            "frames":frames,"scope":"Selected actors, Midtown, standard breakables and recorded vaults. Skinned scenery uses bind pose. No HUD or client. Effects, other props, lighting and materials require review."});
        write(&stage.path().join("render.json"), &summary)?;
        fs::rename(stage.path(), &self.out)?;
        println!(
            "{}",
            json!({"render":self.out,"stills":frames.len(),"passes":total,"labels_produced":0})
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires Python 3.11+ on PATH"]
    fn only_gpu_readback_retries_once_and_discards_partial_output() -> Result<()> {
        for (error, expected, succeeds) in [(74, 2, true), (74, 2, false), (1, 1, false)] {
            let scratch = tempfile::tempdir()?;
            let root = scratch.path();
            let fixture = json!({
                "schema":1,"adapter":"probe","lightmaps":[],"frames":[],
                "mounted":{"midtown":{"files":0,"bytes":0,"sha256":""},"additional":{"files":0,"bytes":0,"sha256":""}},
                "requested_textures":0,"world_material_gaps":{},"world_unresolved":0,"unresolved":[],"profile":profile_digest()
            });
            write(&root.join("complete.json"), &fixture)?;
            fs::write(
                root.join("render.py"),
                format!(
                    r#"
def main(root, argv):
    target, begin, end = argv
    assert (begin, end) == ("8", "11")
    seen = root / "folders"
    with seen.open("a") as out:
        print(target, file=out)
    path = root / target / "result.json"
    assert not path.exists()
    if len(seen.read_text().splitlines()) == 1 or {fail}:
        path.write_text("partial")
        raise SystemExit({error})
    path.write_bytes((root / "complete.json").read_bytes())
"#,
                    fail = usize::from(!succeeds)
                ),
            )?;
            let result = invoke(root, &(8..11));
            let folders = fs::read_to_string(root.join("folders"))?;
            assert_eq!(folders.lines().count(), expected);
            assert_eq!(folders.lines().collect::<BTreeSet<_>>().len(), expected);
            assert_eq!(result.is_ok(), succeeds);
        }
        Ok(())
    }

    #[test]
    fn segments_bound_gpu_work_between_cameras() {
        assert!(segments([]).is_empty());
        assert_eq!(
            segments([63, 65, 3, 150, 128, 19, 15]),
            vec![0..2, 2..3, 3..4, 4..5, 5..7]
        );
        assert_eq!(segments([8; 32]), vec![0..16, 16..32]);
    }

    #[test]
    fn group_intersections_never_name_another_actor() -> Result<()> {
        for n in 1..=64 {
            let masks = omission_codes(n)?;
            if n <= 4 {
                assert!(masks.is_empty());
                continue;
            }
            let unique = masks.iter().copied().collect::<BTreeSet<_>>();
            assert_eq!(unique.len(), n);
            assert!(passes(n, &masks) < n + 3);
            for &a in &masks {
                for &b in &masks {
                    if a != b {
                        assert!(!unique.contains(&(a & b)));
                    }
                }
            }
        }
        assert_eq!(passes(14, &omission_codes(14)?), 9);
        assert_eq!(passes(14, &[]), 17);
        assert!(omission_codes(0).is_err());
        assert!(omission_codes(65535).is_err());
        Ok(())
    }

    #[test]
    fn color_can_disagree_with_native_depth() -> Result<()> {
        let full = image::RgbImage::from_raw(3, 1, vec![255, 0, 0, 0, 0, 0, 0, 1, 0]).unwrap();
        let background = image::RgbImage::new(3, 1);
        let mask = IdMask::from_raw(3, 1, vec![2, 2, 0]).unwrap();
        let (support, extra) = color_support(&full, &background, &mask)?;
        assert_eq!(support.as_raw(), &[2, 0, 0]);
        assert_eq!(extra, 1);
        assert!(color_support(&full, &image::RgbImage::new(2, 1), &mask).is_err());
        Ok(())
    }

    #[test]
    fn component_checks_list_every_missing_and_changed_input() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let bin = dir.path().join("bin/win64");
        fs::create_dir_all(&bin)?;
        fs::write(bin.join("core.dll"), b"engine")?;
        fs::write(bin.join("new.dll"), b"other")?;
        let hash = install::sha(&bin.join("core.dll"))?;
        let spec = |names: &[&str]| Profile {
            verified_client: 1,
            modules: names
                .iter()
                .map(|s| (s.to_string(), hash.clone()))
                .collect(),
        };
        let r = Compatibility::inspect(dir.path(), spec(&["core", "absent", "new"]))?;
        assert_eq!(r.changed.len(), 2);
        assert!(r.changed["absent"].is_none() && r.changed["new"].is_some() && r.check().is_err());
        Compatibility::inspect(dir.path(), spec(&["core"]))?.check()?;
        assert!(Compatibility::inspect(dir.path(), spec(&[])).is_err());
        Ok(())
    }

    #[test]
    fn only_requested_rows_in_order() -> Result<()> {
        assert_eq!(chosen(&[], 3)?, [0, 1, 2]);
        assert_eq!(chosen(&[2, 0], 3)?, [2, 0]);
        for bad in [&[0, 0][..], &[3], &[usize::MAX]] {
            assert!(chosen(bad, 3).is_err());
        }
        assert!(chosen(&[], 0).is_err());
        Ok(())
    }

    #[test]
    fn exact_mask_includes_edge_pixels_and_rejects_bad_ids() -> Result<()> {
        let bytes = [0u16, 1, 0, 2, 1, 2]
            .into_iter()
            .flat_map(u16::to_le_bytes)
            .collect::<Vec<_>>();
        let mask = segment(&bytes, 3, 2, 2)?;
        let regions = crate::dataset::bounds(&mask);
        assert_eq!(regions[&1], ([1, 0, 2, 2], 2));
        assert_eq!(regions[&2], ([0, 1, 3, 2], 2));
        assert!(segment(&bytes, 3, 2, 1).is_err());
        assert!(segment(&bytes, 3, 3, 2).is_err());
        Ok(())
    }
}
