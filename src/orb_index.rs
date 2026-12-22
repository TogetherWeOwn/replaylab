//! Pick pairs from the launch ledger, independently of the stride used for the map.
//! Reparse the original file and check stream membership on both sides.
use super::*;

#[derive(clap::Args)]
pub struct OrbIndex {
    /// NPC index from this recording, including launches.json.
    pub index: PathBuf,
    pub replay: PathBuf,
    /// New NPC index and timing report. No camera movement or labels.
    pub out: PathBuf,
    /// Maximum launch pairs, before checking the actual stream.
    #[arg(long, default_value_t = 48)]
    pub limit: usize,
    #[arg(long)]
    pub subclass: Option<u32>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize)]
struct Pair {
    key: Key,
    subclass: u32,
    before: u32,
    during: u32,
}

fn offset(idx: &Index) -> Result<u32> {
    let first = idx.frames.first().context("No replay clock samples")?;
    let shift = first
        .net
        .checked_sub(first.tick)
        .context("Unsupported replay clock")?;
    ensure!(
        idx.frames
            .iter()
            .all(|f| f.net.checked_sub(f.tick) == Some(shift)),
        "Changing demo to engine clock offset"
    );
    Ok(shift)
}

fn plan(idx: &Index, shift: u32, l: &Launch) -> Option<Pair> {
    let play = idx.play?;
    let (&from, &(paused, frozen)) = idx.pauses.range(..=l.first_net).next_back()?;
    let paused = u32::try_from(paused).ok()?;
    if frozen || !(0. < l.start && l.start < l.open && l.open < l.close) || !l.close.is_finite() {
        return None;
    }
    let first = l.first_net.checked_sub(paused)?;
    if !(0..=1).contains(&(i64::from(first) - (f64::from(l.start) * 64.).round() as i64)) {
        return None;
    }
    // Aim 12 ticks either side of open. Short windows and early despawns
    // can move the second sample earlier, but never inside the guard band.
    let open = (f64::from(l.open) * 64.).round() as u32;
    let before = open.checked_sub(12)?.checked_add(paused)?;
    let during = open
        .checked_add(12)?
        .checked_add(paused)?
        .min(l.last_net.checked_sub(4)?)
        .min(
            ((f64::from(l.close) * 64.).floor() as u32)
                .checked_sub(6)?
                .checked_add(paused)?,
        );
    let lead = before.checked_sub(275)?;
    let tail = during.checked_add(3)?;
    if lead < from
        || before >= during
        || idx
            .pauses
            .range(lead.saturating_add(1)..=tail)
            .next()
            .is_some()
        || !play.contains(lead.checked_sub(shift)?)
        || !play.contains(tail.checked_sub(shift)?)
    {
        return None;
    }
    let tick = |net: u32, closed| {
        let f = Frame {
            tick: net.checked_sub(shift)?,
            net,
            actors: vec![],
        };
        if f.tick < 1920 || l.stage(net, idx.seconds(&f)?)? != closed {
            return None;
        }
        clocks(l, &f)?;
        Some(f.tick)
    };
    Some(Pair {
        key: l.key(),
        subclass: l.subclass,
        before: tick(before, true)?,
        during: tick(during, false)?,
    })
}

// Mix times within a subclass, then rotate between subclasses. Hundreds
// of synchronized launches at one tick should not crowd out rarer ones.
fn choose(pairs: Vec<Pair>, limit: usize) -> Vec<Pair> {
    let mut groups = BTreeMap::<u32, Vec<Pair>>::new();
    for p in pairs {
        groups.entry(p.subclass).or_default().push(p);
    }
    for g in groups.values_mut() {
        g.sort_by_key(|p| (p.during.wrapping_mul(2654435761) ^ p.key.0, p.during, p.key));
    }
    let mut picked = Vec::<Pair>::new();
    while picked.len() < limit {
        let start = picked.len();
        for group in groups.values_mut() {
            while let Some(p) = group.pop() {
                if picked.iter().all(|q| p.during.abs_diff(q.during) >= 128) {
                    picked.push(p);
                    break;
                }
            }
            if picked.len() == limit {
                break;
            }
        }
        if picked.len() == start {
            break;
        }
    }
    picked.sort_by_key(|p| p.before);
    picked
}

fn confirmed(idx: &Index, l: &Launch, p: Pair) -> bool {
    [(p.before, true), (p.during, false)]
        .into_iter()
        .all(|(tick, closed)| {
            idx.frames.iter().find(|f| f.tick == tick).is_some_and(|f| {
                idx.seconds(f).and_then(|now| l.stage(f.net, now)) == Some(closed)
                    && f.actors.iter().any(|a| l.consistent(a))
            })
        })
}

