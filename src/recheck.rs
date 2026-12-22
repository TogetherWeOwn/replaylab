//! Rerun today's checks on earlier decisions without editing any labels.
//! Regenerate the requested ticks directly from the original recordings.
use super::*;
use serde_json::Value;

#[derive(clap::Args)]
pub struct Recheck {
    /// Ordered JSON list of reviewed joint manifests, as in export --manifest-list.
    pub sources: PathBuf,
    /// Optional reference for cross-checking fixed objective sites in each recording.
    #[arg(long)]
    pub locations: Option<PathBuf>,
    /// New JSON report. The command exits unsuccessfully if any frame needs review.
    pub out: PathBuf,
}

// A blocked border ray, a few rays through glass or a nearby actor can
// deserve a closer look even though none justifies an automatic label.
// Include one warning per unboxed entity along with the prior decision.
fn unboxed(
    decision: &Decision,
    objects: &[Item],
    points: &[plan::Projected],
    close: &[u32],
) -> Vec<Value> {
    let ids: Set<_> = points
        .iter()
        .filter(|p| p.watch)
        .map(|p| p.id)
        .chain(close.iter().copied())
        .filter(|&id| !objects.iter().any(|o| u32::from(o.id) == id))
        .collect();
    ids.into_iter()
        .map(|id| {
            let p = points.iter().find(|p| p.id == id);
            let a = decision.actors.iter().find(|a| a.id == id);
            json!({
                "id":id,
                "class":a.map(|a| &a.class).or_else(|| p.map(|p| &p.class)),
                "disposition":a.map(|a| &a.disposition),
                "near_camera":close.contains(&id),
                "projection":p
            })
        })
        .collect()
}

#[test]
fn report_unboxed_risks_once_and_leave_the_label_alone() {
    let d = Decision {
        frame_sha256: String::new(),
        tick: 900,
        disposition: "verified_full_frame".into(),
        hud_view: viewport::HudView::Unconfirmed,
        reviewed_sizes: vec![320, 640],
        actors: vec![DecisionActor {
            patron_phase: None,
            id: 2,
            class: "hero_20".into(),
            disposition: "stone_form".into(),
            bbox: None,
        }],
    };
    let item = Item {
        id: 1,
        class: "hero_1".into(),
        bbox: [300, 200, 600, 700],
        pixels: 0,
        relation: None,
        team: None,
    };
    let probe = |id, watch| plan::Projected {
        hero_model: None,
        zipline_lane: None,
        id,
        class: format!("hero_{id}"),
        x: 11.,
        y: 50.,
        depth_m: 18.,
        clear: 0,
        on_screen: 6,
        surface_mask: 0,
        watch,
        edge_check: watch,
        tip_only: false,
        hand_only: false,
        shrine_only: false,
        primary: id == 1,
        transitioning: false,
    };
    let mut second = probe(2, true);
    second.class = "hero_20".into();
    let pts = [probe(1, true), second, probe(3, false), probe(4, true)];
    let got = unboxed(&d, std::slice::from_ref(&item), &pts, &[1, 2, 7]);
    assert_eq!(got.len(), 3);
    assert_eq!(got[0]["id"], 2);
    assert_eq!(got[0]["near_camera"], true);
    assert_eq!(got[0]["disposition"], "stone_form");
    assert_eq!(got[1]["id"], 4);
    assert_eq!(got[1]["projection"]["edge_check"], true);
    assert_eq!(got[1]["class"], "hero_4");
    assert_eq!(got[2]["id"], 7);
    assert!(got[2]["projection"].is_null());
    assert_eq!(got[2]["near_camera"], true);
    assert!(unboxed(&d, &[item], &pts[..1], &[]).is_empty());
}

