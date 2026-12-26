use crate::{
    client_depth::{self, Mask},
    client_glass,
    client_labels::{LabelId, LabelSet},
    client_receipt::{ColorPatch, Proof, Receipt, present},
    dataset::{self, Item, Sample, SourceRef},
    engine_pairs,
    install::{self, sha},
    npc, read, roster,
    transient::ReviewTarget,
    write,
};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Study {
    capture: SourceRef,
    practice: Option<PathBuf>,
    group: String,
    tick: u32,
    recording: String,
    source: [u32; 2],
    camera: [f64; 7],
    image: String,
    missing_resources: Vec<String>,
    probes: usize,
    actors: usize,
    objects: Vec<Item>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    manual: Vec<ReviewTarget>,
    exclusions: Vec<Value>,
    ivy: Vec<[u32; 2]>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    color_patches: Option<Vec<ColorPatch>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    glass: Vec<client_glass::Addition>,
}

enum ColorReview<'a> {
    Held,
    Review(&'a [ColorPatch]),
}

impl ColorReview<'_> {
    fn status(&self) -> &'static str {
        match self {
            Self::Held => "held_color_only",
            Self::Review([]) => "awaiting_visual_review",
            Self::Review(_) => "review_color_effects",
        }
    }
}

impl Study {
    fn color_review(&self, visibility_schema: u32) -> ColorReview<'_> {
        let patches = self.color_patches.as_deref().unwrap_or_default();
        if !patches.is_empty() && !matches!(visibility_schema, 4..=9) {
            return ColorReview::Held;
        }
        for patch in patches {
            let [l, t, r, b] = patch.bbox;
            if !self.objects.iter().any(|item| {
                let [left, top, right, bottom] = item.bbox;
                item.id == patch.entity && left <= l && top <= t && r <= right && b <= bottom
            }) {
                return ColorReview::Held;
            }
        }
        ColorReview::Review(patches)
    }

    fn check_selection(&self, row: &Decision, visibility_schema: u32) -> Result<()> {
        ensure!(
            self.manual.is_empty(),
            "Finish the selected states in Annotate"
        );
        let ColorReview::Review(patches) = self.color_review(visibility_schema) else {
            anyhow::bail!(
                "Frame at tick {} held for color-only patches. Inspect color_patches in the review",
                self.tick
            );
        };
        ensure!(
            patches
                .iter()
                .map(|p| p.entity)
                .eq(row.confirmed_effects.iter().copied()),
            "Frame at tick {} requires confirmed_effects to match the reviewed patch entities in order",
            self.tick
        );
        ensure!(
            row.ordinary_ivy == self.ivy,
            "Confirm ordinary Ivy by entity and serial"
        );
        Ok(())
    }
}

struct Scene {
    visibility_schema: u32,
    study: Study,
    image: image::DynamicImage,
    ids: Mask,
}

#[derive(Debug)]
pub(crate) struct UnusableView(pub(crate) String);

impl std::fmt::Display for UnusableView {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.write_str(&self.0)
    }
}

impl std::error::Error for UnusableView {}

#[derive(Default, clap::Args)]
pub(crate) struct LabelOptions {
    /// Verify the original build-<build>-<generation> in the ReplayLab home.
    #[arg(long)]
    prepared: Option<install::Generation>,
    /// Use the saved-labels SHA-256 from the original client review.
    #[arg(long, conflicts_with = "prepared", value_name = "SHA256")]
    saved_labels: Option<LabelId>,
}

enum Origin<'a> {
    Installed(LabelSet),
    Saved(LabelSet),
    Prepared(install::Study<'a>),
}

struct Assets<'a> {
    home: &'a Path,
    origin: Origin<'a>,
    units: npc::Catalog,
    heroes: BTreeMap<String, BTreeSet<String>>,
    names: roster::Roster,
}

