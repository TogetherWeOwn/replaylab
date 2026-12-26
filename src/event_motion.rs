//! Diagnostic projections for verified replay images. The sampled entity
//! position and the visible body can disagree, especially in fast motion.
use super::*;
#[path = "orb_pixels.rs"]
mod pixels;

#[derive(clap::Args)]
pub struct Motion {
    /// Directory from verify-frames for an orb or Deadhead study.
    pub captures: PathBuf,
    /// Original recording. Reparsed at the captured ticks and four preceding ticks.
    pub replay: PathBuf,
    /// New JSON report of projected centers. Contains no training labels.
    pub out: PathBuf,
    /// Also plan isolated same-pose orb studies this many ticks after the original in-window capture.
    #[arg(long, value_delimiter = ',', num_args = 1)]
    pub later: Vec<u32>,
    /// Include messages observed for the same launch or skull, even outside the image tick.
    #[arg(long)]
    pub event_evidence: bool,
    /// Sample RGB values and nearby patches at every comparable projection (orb studies only).
    #[arg(long)]
    pub orb_pixels: bool,
}

fn same(a: &Actor, b: &Actor) -> bool {
    a.entity == b.entity
        && a.serial == b.serial
        && a.kind == b.kind
        && b.in_stream == Some(true)
        && a.orb == b.orb
        && ((a.skull.is_some() && b.skull == a.skull && b.hp.is_some_and(|v| v > 0))
            || a.orb.is_some())
}

fn pixel(pose: [f64; 6], pos: [f32; 3]) -> Option<[f32; 2]> {
    let v = fly_view(
        [pose[0] as f32, pose[1] as f32, pose[2] as f32],
        [pose[3] as f32, pose[4] as f32],
    );
    let q = Vec3::from(pos) - v.eye;
    let z = v.dir.dot(q);
    if z <= 8. {
        return None;
    }
    let xy = [
        1280. + 960. * q.dot(v.right) / z,
        720. + 960. * q.dot(v.down) / z,
    ];
    ((0.0..2560.).contains(&xy[0]) && (0.0..1440.).contains(&xy[1])).then_some(xy)
}

fn trace(idx: &Index, f: &Frame, a: &Actor, pose: [f64; 6]) -> Vec<Option<[f32; 2]>> {
    (0..=4)
        .map(|lag| {
            let tick = f.tick.checked_sub(lag)?;
            let net = f.net.checked_sub(lag)?;
            let prior = idx.frames.iter().find(|r| r.tick == tick && r.net == net)?;
            if idx.seconds(f)? - idx.seconds(prior)? != f64::from(lag) / 64.
                || (lag > 0 && idx.pauses.range(net + 1..=f.net).next().is_some())
            {
                return None;
            }
            let v = prior.actors.iter().find(|b| same(a, b))?;
            pixel(pose, v.pos)
        })
        .collect()
}

fn validate(
    idx: &Index,
    f: &Frame,
    a: &Actor,
    row: &Value,
    launches: &BTreeMap<Key, Launch>,
) -> Result<()> {
    let now = idx.seconds(f).context("Inactive or paused event")?;
    let ev = &row["event"];
    ensure!(
        a.in_stream == Some(true)
            && ev["research_only"] == true
            && ev["clock_seconds"].as_f64() == Some(now)
            && row["target"] == a.entity
            && row["serial"] == a.serial,
        "Expected a witnessed event on the same actor"
    );
    match row["identity"].as_str() {
        Some("deadhead") => ensure!(
            a.kind == "CNecro_HauntingSkullEntity"
                && a.skull.is_some_and(|s| ev["state"] == s)
                && a.hp.is_some_and(|v| v > 0 && ev["hp"] == v),
            "Skull state or health changed"
        ),
        Some("orb_closed" | "orb_window") => {
            let l: Launch = serde_json::from_value(ev["launch"].clone())?;
            let actual = launches.get(&l.key()).context("Missing launch")?;
            ensure!(
                actual.consistent(a)
                    && l.consistent(a)
                    && l.first_net == actual.first_net
                    && l.last_net == actual.last_net
                    && actual.stage(f.net, now) == Some(row["identity"] == "orb_closed"),
                "Orb launch or timing changed"
            );
        }
        _ => bail!("Supply verified Deadhead or orb studies only"),
    }
    Ok(())
}