fn compare(
    sample: &Sample,
    decision: &Decision,
    frame: &replay::Frame,
    target: u32,
    map: &geo::Map,
    pose: [f64; 6],
) -> Result<Vec<Value>> {
    let (width, height) = image::image_dimensions(&sample.image)?;
    ensure!((width, height) == (2560, 1440), "Changed view dimensions");
    let expected = template(frame, sample.hash.clone(), true);
    let current = conclude(
        decision,
        &expected,
        frame,
        &sample.image,
        &sample.group,
        &sample.split,
    )?
    .context("Original review now on hold")?;
    ensure!(
        serde_json::to_value(current.objects)? == serde_json::to_value(&sample.objects)?,
        "Original objects differ from the current replay"
    );
    let eye = [pose[0] as f32, pose[1] as f32, pose[2] as f32];
    ensure!(!map.enclosure(eye).suspect, "Camera may be inside scenery");
    let points = plan::inspect_view(map, frame, pose, target, width, height);
    let close = plan::lens_risks(frame, eye, target);
    if sample.objects.is_empty() {
        ensure!(
            target == 0 && !points.iter().any(|a| a.watch) && close.is_empty(),
            "Inspect empty frame for a possible actor"
        );
    } else {
        ensure!(
            target != 0 && points.iter().any(|p| p.primary && !p.transitioning),
            "Unconfirmed primary actor"
        );
    }
    cross_check(decision, &sample.objects, &points, width)?;
    Ok(unboxed(decision, &sample.objects, &points, &close))
}

fn publish(out: &Path, report: &Value, held: usize) -> Result<()> {
    let parent = out
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    fs::create_dir_all(parent)?;
    let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
    serde_json::to_writer_pretty(tmp.as_file_mut(), report)?;
    tmp.as_file().sync_all()?;
    tmp.persist_noclobber(out)?;
    ensure!(held == 0, "{held} frames need review. See the report");
    Ok(())
}