impl<'a> Assets<'a> {
    fn open(home: &'a Path, options: LabelOptions) -> Result<Self> {
        let origin = match (options.prepared, options.saved_labels) {
            (Some(generation), None) => {
                Origin::Prepared(install::Study::open(home, Some(generation))?)
            }
            (None, Some(id)) => Origin::Saved(LabelSet::saved(home, id)),
            (None, None) => Origin::Installed(LabelSet::capture(home)?),
            (Some(_), Some(_)) => anyhow::bail!("Choose only one label source"),
        };
        let (units, heroes, names) = match &origin {
            Origin::Installed(set) | Origin::Saved(set) => {
                let source = set.check()?;
                let units = npc::Catalog::from_definitions(&set.dir, &source)?.for_training()?;
                let scripts = set.dir.join("scripts");
                let heroes = roster::models(&scripts)?;
                let names = roster::Roster::from_cache(&set.dir, &source, &scripts)?;
                (units, heroes, names)
            }
            Origin::Prepared(study) => {
                let units = study.catalog()?;
                let heroes = roster::models(&study.map()?)?;
                let names = roster::Roster {
                    build: study.source.build,
                    client: study.source.client,
                    names: heroes.keys().cloned().map(|k| (k.clone(), k)).collect(),
                    added: vec![],
                    order: vec![],
                };
                (units, heroes, names)
            }
        };
        Ok(Self {
            home,
            origin,
            units,
            heroes,
            names,
        })
    }

    fn check(&self) -> Result<()> {
        if matches!(self.origin, Origin::Installed(_)) {
            ensure!(
                install::identity()?.1 == self.units.source,
                "Game changed during review"
            );
        }
        match &self.origin {
            Origin::Installed(set) | Origin::Saved(set) => {
                ensure!(set.check()? == self.units.source, "Label source changed");
                Ok(())
            }
            Origin::Prepared(study) => study.check(),
        }
    }

    fn saved_labels(&self) -> Option<&str> {
        match &self.origin {
            Origin::Installed(set) | Origin::Saved(set) => Some(set.digest()),
            Origin::Prepared(_) => None,
        }
    }

    fn roster(&self, preview: Option<&SourceRef>) -> Result<roster::Roster> {
        let home = self.home;
        let mut names = self.names.clone();
        names.units(home, &self.units)?;
        names.pin_targets(home)?;
        names.check_target_ids()?;
        if let Some(source) = preview {
            ensure!(
                matches!(self.origin, Origin::Prepared(_)) && sha(&source.file)? == source.sha256,
                "Expected saved display names from this generation"
            );
            let prior: roster::Roster = read(&source.file)?;
            ensure!(
                prior.build == names.build
                    && prior.client == names.client
                    && prior.order == names.order
                    && prior.names.keys().eq(names.names.keys())
                    && prior.names.values().all(|n| !n.is_empty()
                        && n.len() <= 64
                        && n.chars().all(|c| c.is_ascii_graphic() || c == ' ')),
                "Wrong saved display names"
            );
            names.names = prior.names;
        }
        Ok(names)
    }
}

fn check_localization(game: &Path, saved: &Path) -> Result<()> {
    ensure!(
        sha(&game.join(roster::HERO_NAMES))? == sha(&saved.join(roster::HERO_NAMES))?,
        "Installed hero names changed during review"
    );
    Ok(())
}

pub(crate) struct BatchReview<'a> {
    home: &'a Path,
    source: &'a install::Source,
    assets: Option<Assets<'a>>,
    extra_targets: &'a [String],
}

impl<'a> BatchReview<'a> {
    pub(crate) fn new(
        home: &'a Path,
        source: &'a install::Source,
        extra_targets: &'a [String],
    ) -> Self {
        Self {
            home,
            source,
            assets: None,
            extra_targets,
        }
    }

    pub(crate) fn stage(
        &mut self,
        capture: &Path,
        out: &Path,
    ) -> Result<(tempfile::TempDir, Value)> {
        let assets = match &mut self.assets {
            Some(assets) => assets,
            slot @ None => {
                let assets = Assets::open(self.home, LabelOptions::default())?;
                ensure!(
                    &assets.units.source == self.source,
                    "Game changed during capture"
                );
                slot.insert(assets)
            }
        };
        let staged = match stage_review(assets, capture, out, None, self.extra_targets) {
            Err(err) if !err.is::<UnusableView>() => return Err(err),
            result => result,
        };
        let Origin::Installed(set) = &assets.origin else {
            anyhow::bail!("Client batch requires installed labels");
        };
        let (game, source) = install::identity()?;
        ensure!(&source == self.source, "Game changed during review");
        ensure!(set.check()? == source, "Label source changed");
        check_localization(&game, &set.dir)?;
        staged
    }
}

