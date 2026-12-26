use super::{Recording, flag, integer, origin, play::Rules, uint};
use anyhow::{Context as _, Result, ensure};
use serde::Serialize;
use source2_demo::prelude::*;
use std::{
    collections::BTreeMap,
    fs::File,
    io::{BufReader, BufWriter, Write},
    num::NonZeroU32,
    path::Path,
};

#[derive(Serialize)]
struct Hero {
    entity: u32,
    serial: u32,
    hero: u32,
    team: u8,
    origin: [f32; 3],
    eye: [f32; 2],
}

impl Hero {
    fn read(x: &Entity) -> Option<Self> {
        if x.left_stream()
            || x.class().name() != "CCitadelPlayerPawn"
            || integer(x, "m_iHealth")? <= 0
        {
            return None;
        }
        let hero = uint(x, "m_CCitadelHeroComponent.m_spawnedHero.m_nHeroID")?;
        let FieldValue::Unsigned8(team) = x.get_property("m_iTeamNum").ok()? else {
            return None;
        };
        let FieldValue::Vector3D(v) = x.get_property("m_angEyeAngles").ok()? else {
            return None;
        };
        let origin = origin(x)?;
        let eye = [v[0], v[1]];
        (hero > 0 && matches!(*team, 2 | 3) && eye.iter().chain(&origin).all(|n| n.is_finite()))
            .then(|| Self {
                entity: x.index(),
                serial: x.serial(),
                hero,
                team: *team,
                origin,
                eye,
            })
    }
}

#[derive(Serialize)]
struct Frame {
    tick: u32,
    engine_tick: u32,
    heroes: Vec<Hero>,
}

#[derive(Default)]
struct Tracks {
    stride: u32,
    offset: u32,
    paused: Option<bool>,
    previous: Option<(u32, u32)>,
    streak: BTreeMap<(u32, u32, u32, u8), u32>,
    frames: Vec<Frame>,
}

impl Tracks {
    fn record(&mut self, tick: u32, engine_tick: u32, heroes: impl Iterator<Item = Hero>) {
        if self.paused != Some(false)
            || self.previous != tick.checked_sub(1).zip(engine_tick.checked_sub(1))
        {
            self.streak.clear();
        }
        self.previous = Some((tick, engine_tick));
        if self.paused != Some(false) {
            return;
        }
        let mut next = BTreeMap::new();
        let sample = tick % self.stride == self.offset;
        let mut frame = Frame {
            tick,
            engine_tick,
            heroes: Vec::new(),
        };
        for hero in heroes {
            let key = (hero.entity, hero.serial, hero.hero, hero.team);
            let first = *self.streak.get(&key).unwrap_or(&tick);
            next.insert(key, first);
            // The observer selects the pawn eight ticks before the first output.
            if sample && tick - first >= 8 {
                frame.heroes.push(hero)
            }
        }
        self.streak = next;
        if sample && !frame.heroes.is_empty() {
            frame.heroes.sort_by_key(|h| h.entity);
            self.frames.push(frame);
        }
    }
}

impl Observer for Tracks {
    fn interests(&self) -> Interests {
        Interests::ENTITY_STATE | Interests::ENTITY_EVENTS | Interests::TICK_END
    }
    fn on_entity(&mut self, _: &Context, event: EntityEvents, x: &Entity) -> ObserverResult {
        if x.class().name() == "CCitadelGameRulesProxy" {
            self.paused = if matches!(event, EntityEvents::Deleted) {
                None
            } else {
                flag(x, "m_pGameRules.m_bGamePaused")
            };
        }
        Ok(())
    }
    fn on_tick_end(&mut self, c: &Context) -> ObserverResult {
        if c.tick() != u32::MAX {
            self.record(
                c.tick(),
                c.net_tick(),
                c.entities().iter().filter_map(Hero::read),
            );
        }
        Ok(())
    }
}