pub fn run(home: &Path, args: Recheck) -> Result<()> {
    ensure!(!args.out.exists(), "Use a fresh report path");
    let source_hash = install::sha(&args.sources)?;
    let mut rest = Vec::new();
    let first = dataset::expand_list(&args.sources, &mut rest)?;
    let mut payload = Batch {
        classes: vec![],
        samples: vec![],
    };
    let mut files = vec![];
    for path in std::iter::once(first).chain(rest) {
        let hash = install::sha(&path)?;
        let b: Batch = read(&path)?;
        dataset::source_classes(&b)?;
        payload.samples.extend(b.samples);
        files.push((path, hash));
    }
    dataset::groups(&payload)?;
    let registry = npc::Catalog::current(home)?;
    let source = &registry.source;
    let map = geo::Map::open(&install::active(home, source)?)?;
    let mut matches = Map::new();
    for (i, s) in payload.samples.iter().enumerate() {
        ensure!(
            s.evidence == "reviewed" && s.view == "fly" && s.origin.is_some(),
            "Use reviewed fly frames only"
        );
        dataset::validate_origin(s)?;
        scope(s, Some(&registry))?;
        let clock = chain::load(s)?.context("Missing verified clock")?;
        clock.check(&s.group, &s.hash)?;
        let (mid, _, _) = clock.recording();
        matches.entry(mid).or_insert_with(Vec::new).push((i, clock));
    }
    let locations = args
        .locations
        .as_ref()
        .map(|p| install::sha(p))
        .transpose()?;
    let mut results = vec![];
    let mut held = 0;
    let mut flagged = 0;
    for (mid, rows) in &matches {
        let path = home
            .join("library")
            .join(mid.to_string())
            .join(format!("{mid}.dem"));
        let digest = install::sha(&path)?;
        let mut ticks = Set::new();
        for (_, clock) in rows {
            let (_, hash, tick) = clock.recording();
            ensure!(digest == hash, "Wrong recording for match {mid}");
            ticks.insert(tick);
        }
        let tmp = tempfile::tempdir_in(home)?;
        let dst = tmp.path().join("index");
        replay::run_with_units(
            &path,
            &dst,
            ticks.into_iter().collect(),
            0,
            source.client,
            Some(npc::Catalog::current(home)?),
        )?;
        let idx: replay::Index = read(&dst.join("index.json"))?;
        ensure!(idx.match_id == *mid && idx.demo == digest, "Wrong index");
        registry.verify(&idx, &dst.join("npcs.json"))?;
        let play = idx.active()?;
        if let Some(p) = &args.locations {
            ensure!(
                Some(locations::check(p, &registry, &idx)?) == locations,
                "Locations changed"
            );
        }
        for (i, clock) in rows {
            let s = &payload.samples[*i];
            let (_, _, tick) = clock.recording();
            let origin = s.origin.as_ref().context("Missing original review")?;
            let review: ReviewFile = read(&origin.file)?;
            let d = review
                .decisions
                .iter()
                .find(|r| r.frame_sha256 == s.hash)
                .context("Missing decision")?;
            let data = chain::pending(s.image.parent().context("Missing batch")?)?;
            ensure!(
                data["source"] == serde_json::to_value(source)?
                    && data["png_hash"] == s.hash
                    && data["reported_demo_tick"] == tick
                    && data["demo_sha256"] == digest
                    && data["match_id"] == *mid
                    && install::sha(&s.image)? == s.hash
                    && install::sha(&origin.file)? == origin.sha256,
                "Changed source frame {i}"
            );
            let f = idx
                .frames
                .iter()
                .find(|f| f.tick == tick)
                .context("Frame missing in fresh index")?;
            ensure!(
                data["reported_engine_tick"] == f.net,
                "Engine clock mismatch"
            );
            let r = &data["requested"];
            let target: u32 = serde_json::from_value(r["target"].clone())?;
            let pose: [f64; 6] = serde_json::from_value(data["reported_pose"].clone())?;
            let result = play.check(tick).and_then(|_| {
                if !s.objects.is_empty() {
                    ensure!(
                        f.actors.iter().any(|a| a.entity == target
                            && r["serial"] == a.serial
                            && actor_key(a).is_some_and(|k| r["identity"] == k)),
                        "Changed target identity"
                    );
                }
                compare(s, d, f, target, &map, pose)
            });
            let (hold, unboxed) = match result {
                Ok(warnings) => {
                    flagged += usize::from(!warnings.is_empty());
                    (None, Some(warnings))
                }
                Err(e) => {
                    held += 1;
                    (Some(e.to_string()), None)
                }
            };
            results.push(
                json!({"index":i,"input":s.hash,"decision_sha256":origin.sha256,"match_id":mid,
                "tick":tick,"split":s.split,"hold":hold,"unboxed_candidates":unboxed}),
            );
        }
        ensure!(install::sha(&path)? == digest, "Recording changed");
    }
    results.sort_by_key(|r| r["index"].as_u64());
    ensure!(
        install::identity()?.1 == *source && install::sha(&args.sources)? == source_hash,
        "Source changed"
    );
    for (path, hash) in &files {
        ensure!(install::sha(path)? == *hash, "Manifest changed");
    }
    let report = json!({"checked":results.len(),"held":held,"frames_with_unboxed_candidates":flagged,"matches":matches.len(),
        "geometry_version":geo::GEOMETRY_VERSION,"client":source.client,"locations_sha256":locations,"sources_sha256":source_hash,"manifest_sha256":files.iter().map(|(_,h)|h).collect::<Vec<_>>(),
        "frames":results,"note":"Replay, source and geometry checks only. Inspect the pixels independently."});
    publish(&args.out, &report, held)?;
    println!(
        "Rechecked {} frames against {} recordings. {flagged} frames have possible unboxed actors to inspect.",
        payload.samples.len(),
        matches.len()
    );
    Ok(())
}

#[test]
fn hold_report_is_written_but_never_overwritten() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let path = tmp.path().join("report.json");
    let report = json!({"held":1});
    let err = publish(&path, &report, 1).unwrap_err();
    assert!(err.to_string().contains("need review"));
    assert!(publish(&path, &json!({"held":0}), 0).is_err());
    assert_eq!(read::<Value>(&path)?, report);
    publish(&tmp.path().join("clean.json"), &json!({"held":0}), 0)?;
    Ok(())
}