pub(crate) struct Checked<'a> {
    assets: Assets<'a>,
    samples: Vec<Sample>,
    roster: roster::Roster,
}

impl Checked<'_> {
    pub fn samples(&self) -> &[Sample] {
        &self.samples
    }
    pub fn roster(&self) -> &roster::Roster {
        &self.roster
    }
    pub fn units(&self) -> &npc::Catalog {
        &self.assets.units
    }
    pub fn check(&self) -> Result<()> {
        self.assets.check()
    }
}

fn reconstruct(
    assets: &Assets<'_>,
    receipt: &Path,
    practice: Option<&Path>,
    extra_targets: &[String],
) -> Result<Scene> {
    let capture = SourceRef::from_file(receipt)?;
    let dir = capture.file.parent().context("No client capture folder")?;
    let practice = practice.map(Path::canonicalize).transpose()?;
    let r: Receipt = read(&capture.file)?;
    let proof_file = dir.join("visibility.json");
    ensure!(
        sha(&proof_file)? == r.visibility_sha256,
        "Changed client visibility evidence"
    );
    let proof: Proof = read(&proof_file)?;
    let units = &assets.units;
    r.check(&proof, &units.source)?;
    let living_objectives = r.recording_check(
        assets.home,
        &units.source,
        practice.as_deref(),
        &proof.actors,
        proof.selection.as_ref(),
    )?;
    let source = dir.join("frame.png");
    ensure!(
        sha(&source)? == r.png_sha256 && image::image_dimensions(&source)? == (r.width, r.height),
        "Changed capture"
    );
    let image = image::open(&source)?;
    ensure!(
        image.as_rgba8().is_some()
            && format!("{:x}", Sha256::digest(image.as_bytes())) == r.rgba_sha256,
        "Changed client pixels"
    );
    let active = proof
        .actors
        .iter()
        .filter(|a| a.drawable)
        .map(|a| a.entity)
        .collect::<Vec<_>>();
    let mut ids = client_depth::restore(
        &dir.join("depth"),
        &proof.passes,
        &active,
        r.width,
        r.height,
    )?;
    let glass = client_glass::restore(
        dir,
        &proof,
        image.as_rgba8().context("Expected RGBA")?,
        &mut ids,
    )?;
    let by_id = dataset::bounds(&ids);
    if let Some(selection) = &proof.selection {
        selection.check(&proof.actors, units)?;
        ensure!(
            selection.excluded.iter().all(|id| !by_id.contains_key(id))
                && proof
                    .color_patches
                    .iter()
                    .flatten()
                    .all(|a| !selection.excluded.contains(&a.entity)),
            "Unselected actor left visible pixels"
        );
    }
    let heroes = &assets.heroes;
    let mut exclusions = vec![];
    let mut exclude = BTreeSet::new();
    let mut objects = vec![];
    let mut ivy = vec![];
    let mut manual = Vec::new();
    let allowed = proof
        .selection
        .as_ref()
        .map(|s| units.render_units(&s.classes));
    let selection = proof
        .selection
        .as_ref()
        .zip(allowed.as_ref())
        .map(|(s, u)| (s, crate::render_filter::Filter::new(&s.classes, u)));
    if let Some((s, filter)) = &selection {
        for m in s.items.iter().filter(|m| m.drawable && !m.excluded) {
            let key = filter.item_key(m, &s.states).context("Unselected item")?;
            if !matches!(key, "soul_closed" | "soul_ready") {
                manual.push(ReviewTarget {
                    entity: m.entity,
                    serial: m.serial,
                    key: key.to_owned(),
                    bbox: None,
                    pixels: 0,
                });
            }
        }
    }
    for a in &proof.actors {
        let Some(&(bounds, pixels)) = by_id.get(&a.entity) else {
            continue;
        };
        let model = a.model.as_deref().context("Visible actor lacks a model")?;
        if let Some((s, filter)) = &selection
            && let Some(key) = filter.manual_actor(a, &s.states)
        {
            ensure!(
                !r.missing_resources.contains(&format!("{model}_c")),
                "Missing state model"
            );
            let [l, t, x, y] = bounds;
            ensure!(
                (x - l) * 320 >= r.width && (y - t) * 320 >= r.width,
                UnusableView("Recorded state smaller than one pixel at 320".into())
            );
            if a.hero == Some(20) {
                ivy.push([a.entity.into(), a.serial]);
            }
            manual.push(ReviewTarget {
                entity: a.entity,
                serial: a.serial,
                key: key.to_owned(),
                bbox: Some(bounds),
                pixels,
            });
            continue;
        }
        ensure!(
            a.kind != "CNecro_HauntingSkullEntity",
            UnusableView("Visible Deadhead needs an event view with verified bullet damage".into())
        );
        let team = Some(u32::from(a.team));
        let class = if let Some(id) = a.hero {
            let key = format!("hero_{id}");
            ensure!(
                heroes
                    .get(&key)
                    .is_some_and(|models| models.contains(model)),
                "Unresolved hero or transformation for entity {}",
                a.entity
            );
            if id == 20 {
                ivy.push([a.entity.into(), a.serial]);
            }
            key
        } else {
            let role = units
                .client_class(
                    a.token.context("Missing visible NPC token")?,
                    a.team,
                    &a.kind,
                    model,
                    extra_targets,
                )
                .with_context(|| format!("Unresolved visible entity {}", a.entity))?;
            let Some(name) = role else {
                exclusions.push(json!({"entity":a.entity,"serial":a.serial,"kind":a.kind,"team":a.team,"token":a.token,"model":model,"bbox":bounds,"pixels":pixels}));
                exclude.insert(a.entity);
                continue;
            };
            name
        };
        ensure!(
            (npc::target(&class) || extra_targets.contains(&class))
                && npc::validate_team(&class, team)
                && !r.missing_resources.contains(&format!("{model}_c")),
            "Missing target resource or invalid team"
        );
        ensure!(
            !extra_targets.contains(&class) || living_objectives.contains(&a.entity),
            UnusableView(format!(
                "Objective {} has unverified health or form",
                a.entity
            ))
        );
        let [l, t, x, y] = bounds;
        ensure!(
            (x - l) * 320 >= r.width && (y - t) * 320 >= r.width,
            UnusableView(format!("Actor {} smaller than one pixel at 320", a.entity))
        );
        objects.push(Item {
            id: a.entity,
            class,
            team,
            relation: None,
            pixels,
            bbox: bounds,
        });
    }
    ensure!(
        glass.iter().all(|addition| objects
            .iter()
            .any(|o| o.id == addition.entity && o.class == "neutral_specimen")),
        "Glass measurement does not belong to a Specimen"
    );
    ensure!(
        objects.len() + exclude.len() + manual.iter().filter(|m| m.bbox.is_some()).count()
            == by_id.len(),
        "Unassigned actor"
    );
    ensure!(
        !objects.is_empty() || !manual.is_empty(),
        UnusableView("No complete positive view".into())
    );
    for id in ids.as_mut() {
        if exclude.contains(id) {
            *id = 0
        }
    }
    ensure!(
        sha(&capture.file)? == capture.sha256 && sha(&proof_file)? == r.visibility_sha256,
        "Take changed while checking"
    );
    Ok(Scene {
        visibility_schema: proof.schema,
        study: Study {
            capture,
            practice,
            group: r.group(),
            tick: r.tick(),
            recording: r.recording().to_string(),
            source: [r.width, r.height],
            camera: r.camera(),
            image: r.png_sha256,
            missing_resources: r.missing_resources,
            probes: proof.passes.len(),
            actors: active.len(),
            objects,
            manual,
            exclusions,
            ivy,
            color_patches: proof.color_patches,
            glass,
        },
        image,
        ids,
    })
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Candidate {
    schema: u32,
    study: Study,
    mask: String,
    views: [String; 2],
}

pub fn prepare(
    home: &Path,
    source: &Path,
    out: &Path,
    practice: Option<&Path>,
    labels: LabelOptions,
) -> Result<Value> {
    ensure!(
        !out.exists() && !out.is_symlink(),
        "Choose an unused review folder"
    );
    let assets = Assets::open(home, labels)?;
    let (stage, summary) = stage_review(&assets, source, out, practice, &[])?;
    assets.check()?;
    fs::rename(stage.path(), out)?;
    Ok(summary)
}

fn stage_review(
    assets: &Assets<'_>,
    source: &Path,
    out: &Path,
    practice: Option<&Path>,
    extra_targets: &[String],
) -> Result<(tempfile::TempDir, Value)> {
    let scene = reconstruct(assets, &source.join("frame.json"), practice, extra_targets)?;
    let parent = out
        .parent()
        .filter(|d| !d.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let stage = tempfile::tempdir_in(parent)?;
    let path = stage.path();
    let original = path.join("frame.png");
    fs::copy(source.join("frame.png"), &original)?;
    ensure!(
        sha(&original)? == scene.study.image,
        "Frame changed while staging review"
    );
    let mask = path.join("ids.png");
    scene.ids.save(&mask)?;
    let view = |size| -> Result<String> {
        let target = path.join(format!("frame.{size}.png"));
        dataset::training_view(&scene.image, size).save(&target)?;
        sha(&target)
    };
    let report = Candidate {
        schema: 1,
        study: scene.study,
        mask: sha(&mask)?,
        views: [view(320)?, view(640)?],
    };
    let file = path.join("client.json");
    write(&file, &report)?;
    let study = &report.study;
    let mut summary = json!({
        "status": study.color_review(scene.visibility_schema).status(),
        "visibility_schema":scene.visibility_schema,
        "selection": out.join("client.json"),
        "saved_labels": assets.saved_labels(),
        "sha256": sha(&file)?,
        "actors": study.actors,
        "visible_targets": study.objects.len(),
        "excluded": study.exclusions.len(),
        "missing_resource_messages": study.missing_resources.len()
    });
    if let Some(patches) = &study.color_patches {
        summary["color_patches"] = json!(patches);
    }
    if !study.manual.is_empty()
        && matches!(
            study.color_review(scene.visibility_schema),
            ColorReview::Review(_)
        )
    {
        summary["status"] = json!("review_recorded_entities");
        summary["manual"] = json!(study.manual);
    }
    if !study.glass.is_empty() {
        summary["glass"] = json!(study.glass);
    }
    Ok((stage, summary))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Selection {
    schema: u32,
    reviewed_sizes: [u32; 2],
    preview_names: Option<SourceRef>,
    frames: Vec<Decision>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Decision {
    review: PathBuf,
    sha256: String,
    split: String,
    #[serde(default)]
    ordinary_ivy: Vec<[u32; 2]>,
    #[serde(default)]
    confirmed_effects: Vec<u16>,
}

struct Approved {
    samples: Vec<Sample>,
    preview: Option<SourceRef>,
    visibility: BTreeMap<String, u32>,
}

#[derive(Debug, Eq, PartialEq, Ord, PartialOrd)]
struct TargetLayout {
    camera: [u64; 7],
    size: (u32, u32),
    actors: Vec<(String, Option<u32>, [u8; 32])>,
}

fn target_layout(camera: [f64; 7], ids: &Mask, objects: &[Item]) -> Result<TargetLayout> {
    let mut shapes = BTreeMap::<u16, Sha256>::new();
    for (offset, &id) in ids.as_raw().iter().enumerate() {
        if id != 0 {
            shapes
                .entry(id)
                .or_default()
                .update((offset as u64).to_le_bytes());
        }
    }
    let mut actors = Vec::with_capacity(objects.len());
    for item in objects {
        let shape = shapes.remove(&item.id).context("No pixels for target")?;
        actors.push((item.class.clone(), item.team, shape.finalize().into()));
    }
    ensure!(shapes.is_empty(), "Unassigned target pixels");
    actors.sort_unstable();
    Ok(TargetLayout {
        camera: camera.map(|n| if n == 0. { 0 } else { n.to_bits() }),
        size: ids.dimensions(),
        actors,
    })
}

fn approved(assets: &Assets<'_>, path: &Path, only: Option<&str>) -> Result<Approved> {
    let origin = SourceRef::from_file(path)?;
    let selection: Selection = read(path)?;
    ensure!(
        selection.schema == 1
            && selection.reviewed_sizes == [320, 640]
            && !selection.frames.is_empty(),
        "Review both sizes before export"
    );
    let mut samples = Vec::new();
    let mut visibility = BTreeMap::new();
    let mut unique = BTreeSet::new();
    let mut layouts = BTreeMap::new();
    for row in selection.frames {
        let file = origin
            .file
            .parent()
            .context("Review parent")?
            .join(&row.review)
            .canonicalize()?;
        ensure!(
            matches!(row.split.as_str(), "train" | "val" | "test") && sha(&file)? == row.sha256,
            "Wrong split or altered review"
        );
        let parent = file.parent().context("Candidate parent")?;
        let candidate: Candidate = read(&file)?;
        let study = candidate.study;
        ensure!(
            candidate.schema == 1
                && unique.insert((
                    study.group.clone(),
                    study.tick,
                    study.camera.map(f64::to_bits)
                )),
            "Duplicate camera and tick in selection"
        );
        if only.is_some_and(|hash| hash != study.image) {
            continue;
        }
        let scene = reconstruct(assets, &study.capture.file, study.practice.as_deref(), &[])?;
        ensure!(
            serde_json::to_value(&study)? == serde_json::to_value(&scene.study)?,
            "Review does not match the recorded frame"
        );
        scene.study.check_selection(&row, scene.visibility_schema)?;
        let layout = target_layout(study.camera, &scene.ids, &study.objects)?;
        if let Some(first) = layouts.insert(layout, row.review.clone()) {
            anyhow::bail!(
                "Repeated camera and target masks in {} and {}. Keep one view.",
                first.display(),
                row.review.display()
            );
        }
        let image = parent.join("frame.png");
        let mask = parent.join("ids.png");
        ensure!(
            sha(&image)? == study.image
                && sha(&mask)? == candidate.mask
                && image::open(&mask)?.as_luma16() == Some(&scene.ids),
            "Review pixels or actor ownership changed"
        );
        for (size, expected) in [320, 640].into_iter().zip(candidate.views) {
            let view = parent.join(format!("frame.{size}.png"));
            ensure!(
                sha(&view)? == expected
                    && image::open(&view)?.as_rgb8()
                        == Some(&dataset::training_view(&scene.image, size)),
                "Reviewed size {size} changed"
            );
        }
        let sample = Sample {
            group: study.group,
            split: row.split,
            image,
            hash: study.image,
            origin: Some(origin.clone()),
            view: "fly".into(),
            evidence: "client_mask".into(),
            mask: Some(mask),
            mask_hash: Some(candidate.mask),
            mask_excludes: BTreeMap::new(),
            reviewed_sizes: vec![320, 640],
            objects: study.objects,
        };
        dataset::validate(&sample, (study.source[0], study.source[1]), 320)?;
        ensure!(
            sha(&file)? == row.sha256,
            "Client review changed while checking"
        );
        ensure!(
            visibility
                .insert(sample.hash.clone(), scene.visibility_schema)
                .is_none(),
            "Repeated client image"
        );
        samples.push(sample);
    }
    ensure!(
        sha(&origin.file)? == origin.sha256,
        "Review selection changed"
    );
    let mut preview = selection.preview_names;
    if let Some(ref mut source) = preview {
        source.file = origin
            .file
            .parent()
            .context("Review parent")?
            .join(&source.file)
            .canonicalize()?;
    }
    Ok(Approved {
        samples,
        preview,
        visibility,
    })
}
pub(crate) fn verify(path: &Path, sample: &Sample) -> Result<()> {
    let home = crate::home()?;
    let assets = Assets::open(&home, LabelOptions::default())?;
    let checked = approved(&assets, path, Some(&sample.hash))?;
    assets.check()?;
    ensure!(
        checked.samples.as_slice() == std::slice::from_ref(sample),
        "Client sample differs from original selection"
    );
    Ok(())
}

pub fn export(
    home: &Path,
    review: &Path,
    out: &Path,
    preview: bool,
    labels: LabelOptions,
) -> Result<()> {
    ensure!(
        !out.exists() && !out.is_symlink(),
        "Choose a new paired dataset folder"
    );
    let digest = sha(review)?;
    let assets = Assets::open(home, labels)?;
    let Approved {
        samples,
        preview: names,
        visibility,
    } = approved(&assets, review, None)?;
    let roster = assets.roster(names.as_ref())?;
    let common = visibility
        .values()
        .next()
        .filter(|v| visibility.values().all(|version| version == *v));
    let evidence = json!({"schema":1,"evidence":"client_mask","visibility_schema":common,
        "visibility_by_input":visibility,
        "clock_receipts":0,"saved_labels":assets.saved_labels(),"game":assets.units.source, "notes":"Client replay measurements. Visual review at both sizes. No game-window capture."});
    let checked = Checked {
        assets,
        samples,
        roster,
    };
    engine_pairs::publish(
        home,
        review,
        out,
        preview,
        engine_pairs::Input::Client(&checked),
        evidence,
        &digest,
    )
}

#[test]
fn installed_hero_names_must_still_match_the_saved_copy() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let game = temp.path().join("game");
    let saved = temp.path().join("saved");
    for dir in [&game, &saved] {
        let names = dir.join(roster::HERO_NAMES);
        fs::create_dir_all(names.parent().unwrap())?;
        fs::write(names, "Ivy")?;
    }
    check_localization(&game, &saved)?;
    let names = game.join(roster::HERO_NAMES);
    fs::write(&names, "Vyi")?;
    assert!(check_localization(&game, &saved).is_err());
    fs::remove_file(names)?;
    assert!(check_localization(&game, &saved).is_err());
    Ok(())
}

#[test]
#[ignore = "requires installed game, REPLAYLAB_HOME and REPLAYLAB_REVIEW_FIXTURES capture paths"]
fn batch_reviews_match_individual_reviews() -> Result<()> {
    use std::time::{Duration, Instant};

    let home = crate::home()?;
    let fixtures = std::env::var_os("REPLAYLAB_REVIEW_FIXTURES").context("Missing captures")?;
    let (_, source) = install::identity()?;
    let mut batch = BatchReview::new(&home, &source, &[]);
    let (mut single_time, mut batch_time) = (Duration::ZERO, Duration::ZERO);
    let (mut accepted, mut held) = (0, 0);
    for capture in std::env::split_paths(&fixtures) {
        let tmp = tempfile::tempdir()?;
        let single = tmp.path().join("single");
        let shared = tmp.path().join("batch");
        let start = Instant::now();
        let original = prepare(&home, &capture, &single, None, LabelOptions::default());
        single_time += start.elapsed();
        let start = Instant::now();
        let reused = batch.stage(&capture, &shared).and_then(|(stage, summary)| {
            fs::rename(stage.path(), &shared)?;
            Ok(summary)
        });
        batch_time += start.elapsed();
        match (original, reused) {
            (Ok(mut first), Ok(second)) => {
                assert_eq!(first["selection"], json!(single.join("client.json")));
                first["selection"] = json!(shared.join("client.json"));
                assert_eq!(first, second);
                for name in [
                    "frame.png",
                    "ids.png",
                    "frame.320.png",
                    "frame.640.png",
                    "client.json",
                ] {
                    assert_eq!(sha(&single.join(name))?, sha(&shared.join(name))?, "{name}");
                }
                accepted += 1;
            }
            (Err(a), Err(b)) if a.is::<UnusableView>() && b.is::<UnusableView>() => {
                assert_eq!(a.to_string(), b.to_string());
                assert!(!single.exists() && !shared.exists());
                held += 1;
            }
            (a, b) => anyhow::bail!("{}: single {a:?}, batch {b:?}", capture.display()),
        }
    }
    ensure!(
        accepted > 0 && accepted + held > 1,
        "Supply multiple captures including a reviewable frame"
    );
    eprintln!("accepted={accepted} held={held} single={single_time:?} batch={batch_time:?}");
    Ok(())
}

#[test]
fn repeated_camps_match_across_actor_numbers_but_keep_different_silhouettes() -> Result<()> {
    let target = |id, x| Item {
        id,
        class: "neutral_drain_creature".into(),
        team: Some(4),
        bbox: [x, 0, x + 2, 2],
        pixels: 3,
        relation: None,
    };
    let first = Mask::from_raw(5, 2, vec![19, 0, 0, 8, 8, 19, 19, 0, 8, 0]).unwrap();
    let second = Mask::from_raw(5, 2, vec![1, 0, 0, 21, 21, 1, 1, 0, 21, 0]).unwrap();
    let camera = [120., 0., 341., 10., 270., 0., 106.];
    let key = target_layout(camera, &first, &[target(8, 3), target(19, 0)])?;
    let mut actors = [target(1, 0), target(21, 3)];
    let mut pose = camera;
    pose[1] = -0.;
    assert_eq!(key, target_layout(pose, &second, &actors)?);
    pose[3] += 1.;
    assert_ne!(key, target_layout(pose, &second, &actors)?);
    let mut turned = second.clone();
    turned.as_mut().swap(0, 1);
    assert_ne!(key, target_layout(camera, &turned, &actors)?);
    actors[0].class = "neutral_specimen".into();
    assert_ne!(key, target_layout(camera, &second, &actors)?);
    assert!(target_layout(camera, &second, &actors[..1]).is_err());
    Ok(())
}

#[cfg(test)]
fn review_fixture() -> Value {
    json!({
        "capture":{"file":"frame.json","sha256":"digest"},"practice":null,
        "group":"practice","tick":2952,"recording":"demo","source":[1280,720],
        "camera":[0.,0.,0.,0.,0.,0.,106.],"image":"image","missing_resources":[],
        "probes":20,"actors":127,"objects":[],"exclusions":[],"ivy":[]
    })
}

#[test]
fn legacy_reviews_preserve_their_fields_and_new_reviews_keep_patch_locations() -> Result<()> {
    let mut study = review_fixture();
    let roundtrip = |value: &Value| -> Result<Study> {
        let report: Study = serde_json::from_value(value.clone())?;
        assert_eq!(serde_json::to_value(&report)?, *value);
        Ok(report)
    };
    let row: Decision = serde_json::from_value(json!({
        "review":"client.json","sha256":"digest","split":"train"
    }))?;
    let stale: Decision = serde_json::from_value(json!({
        "review":"client.json","sha256":"digest","split":"train","confirmed_effects":[3148]
    }))?;
    let legacy = roundtrip(&study)?;
    study["color_patches"] = json!([]);
    for (version, report) in [
        (1, legacy),
        (3, roundtrip(&study)?),
        (4, roundtrip(&study)?),
    ] {
        assert_eq!(
            report.color_review(version).status(),
            "awaiting_visual_review"
        );
        report.check_selection(&row, version)?;
        assert!(report.check_selection(&stale, version).is_err());
    }
    study["color_patches"] = json!([{"entity":3148,"pixels":52,"bbox":[1149,279,1160,287]}]);
    let report = roundtrip(&study)?;
    assert_eq!(report.color_review(4).status(), "held_color_only");
    assert!(report.check_selection(&row, 4).is_err());
    assert!(report.check_selection(&stale, 4).is_err());
    Ok(())
}

#[test]
fn effects_need_exact_confirmation_and_must_fit_their_own_label() -> Result<()> {
    let mut study = review_fixture();
    study["objects"] = json!([
        {"id":2825,"class":"hero_1","pixels":3300,"bbox":[725,283,854,451]},
        {"id":2834,"class":"hero_20","pixels":900,"bbox":[271,326,298,387]}
    ]);
    study["ivy"] = json!([[2834, 91]]);
    study["color_patches"] = json!([
        {"entity":2825,"pixels":67,"bbox":[780,283,795,299]},
        {"entity":2834,"pixels":25,"bbox":[293,382,298,387]}
    ]);
    let mut row: Decision = serde_json::from_value(json!({
        "review":"client.json","sha256":"digest","split":"train","confirmed_effects":[2825,2834]
    }))?;
    let report: Study = serde_json::from_value(study.clone())?;
    assert_eq!(report.color_review(4).status(), "review_color_effects");
    assert!(report.check_selection(&row, 4).is_err());
    row.ordinary_ivy.push([2834, 91]);
    assert_eq!(report.color_review(3).status(), "held_color_only");
    assert!(report.check_selection(&row, 3).is_err());
    report.check_selection(&row, 4)?;
    report.check_selection(&row, 5)?;
    for bbox in [
        [270, 382, 275, 387],
        [293, 325, 298, 330],
        [293, 382, 299, 387],
        [293, 382, 298, 388],
        [780, 283, 795, 299],
    ] {
        study["color_patches"][1]["bbox"] = json!(bbox);
        let held: Study = serde_json::from_value(study.clone())?;
        assert_eq!(held.color_review(4).status(), "held_color_only");
        assert!(held.check_selection(&row, 4).is_err());
        assert!(held.check_selection(&row, 5).is_err());
    }
    for ids in [vec![], vec![2825], vec![2834, 2825], vec![2825, 2825, 2834]] {
        row.confirmed_effects = ids;
        assert!(report.check_selection(&row, 4).is_err());
        assert!(report.check_selection(&row, 5).is_err());
    }
    Ok(())
}