fn describe(
    idx: &Index,
    data: &Value,
    launches: &BTreeMap<Key, Launch>,
    evidence: Option<&replay::evidence::Report>,
    pixel_dir: Option<&Path>,
) -> Result<Value> {
    let pose: [f64; 6] = serde_json::from_value(data["reported_pose"].clone())?;
    let row = &data["requested"];
    let f = idx
        .frames
        .iter()
        .find(|f| f.tick == data["reported_demo_tick"] && f.net == data["reported_engine_tick"])
        .context("Missing recorded tick")?;
    let a = f
        .actors
        .iter()
        .find(|a| row["target"] == a.entity && row["serial"] == a.serial)
        .context("Missing subject")?;
    validate(idx, f, a, row, launches)?;
    let xy = trace(idx, f, a, pose);
    ensure!(xy[0].is_some(), "Event center outside the captured image");
    let mut others = vec![];
    for b in &f.actors {
        if a.entity == b.entity
            || b.in_stream != Some(true)
            || (b.orb.is_none() && !(b.skull.is_some() && b.hp.is_some_and(|x| x > 0)))
        {
            continue;
        }
        let points = trace(idx, f, b, pose);
        if points.iter().any(Option::is_some) {
            let mut other = json!({"actor":b.entity,"serial":b.serial,"kind":b.kind,
                "skull_state":b.skull,"launch":b.orb.map(|l|l.0),"projected":points});
            if let Some(report) = evidence {
                other["lifetime"] = json!(report.for_actor(b));
            }
            others.push(other);
        }
    }
    let mut result = json!({"frame_sha256":data["png_hash"],"row":data["queue_row"],"pose":pose,
        "queue_sha256":data["clock_proof"]["queue_sha256"],"tick":f.tick,"engine":f.net,
        "identity":row["identity"], "actor":a.entity,"serial":a.serial,"event":row["event"],
        "projected":xy,"other_projections":others});
    if let Some(report) = evidence {
        result["lifetime"] = json!(report.for_actor(a));
    }
    if let Some(dir) = pixel_dir {
        ensure!(
            matches!(row["identity"].as_str(), Some("orb_closed" | "orb_window")),
            "Pixel study requires an orb capture"
        );
        let hash = data["png_hash"].as_str().context("Missing capture hash")?;
        result["orb_pixels"] = json!(pixels::measure(&dir.join("frame.png"), hash, &xy)?);
    }
    Ok(result)
}

