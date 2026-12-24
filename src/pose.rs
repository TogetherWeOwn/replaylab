use crate::animation::{Skeleton, TrackRecord};
use crate::geo::clip::original_pose::{self, Control, Mix, Step};
use crate::keyframes::Keyframes;
use crate::{
    animation::Animation,
    assets::Library,
    content,
    geo::clip,
    install, playback,
    replay::{Recording, motion},
    rig, slots,
};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap as Map, BTreeSet as Set},
    path::Path,
};
#[path = "placement.rs"]
mod placement;
#[path = "pose_timing.rs"]
mod timing;
use crate::viewport::StudyFrame;
pub(crate) use placement::{Camera, cover::Coverage};
use placement::{Projection, Views};

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Request {
    #[serde(default, skip_serializing_if = "StudyFrame::is_inset")]
    pub frame: StudyFrame,
    pub match_id: u32,
    pub actors: Vec<motion::Selection>,
    #[serde(default)]
    pub cameras: Vec<Camera>,
    #[serde(default)]
    pub map_sightlines: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub check_breakables: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub neutral_pose_lag: Option<std::num::NonZeroU32>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub verify_repeats: bool,
    #[serde(skip)]
    pub verify_idle: bool,
    #[serde(skip)]
    pub check_frustum: bool,
}

#[derive(Serialize)]
struct Row {
    #[serde(flatten)]
    sample: motion::Snapshot,
    #[serde(skip_serializing_if = "Option::is_none")]
    placement: Option<motion::Snapshot>,
    assets: String,
    lod0_mesh_indices: Option<Vec<usize>>,
    inferred_tasks: Option<Vec<crate::recipe::Task>>,
    playback: Option<playback::Playback>,
    playback_hold: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    measurement: Option<clip::Measurement>,
    #[serde(skip_serializing_if = "Option::is_none")]
    measurement_hold: Option<&'static str>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    projections: Vec<Projection>,
    #[serde(skip_serializing_if = "Option::is_none")]
    projection_hold: Option<&'static str>,
    prefix_u32: Option<u32>,
    net_minus_prefix: Option<i64>,
}

impl Row {
    fn anchor(&self) -> &motion::Snapshot {
        self.placement.as_ref().unwrap_or(&self.sample)
    }

    fn clock(&self) -> (u32, u32) {
        let body = self.anchor();
        (body.tick, body.net)
    }
}

#[derive(Serialize)]
struct Report<'a> {
    #[serde(skip_serializing_if = "StudyFrame::is_inset")]
    frame: StudyFrame,
    schema: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    neutral_pose_lag: Option<std::num::NonZeroU32>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    verify_repeats: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    verify_idle: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    check_frustum: bool,
    match_id: u32,
    demo: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    entity: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    serial: Option<u32>,
    source: install::Source,
    graph_inventory: std::path::PathBuf,
    graph_sha256: String,
    animation_inventory: std::path::PathBuf,
    animation_sha256: String,
    animation_library: Option<String>,
    tracks_sha256: String,
    ledger: String,
    assets: &'a Map<String, serde_json::Value>,
    snapshots: &'a [Row],
    pose_reconstructed: bool,
    labels_produced: usize,
    measurements_requested: bool,
    measured_samples: usize,
    cameras: &'a [Camera],
    #[serde(skip_serializing_if = "Option::is_none")]
    map_geometry: Option<Geometry>,
    #[serde(skip_serializing_if = "Option::is_none")]
    breakables: Option<placement::cover::Scene>,
    note: &'static str,
}

#[derive(Serialize)]
struct Geometry {
    version: u32,
    triangles_sha256: String,
    nodes_sha256: String,
}

struct Plan<'a> {
    rig: &'a Skeleton,
    steps: Vec<Step<'a>>,
    time: Option<(f32, f32)>,
}