pub(crate) fn practice_aim(folder: &Path, dest: &Path) -> Result<()> {
    let path = folder.join("practice.dem");
    let receipt: serde_json::Value = crate::read(&folder.join("match.json"))?;
    let digest = crate::install::sha(&path)?;
    ensure!(
        receipt["source"] == "valve_local_practice"
            && receipt["map"] == "dl_midtown"
            && receipt["tick_rate"] == 64
            && receipt["replay_sha256"] == digest
            && path.metadata()?.len() < 1 << 29,
        "Expected an intact local practice recording"
    );
    let mut parser = Parser::from_reader(BufReader::new(File::open(&path)?))?;
    let tracks = parser.add_observer(Tracks {
        stride: 16,
        offset: 8,
        ..Tracks::default()
    });
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| parser.run_to_end()))
        .map_err(|_| anyhow::anyhow!("Unrecognized practice encoding"))??;
    let data = tracks.borrow();
    ensure!(
        !data.frames.is_empty() && crate::install::sha(&path)? == digest,
        "Missing practice observations or changed recording"
    );
    crate::write(
        dest,
        &serde_json::json!({"recording":digest, "frames":data.frames}),
    )
}

pub(crate) fn write(
    home: &Path,
    mid: u32,
    out: &Path,
    stride: NonZeroU32,
    offset: u32,
) -> Result<()> {
    ensure!(offset < stride.get(), "Offset must be smaller than stride");
    ensure!(!out.try_exists()?, "Choose a new track file");
    let dir = out
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let recording = Recording::for_analysis(home, mid)?;
    let client = recording.client();
    let mut parser = Parser::from_reader(BufReader::new(File::open(&recording.path)?))?;
    let rules = parser.register_observer::<Rules>();
    let tracks = parser.add_observer(Tracks {
        stride: stride.get(),
        offset,
        ..Tracks::default()
    });
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| parser.run_to_end()))
        .map_err(|_| anyhow::anyhow!("Unrecognized replay encoding"))??;
    ensure!(
        parser.context().game_build() == client,
        "Unexpected recording client"
    );
    let info = parser.replay_info();
    let rate = info.playback_ticks.context("Missing tick count")? as f32
        / info.playback_time.context("Missing duration")?;
    ensure!((rate - 64.).abs() < 0.1, "Unsupported tick rate");
    let play = rules.borrow().finish(mid)?;
    let frames = tracks.borrow();
    let mut file = tempfile::NamedTempFile::new_in(dir)?;
    let mut sink = BufWriter::new(&mut file);
    let mut count = 0usize;
    let mut samples = 0usize;
    let mut last = None;
    writeln!(
        sink,
        "{}",
        serde_json::json!({"schema":1,"match":mid,"client":client,"recording":recording.digest(),"play":play,"stride":stride,"offset":offset,"tick_rate":64})
    )?;
    for f in frames
        .frames
        .iter()
        .filter(|f| play.contains(f.tick) && f.tick >= 9)
    {
        ensure!(
            last.is_none_or(|t| t < f.tick) && f.engine_tick >= f.tick && f.heroes.len() <= 12,
            "Unexpected roster or tick sequence"
        );
        last = Some(f.tick);
        serde_json::to_writer(&mut sink, f)?;
        writeln!(sink)?;
        count += 1;
        samples += f.heroes.len();
    }
    ensure!(count > 0, "No active hero samples");
    sink.flush()?;
    drop(sink);
    recording.check()?;
    file.persist_noclobber(out)?;
    println!("Match {mid}, {count} ticks, {samples} hero samples. Recorded aim only.");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn track_skips_pauses_deaths_and_reused_pawns() {
        let mut t = Tracks {
            stride: 3,
            offset: 2,
            ..Tracks::default()
        };
        for tick in 1..=51 {
            t.paused = Some(tick == 12);
            let h = Hero {
                entity: 76,
                serial: if tick < 35 { 1 } else { 2 },
                hero: 52,
                team: 2,
                origin: [1.; 3],
                eye: [0., 90.],
            };
            t.record(tick, 100 + tick, (tick != 24).then_some(h).into_iter());
        }
        let frames = t
            .frames
            .into_iter()
            .map(|f| (f.tick, f.heroes[0].serial))
            .collect::<Vec<_>>();
        assert_eq!(frames, [(11, 1), (23, 1), (44, 2), (47, 2), (50, 2)]);
    }
}