pub fn run(home: &Path, a: OrbIndex) -> Result<()> {
    ensure!(
        !a.out.exists() && (1..=128).contains(&a.limit),
        "Choose a new directory and 1 to 128 pairs"
    );
    let index = a.index.join("index.json");
    let ledger = a.index.join("launches.json");
    let snap = install::sha(&index)?;
    let digest = install::sha(&ledger)?;
    let idx: Index = read(&index)?;
    let registry = npc::Catalog::current(home)?;
    registry.verify(&idx, &a.index.join("npcs.json"))?;
    let play = idx.active()?;
    ensure!(
        idx.pickup_scan && install::sha(&a.replay)? == idx.demo,
        "Provide the same recording and an NPC index with pickup support"
    );
    let shift = offset(&idx)?;
    let mut ledger_by_key = BTreeMap::new();
    let mut possible = Vec::new();
    for l in read::<Vec<Launch>>(&ledger)? {
        if a.subclass.is_none_or(|k| k == l.subclass)
            && let Some(p) = plan(&idx, shift, &l)
        {
            possible.push(p);
        }
        ensure!(
            ledger_by_key.insert(l.key(), l).is_none(),
            "Duplicate launch"
        );
    }
    let eligible = possible.len();
    let chosen = choose(possible, a.limit);
    ensure!(
        !chosen.is_empty(),
        "No witnessed pair inside uninterrupted active play"
    );
    let ticks = chosen.iter().flat_map(|p| [p.before, p.during]).collect();
    let parent = a
        .out
        .parent()
        .filter(|x| !x.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    fs::create_dir_all(parent)?;
    let staging = tempfile::tempdir_in(parent)?;
    let dir = staging.path().join("study");
    replay::run_with_units(&a.replay, &dir, ticks, 0, idx.client, Some(registry))?;
    let fresh: Index = read(&dir.join("index.json"))?;
    ensure!(
        fresh.match_id == idx.match_id
            && fresh.demo == idx.demo
            && fresh.active()? == play
            && fresh.pauses == idx.pauses
            && offset(&fresh)? == shift
            && fresh.frames.len() == chosen.len() * 2
            && install::sha(&dir.join("launches.json"))? == digest
            && install::sha(&index)? == snap
            && install::sha(&ledger)? == digest,
        "Replay, launch ledger or clocks changed"
    );
    let (observed, held): (Vec<_>, Vec<_>) = chosen
        .into_iter()
        .partition(|p| confirmed(&fresh, &ledger_by_key[&p.key], *p));
    write(
        &dir.join("orb-study.json"),
        &json!({
            "match_id":idx.match_id, "demo":idx.demo, "client":idx.client,
            "parent_index_sha256":snap, "index_sha256":install::sha(&dir.join("index.json"))?,
            "launches_sha256":digest,"offset":shift, "subclass":a.subclass,"limit":a.limit,
            "eligible":eligible,"observed":observed,"held":held,"labels_produced":0,"research_only":true
        }),
    )?;
    ensure!(!a.out.exists(), "Destination appeared during re-indexing");
    fs::rename(&dir, &a.out)?;
    println!(
        "{} witnessed pairs, {} held, {eligible} eligible launches. No labels.",
        observed.len(),
        held.len()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::replay::play::Play;
    fn fixture() -> (Index, Launch) {
        let idx = Index {
            play: Some(Play {
                start: 2,
                end_exclusive: 13000,
                winner: 2,
            }),
            match_id: 1,
            demo: "x".into(),
            client: 1,
            pickup_scan: true,
            pauses: BTreeMap::from([(101, (0, false)), (5000, (0, true)), (6500, (1500, false))]),
            frames: vec![
                Frame {
                    tick: 640,
                    net: 740,
                    actors: vec![],
                },
                Frame {
                    tick: 8960,
                    net: 9060,
                    actors: vec![],
                },
            ],
        };
        let l = Launch {
            entity: 17,
            serial: 3,
            launch: 1,
            subclass: 5,
            first_net: 7900,
            last_net: 7987,
            start: 100.,
            open: 100.65,
            close: 101.35,
        };
        (idx, l)
    }
    #[test]
    fn use_launch_clocks_when_stride_misses_both_stages() -> Result<()> {
        let (mut index, mut l) = fixture();
        let delta = offset(&index)?;
        let p = plan(&index, delta, &l).unwrap();
        assert_eq!((p.before, p.during), (7830, 7854));
        assert!(!confirmed(&index, &l, p));
        l.close = 100.95;
        l.last_net = 7954;
        let short = plan(&index, delta, &l).unwrap();
        assert_eq!(short.during, 7850);
        l.last_net = 7946;
        assert!(plan(&index, delta, &l).is_none());
        index.frames[1].net += 1;
        assert!(offset(&index).is_err());
        Ok(())
    }

    #[test]
    fn interrupted_pair_or_incomplete_preroll_is_excluded() {
        let (mut index, l) = fixture();
        for t in [7600, 7700, 7912, 7945, 7957] {
            index.pauses.insert(t, (1500, true));
            assert!(plan(&index, 100, &l).is_none());
            index.pauses.remove(&t);
        }
        index.pauses.insert(7660, (1500, false));
        assert!(plan(&index, 100, &l).is_none());
        index.pauses.remove(&7660);
        index.play.as_mut().unwrap().end_exclusive = 7857;
        assert!(plan(&index, 100, &l).is_none());
        index.play = None;
        assert!(plan(&index, 100, &l).is_none());
    }
    #[test]
    fn synchronized_waves_share_a_slot_and_rare_subclasses_get_a_turn() {
        let make = |k, t| Pair {
            key: (t, 1, 1),
            subclass: k,
            before: t - 24,
            during: t,
        };
        let mut a = vec![
            make(10, 3000),
            make(10, 3001),
            make(10, 4000),
            make(99, 8000),
        ];
        let r = choose(a.clone(), 2);
        assert_eq!(r.len(), 2);
        assert_eq!(r[1].subclass, 99);
        a.reverse();
        assert_eq!(r, choose(a.clone(), 2));
        assert_eq!(choose(a, 128).len(), 3);
    }
}
