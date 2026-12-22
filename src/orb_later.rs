//! Same-camera checks later in the recorded attackable interval.
//! These are scene candidates only, just like the original pair.
use super::*;

pub(super) fn check_offsets(delays: &[u32]) -> Result<()> {
    ensure!(
        delays.len() <= 4
            && delays.iter().all(|d| (1..=128).contains(d))
            && delays.windows(2).all(|p| p[0] < p[1]),
        "Use up to four increasing offsets from 1 to 128 ticks"
    );
    Ok(())
}

fn future<'a>(
    idx: &'a Index,
    l: &Launch,
    post: &Candidate,
    delay: u32,
) -> Result<(&'a Frame, &'a Actor, f64)> {
    let target = post.tick.checked_add(delay).context("Tick overflow")?;
    let net = post.engine.checked_add(delay).context("Clock overflow")?;
    let start = post.tick.checked_sub(275).context("No pre-roll")?;
    let first = post.engine.checked_sub(275).context("No engine pre-roll")?;
    let last = net.checked_add(3).context("Tail overflow")?;
    let play = idx.active()?;
    ensure!(
        play.contains(start)
            && play.contains(target.checked_add(3).context("Tail overflow")?)
            && target <= 4_000_000,
        "Outside active play"
    );
    ensure!(
        idx.pauses.range(first..=last).next().is_none(),
        "Pause or clock discontinuity"
    );
    let frame = idx
        .frames
        .iter()
        .find(|f| f.tick == target && f.net == net)
        .context("Missing future tick or mismatched clock")?;
    let now = idx.seconds(frame).context("No future game clock")?;
    ensure!(
        l.stage(net, now) == Some(false),
        "Outside the supported attackable window"
    );
    let x = frame
        .actors
        .iter()
        .find(|v| l.consistent(v))
        .context("Launch missing or changed")?;
    Ok((frame, x, now))
}

fn sample(map: &Map, idx: &Index, d: &Value, delay: u32) -> Result<Record> {
    let request = &d["requested"];
    let post: Candidate = serde_json::from_value(request.clone())?;
    let l: Launch = serde_json::from_value(request["event"]["launch"].clone())?;
    let (frame, x, now) = future(idx, &l, &post, delay)?;
    let view = fly_view(post.position, post.angles);
    let (mut shot, count) = fixed_shot(map, frame, x, &view, "orb_window", true)?;
    ensure!(
        !scout::near_wall(map, &shot) && map.trace(Vec3::from(x.pos), view.eye).wall.is_none(),
        "Camera or reverse ray blocked"
    );
    shot.pre_roll = clocks(&l, frame).context("Insufficient pre-roll")?;
    Ok(Record {
        shot,
        other_candidates: count,
        event: json!({"clock_seconds":now,"launch":l,
      "research_only":true,"reference_tick":post.tick,"reference_row":d["queue_row"],
      "reference_hash":d["png_hash"],"ticks_later":delay,
      "pickup_candidates":pickup_hints(map,post.position,post.angles,x.entity,frame)}),
    })
}

pub(super) fn append(
    home: &Path,
    idx: &Index,
    samples: &BTreeMap<u64, (PathBuf, Value)>,
    delays: &[u32],
    out: &mut Value,
) -> Result<()> {
    ensure!(idx.pickup_scan, "Missing pickup scan");
    let source = install::identity()?.1;
    let active = install::active(home, &source)?;
    let map = Map::open(&active)?;
    let mut rows = Vec::new();
    let mut held = Vec::new();
    let mut seen = BTreeSet::new();
    for (row, (_, d)) in samples {
        ensure!(
            d["source"] == serde_json::to_value(&source)?,
            "Build changed"
        );
        if d["requested"]["identity"] != "orb_window" {
            continue;
        }
        for &delay in delays {
            match sample(&map, idx, d, delay) {
                Ok(r) if seen.insert((r.shot.tick, r.shot.target, r.shot.serial)) => rows.push(r),
                Ok(_) => held.push(
                    json!({"reference_row":row,"ticks_later":delay,"reason":"Repeated target"}),
                ),
                Err(err) => held.push(
                    json!({"reference_row":row,"ticks_later":delay,"reason":err.to_string()}),
                ),
            }
        }
    }
    ensure!(
        !rows.is_empty() || !held.is_empty(),
        "No verified in-window capture"
    );
    rows.sort_by_key(|r| (r.shot.tick, r.shot.target));
    ensure!(
        install::identity()?.1 == source,
        "Source changed during follow-up"
    );
    out["source"] = json!(source);
    out["demo"] = json!(idx.demo);
    out["status"] = json!("event_study_only");
    out["pickup_scan"] = json!(true);
    out["later_ticks"] = json!(delays);
    out["held"] = json!(held);
    out["rows"] = json!(rows);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_small_ordered_offsets() {
        for d in [
            vec![0],
            vec![129],
            vec![4, 4],
            vec![8, 2],
            vec![1, 2, 3, 4, 5],
        ] {
            assert!(check_offsets(&d).is_err());
        }
        check_offsets(&[1, 8, 64, 128]).unwrap();
    }
    #[test]
    fn no_follow_up_outside_same_uninterrupted_launch() {
        let l = Launch {
            entity: 17,
            serial: 4,
            launch: 2,
            start: 35.,
            open: 35.65,
            close: 36.35,
            subclass: 7,
            first_net: 2240,
            last_net: 2340,
        };
        let post: Candidate = serde_json::from_value(json!({"tick":2200,"engine":2300,
            "target":17,"serial":4,"identity":"orb_window","mode":"fly","position":[1.,0.,0.],
            "angles":[1.,2.],"clip":false,"clear":15,"foreground":0,"mask":0,"front":false,
            "back":false,"center":[0.5,0.5],"command":"","pre_roll":2072}))
        .unwrap();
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
            frames: [12, 24]
                .into_iter()
                .map(|delay| Frame {
                    tick: 2200 + delay,
                    net: 2300 + delay,
                    actors: vec![
                        serde_json::from_value(json!({"kind":"CItemXP","entity":17,"serial":4,
                "in_stream":true,"pos":[150.,0.,0.],"orb":[2,35.,35.65,36.35,7]}))
                        .unwrap(),
                    ],
                })
                .collect(),
        };
        assert!(future(&idx, &l, &post, 12).is_ok());
        assert!(future(&idx, &l, &post, 24).is_err());
        idx.pauses.insert(2280, (0, true));
        assert!(future(&idx, &l, &post, 12).is_err());
        idx.pauses.remove(&2280);
        idx.frames[0].actors[0].orb.as_mut().unwrap().0 += 1;
        assert!(future(&idx, &l, &post, 12).is_err());
        idx.frames[0].actors[0].orb.as_mut().unwrap().0 -= 1;
        idx.frames[0].net += 1;
        assert!(future(&idx, &l, &post, 12).is_err());
        idx.frames[0].net -= 1;
        idx.play.as_mut().unwrap().end_exclusive = 2215;
        assert!(future(&idx, &l, &post, 12).is_err());
    }
}