fn steps<'a>(
    row: &'a Row,
    model: &rig::Evidence,
    library: &'a Animation,
    keys: &Map<String, Keyframes>,
) -> Result<Plan<'a>, &'static str> {
    let data = row.playback.as_ref().ok_or("playback_unavailable")?;
    let tasks = row.inferred_tasks.as_ref().ok_or("missing_tasks")?;
    if row.lod0_mesh_indices.as_ref().is_none_or(Vec::is_empty) {
        return Err("no_active_mesh");
    }
    if !model
        .graphs
        .iter()
        .any(|name| crate::resource::id(name) == row.sample.graph)
    {
        return Err("unlinked_actor_graph");
    }
    let mut plan = Vec::with_capacity(tasks.len());
    let first = data.samples.first().ok_or("missing_sample")?;
    let clip_meta = library.clips.get(&first.clip).ok_or("missing_sample")?;
    let rig = library
        .skeletons
        .get(&clip_meta.skeleton)
        .ok_or("unlinked_skeleton")?;
    let time = (tasks.len() == 1).then_some((first.seconds, clip_meta.seconds));
    for (i, t) in tasks.iter().enumerate() {
        let next = match (t.kind, t.inputs.as_slice()) {
            // A write forwards its input. A read (kind 5) needs history absent from a single tick.
            (0, &[input]) => Step::CacheWrite {
                from: usize::from(input),
            },
            (1, []) => {
                let sample = data
                    .samples
                    .iter()
                    .find(|s| s.task == i)
                    .ok_or("missing_sample")?;
                let meta = library.clips.get(&sample.clip).ok_or("missing_sample")?;
                if !model.skeletons.contains(&meta.skeleton) {
                    return Err("unlinked_skeleton");
                }
                if meta.float_channels || meta.secondary || meta.model_space {
                    return Err("additional_animation_data");
                }
                if meta.skeleton != clip_meta.skeleton {
                    return Err("different_skeletons");
                }
                let track = keys.get(&sample.clip).ok_or("missing_source_tracks")?;
                let keys = track
                    .sample(sample.phase_u16)
                    .map_err(|_| "invalid_source_keys")?;
                Step::Sample {
                    keys,
                    additive: meta.additive,
                }
            }
            (4, &[input]) => {
                let limb = data
                    .reaches
                    .iter()
                    .find(|f| f.task == i)
                    .ok_or("missing_reach")?;
                Step::Adjust {
                    from: usize::from(input),
                    control: Control::Reach(limb),
                }
            }
            (6..=9, &[a, b]) => {
                let blend = data
                    .blends
                    .iter()
                    .find(|v| v.task == i)
                    .ok_or("missing_blend")?;
                let mask = blend.bone_weights(rig)?;
                let kind = match (t.kind, mask) {
                    (6, None) => Mix::Local,
                    (7, mask) => Mix::Additive(mask),
                    (8, mask) => Mix::Overlay(mask),
                    (9, Some(mask)) => Mix::Model(mask),
                    (9, None) => return Err("missing_model_mask"),
                    _ => return Err("masked_blend"),
                };
                Step::Mix {
                    from: usize::from(a),
                    to: usize::from(b),
                    weight: f64::from(blend.weight_u8) / 255.,
                    kind,
                }
            }
            (10, &[input]) => {
                let turn = data
                    .looks
                    .iter()
                    .find(|f| f.task == i)
                    .ok_or("missing_look")?;
                Step::Adjust {
                    from: usize::from(input),
                    control: Control::Look(turn),
                }
            }
            (11, &[input]) => {
                let f = data
                    .follows
                    .iter()
                    .find(|f| f.task == i)
                    .ok_or("missing_follow")?;
                Step::Adjust {
                    from: usize::from(input),
                    control: Control::Follow(f),
                }
            }
            (12, []) => Step::Zero,
            _ => return Err("unsupported_pose_modifier"),
        };
        plan.push(next);
    }
    Ok(Plan {
        rig,
        steps: plan,
        time,
    })
}