pub fn run(home: &Path, a: Motion) -> Result<()> {
    ensure!(!a.out.exists(), "Use a new report path");
    later::check_offsets(&a.later)?;
    let registry = npc::Catalog::current(home)?;
    let src = &registry.source;
    let receipt = a.captures.join("receipt.json");
    let digest = install::sha(&receipt)?;
    let r: Value = read(&receipt)?;
    let count = r["shots"].as_array().context("Missing shots")?.len();
    ensure!(
        (1..=64).contains(&count),
        "Use 1 to 64 captures from one study"
    );
    let demo = install::sha(&a.replay)?;
    ensure!(r["demo_sha256"] == demo, "Different recording");
    let mut ticks = BTreeSet::new();
    let mut samples = BTreeMap::new();
    let mut hashes = BTreeSet::new();
    for entry in fs::read_dir(&a.captures)? {
        let entry = entry?;
        if !entry.file_type()?.is_dir() {
            continue;
        }
        let path = entry.path();
        let data = chain::pending(&path)?;
        let c = &data["clock_proof"];
        ensure!(
            c["requested"] == data["requested"]
                && c["requested"]["event"]["research_only"] == true
                && data["source"] == serde_json::to_value(src)?
                && data["demo_sha256"] == demo
                && data["match_id"] == r["match_id"],
            "Expected one verified event study from this build"
        );
        let tick: u32 = serde_json::from_value(data["reported_demo_tick"].clone())?;
        let key = c["row"].as_u64().context("Missing row")?;
        let follow = data["requested"]["identity"] == "orb_window";
        ensure!(
            tick >= 1920
                && hashes.insert(
                    data["source_hash"]
                        .as_str()
                        .context("Missing source")?
                        .to_owned()
                )
                && samples.insert(key, (path, data)).is_none()
                && samples.len() <= count,
            "Duplicate or invalid study row"
        );
        ticks.extend((tick - 4)..=tick);
        if follow {
            for delay in &a.later {
                ticks.insert(tick.checked_add(*delay).context("Future tick overflow")?);
            }
        }
    }
    ensure!(samples.len() == count, "Incomplete batch");
    let client = src.client;
    let tmp = tempfile::tempdir_in(home)?;
    let dir = tmp.path().join("ticks");
    let evidence = replay::build_index(
        &a.replay,
        &dir,
        ticks.into_iter().collect(),
        0,
        client,
        Some(registry),
        a.event_evidence,
    )?;
    let idx: Index = read(&dir.join("index.json"))?;
    ensure!(
        idx.demo == demo && r["match_id"] == idx.match_id,
        "Recording changed"
    );
    let ledger = dir.join("launches.json");
    let launches = read::<Vec<Launch>>(&ledger)?
        .into_iter()
        .map(|l| (l.key(), l))
        .collect();
    let mut rows = vec![];
    for (path, d) in samples.values() {
        ensure!(chain::pending(path)? == *d, "Capture changed");
        rows.push(describe(
            &idx,
            d,
            &launches,
            evidence.as_ref(),
            a.orb_pixels.then_some(path.as_path()),
        )?);
    }
    ensure!(install::sha(&receipt)? == digest, "Receipt changed");
    let mut out = json!({"receipt_sha256":digest,"match_id":idx.match_id,"demo_sha256":demo,
        "client":client,"launches_sha256":install::sha(&ledger)?,
        "research_only":true,"labels_produced":0,"dimensions":[2560,1440],
        "note":"Projected positions only. Occluded objects can appear. Null indicates no comparable point. No fixed latency is assumed.",
        "tick_offsets":[0,-1,-2,-3,-4],"frames":rows});
    if a.orb_pixels {
        out["orb_pixel_method"] = pixels::method();
    }
    if evidence.is_some() {
        out["event_evidence"] = json!({"note":replay::evidence::NOTE,
          "sha256":install::sha(&dir.join("event-evidence.json"))?});
    }
    if !a.later.is_empty() {
        later::append(home, &idx, &samples, &a.later, &mut out)?;
        ensure!(
            install::sha(&receipt)? == digest,
            "Receipt changed during follow-up"
        );
    }
    let parent = a
        .out
        .parent()
        .filter(|x| !x.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    fs::create_dir_all(parent)?;
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    serde_json::to_writer_pretty(file.as_file_mut(), &out)?;
    file.persist_noclobber(&a.out)?;
    println!("{count} capture traces. No labels.");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn skull() -> Actor {
        serde_json::from_value(
            json!({"kind":"CNecro_HauntingSkullEntity","entity":5,"serial":7,
            "pos":[96.,0.,0.],"in_stream":true,"skull":1,"hp":24}),
        )
        .unwrap()
    }
    #[test]
    fn fast_target_can_move_outside_its_own_width() {
        let p = [0.; 6];
        assert_eq!(pixel(p, [96., 0., 0.]), Some([1280., 720.]));
        assert_eq!(pixel(p, [96., -19., -1.]), Some([1470., 730.]));
        assert_eq!(pixel(p, [-1., 0., 0.]), None);
        assert_eq!(pixel(p, [96., 150., 0.]), None);
    }
    #[test]
    fn never_join_different_entities_states_or_pauses() {
        let mut idx = Index {
            play: Some(replay::play::Play {
                start: 2,
                end_exclusive: 9000,
                winner: 3,
            }),
            match_id: 1,
            client: 1,
            pickup_scan: true,
            demo: "demo".into(),
            pauses: BTreeMap::from([(1, (0, false))]),
            frames: (0..5)
                .map(|d| Frame {
                    tick: 3000 - d,
                    net: 3100 - d,
                    actors: vec![skull()],
                })
                .collect(),
        };
        let track = |i: &Index| trace(i, &i.frames[0], &i.frames[0].actors[0], [0.; 6]);
        assert!(track(&idx).iter().all(Option::is_some));
        idx.frames[1].actors[0].serial = 8;
        idx.frames[2].actors[0].skull = Some(0);
        idx.frames[3].actors[0].in_stream = Some(false);
        idx.frames[4].actors[0].hp = Some(0);
        assert!(track(&idx)[1..].iter().all(Option::is_none));
        for f in &mut idx.frames {
            f.actors[0] = skull();
        }
        idx.pauses.insert(3099, (0, true));
        idx.pauses.insert(3100, (1, false));
        assert!(track(&idx)[1..].iter().all(Option::is_none));
    }
    #[test]
    fn launch_identity_is_required_across_samples() {
        let mut v = skull();
        v.kind = "CItemXP".into();
        v.skull = None;
        v.orb = Some((11, 50., 50.65, 51.35, 7));
        let mut u: Actor = serde_json::from_value(serde_json::to_value(&v).unwrap()).unwrap();
        assert!(same(&v, &u));
        u.orb.as_mut().unwrap().0 += 1;
        assert!(!same(&v, &u));
    }
}