fn measure_rows(
    rows: &mut [Row],
    models: &Map<u64, rig::Evidence>,
    animations: &Animation,
    index: &content::Index,
    request: &Request,
    map: Option<&crate::geo::Map>,
    props: Option<&placement::cover::Scene>,
) -> Result<()> {
    let cameras = request.cameras.as_slice();
    let mut tracks = std::fs::File::open(index.tracks())?;
    let mut keys = Map::new();
    for row in rows.iter() {
        let Some(playback) = &row.playback else {
            continue;
        };
        for sample in &playback.samples {
            if keys.contains_key(&sample.clip) {
                continue;
            }
            let Some(meta) = animations.clips.get(&sample.clip) else {
                continue;
            };
            if let Some(record @ TrackRecord::Packed { .. }) = &meta.tracks {
                let track = record
                    .read(&mut tracks, meta.frames)
                    .with_context(|| format!("Read {}", sample.clip))?;
                keys.insert(sample.clip.clone(), track);
            }
        }
    }
    ensure!(
        install::sha(&index.tracks())? == index.summary.tracks_sha256,
        "Track cache changed while reading"
    );
    let scheduled: Set<_> = cameras.iter().map(|c| (c.tick, c.engine)).collect();
    let mut remaining = cameras;
    let mut first = true;
    loop {
        let n = if map.is_some() {
            remaining.len().min(64)
        } else {
            remaining.len()
        };
        let (batch, tail) = remaining.split_at(n);
        let mut active = Map::<_, Vec<Camera>>::new();
        for &camera in batch {
            active
                .entry((camera.tick, camera.engine))
                .or_default()
                .push(camera);
        }
        let mut groups = Map::<_, Vec<&mut Row>>::new();
        for row in &mut *rows {
            let key = row.clock();
            if active.contains_key(&key) || (first && !scheduled.contains(&key)) {
                groups.entry(row.sample.model).or_default().push(row);
            }
        }
        for (id, group) in groups {
            let model = &models[&id];
            let mut sampler = None;
            for row in group {
                if row.measurement_hold.is_some() || row.projection_hold.is_some() {
                    continue;
                }
                let plan = match steps(row, model, animations, &keys) {
                    Ok(plan) => plan,
                    Err(reason) => {
                        row.measurement_hold = Some(reason);
                        continue;
                    }
                };
                if sampler.is_none() {
                    sampler = Some(clip::Sampler::open(&model.glb)?);
                }
                let sampler = sampler.as_ref().unwrap();
                let selected = row
                    .lod0_mesh_indices
                    .as_deref()
                    .context("Missing selected meshes")?;
                let mut hold = None;
                let mut views = active.get(&row.clock()).and_then(|cameras| {
                    Views::new(row.anchor(), cameras, map, request.frame.viewport())
                        .map_err(|why| hold = Some(why))
                        .ok()
                });
                let measurement =
                    original_pose::solve(plan.rig, plan.steps).and_then(
                        |solved| match &mut views {
                            Some(v) => sampler.original(
                                plan.rig,
                                solved,
                                plan.time,
                                selected,
                                Some(&mut |points, indices| v.observe(points, indices)),
                            ),
                            None => sampler.original(plan.rig, solved, plan.time, selected, None),
                        },
                    );
                if let Err(e) = &measurement
                    && let Some(reason) = e.downcast_ref::<clip::PoseHold>()
                {
                    row.measurement_hold = Some(reason.0);
                    continue;
                }
                let measurement = measurement.with_context(|| {
                    format!(
                        "Measure actor {} at tick {}",
                        row.sample.entity, row.sample.tick
                    )
                })?;
                if let Some(v) = views {
                    row.projections
                        .extend(v.finish(request.check_frustum.then_some(&measurement)));
                }
                row.measurement = Some(measurement);
                row.projection_hold = hold;
            }
            if sampler.is_some() {
                ensure!(
                    install::sha(&model.glb)? == model.digest,
                    "Model changed during measurement"
                );
            }
        }
        if map.is_some() {
            for (key, group) in active {
                let mut missing = 0;
                let mut comparable: Vec<Vec<&mut Projection>> =
                    (0..group.len()).map(|_| vec![]).collect();
                for row in rows.iter_mut().filter(|row| row.clock() == key) {
                    if row.measurement_hold.is_some() || row.projection_hold.is_some() {
                        missing += 1;
                    } else {
                        let start = row
                            .projections
                            .len()
                            .checked_sub(group.len())
                            .context("Incomplete camera batch")?;
                        for (scene, view) in
                            comparable.iter_mut().zip(&mut row.projections[start..])
                        {
                            scene.push(view);
                        }
                    }
                }
                for mut views in comparable {
                    placement::compare_scene(&mut views, missing, props)?;
                }
            }
        }
        if tail.is_empty() {
            return Ok(());
        }
        first = false;
        remaining = tail;
    }
}

#[derive(Serialize)]
pub(crate) struct Counts {
    snapshots: usize,
    model_graph_pairs: usize,
    measured_samples: usize,
}

pub(crate) fn report(
    home: &Path,
    request: Request,
    out: &Path,
    measure: bool,
    prepared: Option<install::Generation>,
) -> Result<()> {
    let study = install::Study::open(home, prepared)?;
    let counts = analyze(&study, request, out, measure, None)?;
    println!(
        "{}",
        serde_json::json!({"report":out,"snapshots":counts.snapshots,"model_graph_pairs":counts.model_graph_pairs,"measured_samples":counts.measured_samples})
    );
    Ok(())
}

pub(crate) fn analyze(
    study: &install::Study<'_>,
    request: Request,
    out: &Path,
    measure: bool,
    expected_demo: Option<&str>,
) -> Result<Counts> {
    ensure!(!out.exists(), "Choose a new report");
    ensure!(
        !request.check_frustum || (request.map_sightlines && measure),
        "Checking the camera frustum requires map sightlines and --measure"
    );
    ensure!(
        !request.verify_idle || (measure && request.neutral_pose_lag.is_none()),
        "Checking stationary neutrals needs --measure without a neutral timing offset"
    );
    ensure!(
        !request.verify_repeats || (measure && request.neutral_pose_lag.is_none()),
        "Checking repeated recipes needs --measure without a neutral timing offset"
    );
    ensure!(
        request.neutral_pose_lag.is_none() || (measure && !request.cameras.is_empty()),
        "A neutral timing comparison needs cameras and --measure"
    );
    ensure!(
        measure || request.cameras.is_empty(),
        "Camera measurements require --measure"
    );
    ensure!(
        !request.map_sightlines || !request.cameras.is_empty(),
        "Map sightlines require at least one camera"
    );
    ensure!(
        !request.check_breakables || request.map_sightlines,
        "Checking breakables requires map sightlines and cameras"
    );
    let mid = request.match_id;
    let source = &study.source;
    let recording = Recording::open(study.home, mid, source.client)?;
    if let Some(digest) = expected_demo {
        study.check().context("Study inputs changed")?;
        ensure!(digest == recording.digest(), "Study recording changed");
    }
    let prop_ticks = request
        .cameras
        .iter()
        .filter(|_| request.check_breakables)
        .map(|c| c.tick)
        .collect();
    let motion::Samples {
        snapshots: samples,
        props,
    } = motion::sample_with_history(
        &recording.path,
        mid,
        source.client,
        &request.actors,
        request.verify_repeats,
        request.verify_idle,
        crate::replay::breakables::Selection {
            ticks: prop_ticks,
            include_vaults: request.frame == StudyFrame::Native,
        },
    )?;
    for (i, camera) in request.cameras.iter().enumerate() {
        camera.check(&samples)?;
        ensure!(!request.cameras[..i].contains(camera), "Duplicate camera");
    }
    let samples = timing::pair(samples, &request.cameras, request.neutral_pose_lag)?;
    let installed;
    let index = match &study.origin {
        install::Origin::Installed(game) => {
            installed = content::prepare(study.home, game, source, false)?;
            &installed
        }
        install::Origin::Prepared(saved) => &saved.inventory.index,
    };
    let library = Library::load(index)?;
    let graph_index = index.graphs()?;
    let animations = index.animation()?;
    let supported = playback::supported(index.animation_library());
    let ids = samples
        .iter()
        .map(|(s, _)| s.model)
        .chain(
            props
                .values()
                .flat_map(|frame| frame.active.iter().map(|p| p.model)),
        )
        .collect();
    let models = match &study.origin {
        install::Origin::Installed(game) => rig::recorded(study.home, game, index, &library, ids)?,
        install::Origin::Prepared(saved) => saved.actors.recorded(&library, ids)?,
    };
    let breakables = request
        .check_breakables
        .then(|| placement::cover::Scene::load(props, &models, &library))
        .transpose()?;
    let mut assets = Map::new();
    let mut dictionaries = Map::new();
    let mut rows = Vec::new();
    for (sample, placement) in samples {
        let evidence = &models[&sample.model];
        let pair = (
            format!("{:016x}", sample.model),
            format!("{:016x}", sample.graph),
        );
        let key = format!("{}-{}", pair.0, pair.1);
        let graph = library.asset(sample.graph, ".vnmgraph")?;
        let root = graph_index
            .get(&graph.name)
            .context("Missing recorded animation graph")?;
        let dictionary = dictionaries
            .entry(sample.graph)
            .or_insert_with(|| {
                supported
                    .then(|| slots::resources(&graph_index, &graph.name))
                    .flatten()
            })
            .as_deref();
        if !assets.contains_key(&key) {
            let model = library.asset(sample.model, ".vmdl")?;
            let (deps, unresolved) = library.links(
                &graph.name,
                &[".vnmgraph", ".vnmvar", ".vnmskel", ".vnmclip"],
            );
            let graphs = matching(&deps, ".vnmgraph");
            let clips = matching(&deps, ".vnmclip");
            let skeletons = matching(&deps, ".vnmskel");
            let linked = model.links.contains(&graph.name);
            let shared_skeletons = skeletons
                .iter()
                .filter(|s| model.links.contains(*s))
                .collect::<Vec<_>>();
            assets.insert(key.clone(),serde_json::json!({
                "model":model.name,"model_record":evidence.record,"model_sha256":evidence.digest,"graph":graph.name,
                "model_id":pair.0,"graph_id":pair.1,"graphs":graphs,"root_graph":root,
                "graph_referenced_by_model":linked,"skeletons":skeletons,"shared_skeletons":shared_skeletons,
                "available_clips":clips,"unresolved":unresolved,"resource_slots":dictionary
            }));
        }
        let stamp = sample.network_stamp();
        let inferred_tasks = supported
            .then(|| crate::recipe::topology(&sample.topology))
            .flatten();
        let decoded = (|| {
            if !supported {
                return Err("unsupported_animation_build");
            }
            if sample.graph_update_enabled != Some(true) && sample.idle_from.is_none() {
                return Err("graph_disabled_or_unknown");
            }
            if stamp != Some(sample.net)
                && sample.repeated_from.is_none()
                && sample.idle_from.is_none()
            {
                return Err("different_network_tick");
            }
            if sample.primary_graph_id.as_deref() != Some(pair.1.as_str())
                || sample.context_iteration != Some(1)
                || sample.external_resources
            {
                return Err("unsupported_graph_context");
            }
            playback::decode(
                inferred_tasks.as_deref().ok_or("unknown_task_layout")?,
                &sample.dynamic[4..],
                dictionary.ok_or("incomplete_resource_table")?,
                &root.skeleton,
                &animations,
            )
            .ok_or("unresolved_playback")
        })();
        let (playback, playback_hold) = match decoded {
            Ok(data) => (Some(data), None),
            Err(reason) => (None, Some(reason)),
        };
        rows.push(Row {
            assets: key,
            placement,
            lod0_mesh_indices: sample
                .mesh_group_mask
                .as_deref()
                .map(|mask| evidence.layout.select(mask))
                .transpose()?,
            prefix_u32: stamp,
            net_minus_prefix: stamp.map(|t| i64::from(sample.net) - i64::from(t)),
            inferred_tasks,
            playback,
            playback_hold,
            measurement: None,
            measurement_hold: None,
            projections: vec![],
            projection_hold: None,
            sample,
        });
    }
    let mut map_geometry = None;
    if measure {
        let map = if request.map_sightlines {
            let dir = study.map()?;
            let bvh = crate::geo::Map::open(&dir)?;
            let seal = install::valid(&dir, source)?;
            map_geometry = Some(Geometry {
                version: seal.geometry_version,
                triangles_sha256: seal.artifacts["triangles"].clone(),
                nodes_sha256: seal.artifacts["nodes"].clone(),
            });
            Some(bvh)
        } else {
            None
        };
        measure_rows(
            &mut rows,
            &models,
            &animations,
            index,
            &request,
            map.as_ref(),
            breakables.as_ref(),
        )?;
    }
    let measured_samples = rows.iter().filter(|row| row.measurement.is_some()).count();
    let single = match request.actors.as_slice() {
        [one] => Some(one),
        _ => None,
    };
    let body = Report {
        schema: if request.check_frustum {
            12
        } else if request.verify_idle {
            11
        } else if request.check_breakables {
            10
        } else if request.verify_repeats {
            9
        } else if request.neutral_pose_lag.is_some() {
            8
        } else {
            7
        },
        neutral_pose_lag: request.neutral_pose_lag,
        verify_repeats: request.verify_repeats,
        verify_idle: request.verify_idle,
        check_frustum: request.check_frustum,
        frame: request.frame,
        match_id: mid,
        demo: recording.digest().to_owned(),
        entity: single.map(|a| a.entity),
        serial: single.map(|a| a.serial),
        source: source.clone(),
        graph_inventory: index.dir.join("graphs.json"),
        animation_library: index.animation_library().map(str::to_owned),
        tracks_sha256: index.summary.tracks_sha256.clone(),
        graph_sha256: index.summary.graph_sha256.clone(),
        animation_inventory: index.dir.join("animation.json"),
        animation_sha256: index.summary.animation_sha256.clone(),
        ledger: index.summary.ledger_sha256.clone(),
        assets: &assets,
        snapshots: &rows,
        pose_reconstructed: false,
        labels_produced: 0,
        measurements_requested: measure,
        measured_samples,
        cameras: &request.cameras,
        map_geometry,
        breakables,
        note: if request.verify_idle {
            "Research only. idle_from identifies the last enabled recipe before a continuous stationary interval. repeated_from identifies a one-tick repeat while enabled. Neither proves how the game rendered the actor."
        } else if request.verify_repeats {
            "Research only. A repeated_from row uses the current transform and the identical recipe verified on the preceding tick. Final in-game poses and pixel alignment are unverified."
        } else if request.neutral_pose_lag.is_some() {
            "Timing experiment only. A neutral's animation is from its row tick. Its position, rotation and camera clocks are from placement. Simultaneous visibility and image alignment are unverified."
        } else {
            "Research only. Source clip tracks mapped to glTF joints in scene coordinates. Unmapped joints follow their model parents at rest. Limb distances describe each reach when applied. Later tasks can move the limb. No cloth simulation. Final in-game poses and pixel alignment are unverified."
        },
    };
    let parent = out.parent().context("missing parent")?;
    let mut file = tempfile::NamedTempFile::new_in(if parent.as_os_str().is_empty() {
        Path::new(".")
    } else {
        parent
    })?;
    use std::io::Write;
    let mut writer = std::io::BufWriter::new(&mut file);
    serde_json::to_writer(&mut writer, &body)?;
    writer.flush()?;
    drop(writer);
    file.as_file().sync_all()?;
    study
        .check()
        .context("Source changed during replay study")?;
    if let install::Origin::Prepared(saved) = &study.origin {
        saved.inventory.check()?;
        saved.actors.check(&models)?;
    }
    recording.check()?;
    file.persist_noclobber(out)?;
    Ok(Counts {
        snapshots: rows.len(),
        model_graph_pairs: assets.len(),
        measured_samples,
    })
}

fn matching<'a>(paths: &'a Set<String>, ext: &str) -> Vec<&'a String> {
    paths.iter().filter(|p| p.ends_with(ext)).collect()
}
