//! Camera tracks are ordered by replay tick. A chunk keeps one subject and one clock interval.
use super::{
    Document,
    plan::{Shot, Subject},
};
use crate::replay::play::Play;
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::File,
    io::{BufRead, BufReader},
    path::Path,
};

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
pub(super) struct Header {
    pub schema: u32,
    #[serde(rename = "match")]
    pub mid: u32,
    pub client: u32,
    pub recording: String,
    pub play: Play,
    pub stride: u32,
    pub offset: u32,
    pub tick_rate: u32,
}
impl Header {
    pub fn check(&self) -> Result<()> {
        ensure!(
            self.schema == 1
                && self.tick_rate == 64
                && self.mid > 0
                && self.client > 0
                && self.recording.len() == 64
                && self
                    .recording
                    .bytes()
                    .all(|c| c.is_ascii_digit() || matches!(c, b'a'..=b'f'))
                && self.play.contains(self.play.start)
                && self.offset < self.stride,
            "Invalid hero track header"
        );
        Ok(())
    }
    fn check_tick(&self, previous: u32, tick: u32, engine: u32) -> Result<()> {
        ensure!(
            tick >= 9
                && tick > previous
                && self.play.contains(tick)
                && tick % self.stride == self.offset
                && engine >= tick,
            "Invalid hero track tick {tick}"
        );
        Ok(())
    }
}
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq)]
pub(super) struct Hero {
    pub entity: u16,
    pub serial: u32,
    pub hero: u32,
    pub team: u8,
    pub origin: [f64; 3],
    pub eye: [f64; 2],
}
impl Hero {
    fn check(&self) -> Result<()> {
        ensure!(
            (1..16384).contains(&self.entity)
                && self.serial < 131072
                && self.hero > 0
                && matches!(self.team, 2 | 3)
                && self.origin.iter().all(|v| v.abs() <= 65536.)
                && self.eye.iter().all(|v| v.abs() <= 360.),
            "Invalid tracked subject"
        );
        Ok(())
    }
    fn same(&self, next: &Hero) -> bool {
        (self.entity, self.serial, self.hero, self.team)
            == (next.entity, next.serial, next.hero, next.team)
    }
}
#[derive(Deserialize)]
struct Row {
    tick: u32,
    engine_tick: u32,
    heroes: Vec<Hero>,
}
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq)]
pub(super) struct Event {
    pub tick: u32,
    pub engine_tick: u32,
    #[serde(flatten)]
    pub subject: Hero,
}
impl Event {
    pub fn shot(&self, h: &Header, build: u64) -> Shot {
        let a = self.subject;
        let subject = Subject {
            entity: a.entity,
            serial: a.serial,
            origin: a.origin,
            event: None,
        };
        Shot {
            match_id: Some(h.mid),
            view: None,
            tick: self.tick,
            engine_tick: self.engine_tick,
            pose: [
                a.origin[0],
                a.origin[1],
                a.origin[2],
                a.eye[0],
                a.eye[1],
                0.,
            ],
            hero: subject.clone(),
            unit: subject,
            original: h.recording.clone(),
            recording: h.recording.clone(),
            version: h.client,
            build,
        }
    }
}
pub(super) fn check_chunk(h: &Header, events: &[Event]) -> Result<()> {
    h.check()?;
    ensure!(
        (1..=32).contains(&events.len()),
        "Expected 1 to 32 observations"
    );
    let mut previous = 0;
    for event in events {
        event.subject.check()?;
        h.check_tick(previous, event.tick, event.engine_tick)?;
        ensure!(
            events[0].subject.same(&event.subject)
                && (previous == 0 || event.tick - previous <= 128)
                && event.engine_tick - event.tick == events[0].engine_tick - events[0].tick,
            "Follow target or interval changed"
        );
        previous = event.tick;
    }
    Ok(())
}
pub(super) struct Track {
    pub header: Header,
    rows: BufReader<File>,
}
fn decode<T: serde::de::DeserializeOwned>(bytes: &[u8]) -> Result<T> {
    Ok(serde_json::from_value(
        serde_json::from_slice::<Document>(bytes)?.0,
    )?)
}
impl Track {
    pub fn open(path: &Path) -> Result<Self> {
        let mut rows = BufReader::new(File::open(path)?);
        let mut line = Vec::new();
        rows.read_until(b'\n', &mut line)?;
        let header: Header = decode(&line)?;
        header.check()?;
        Ok(Self { header, rows })
    }
    pub fn visit(mut self, mut consume: impl FnMut(Event) -> Result<()>) -> Result<()> {
        let mut line = Vec::new();
        let mut previous = 0;
        loop {
            line.clear();
            if self.rows.read_until(b'\n', &mut line)? == 0 {
                break;
            }
            let row: Row =
                decode(&line).with_context(|| format!("Invalid row after tick {previous}"))?;
            self.header
                .check_tick(previous, row.tick, row.engine_tick)?;
            ensure!(
                (1..=12).contains(&row.heroes.len()),
                "Expected 1 to 12 heroes"
            );
            let mut ids = BTreeSet::new();
            for a in row.heroes {
                a.check()?;
                ensure!(
                    ids.insert(a.entity),
                    "Duplicate subject on tick {}",
                    row.tick
                );
                consume(Event {
                    tick: row.tick,
                    engine_tick: row.engine_tick,
                    subject: a,
                })?;
            }
            previous = row.tick;
        }
        ensure!(previous > 0, "Empty track");
        Ok(())
    }
}
#[derive(clap::Args, Serialize, Deserialize, Debug, Clone, PartialEq)]
pub(super) struct Sampling {
    /// Camera interval in replay ticks. Use 1 for every eligible tick.
    #[arg(long, default_value_t = 64)]
    pub every: u32,
    #[arg(long, default_value_t = 0)]
    pub offset: u32,
    #[arg(long, default_value_t = 0)]
    pub start: u32,
    /// Exclusive end tick.
    #[arg(long,default_value_t=1u64<<32)]
    pub stop: u64,
    /// Hero IDs. Leave empty to include all heroes.
    #[arg(long,num_args=1..)]
    #[serde(default)]
    pub heroes: Vec<u32>,
    #[arg(long)]
    pub limit: Option<u32>,
    /// Maximum number of views per isolated worker.
    #[arg(long, default_value_t = 8)]
    pub chunk: usize,
}
impl Sampling {
    pub fn check(&self, h: &Header) -> Result<()> {
        ensure!(
            self.offset < self.every
                && (u64::from(self.start) + 1..=1 << 32).contains(&self.stop)
                && self.limit != Some(0)
                && (1..=32).contains(&self.chunk)
                && !self.heroes.contains(&0)
                && self.heroes.iter().collect::<BTreeSet<_>>().len() == self.heroes.len(),
            "Invalid sampling range, hero list or interval"
        );
        ensure!(
            self.every.is_multiple_of(h.stride) && self.offset % h.stride == h.offset,
            "Requested ticks are missing. Use a stride-one track."
        );
        Ok(())
    }
    pub fn batches(
        &self,
        track: Track,
        mut accept: impl FnMut(&[Event]) -> Result<()>,
    ) -> Result<()> {
        self.check(&track.header)?;
        let mut order = Vec::new();
        let mut pending = BTreeMap::<u16, Vec<Event>>::new();
        let mut count = 0u64;
        track.visit(|e| {
            if e.tick < self.start
                || u64::from(e.tick) >= self.stop
                || e.tick % self.every != self.offset
                || self.limit.is_some_and(|n| count >= u64::from(n))
                || (!self.heroes.is_empty() && !self.heroes.contains(&e.subject.hero))
            {
                return Ok(());
            }
            count += 1;
            let batch = pending.entry(e.subject.entity).or_insert_with(|| {
                order.push(e.subject.entity);
                Vec::new()
            });
            if let Some(previous) = batch.last()
                && (batch.len() >= self.chunk
                    || self.every > 128
                    || !previous.subject.same(&e.subject)
                    || previous.tick.checked_add(self.every) != Some(e.tick)
                    || previous.engine_tick.checked_add(self.every) != Some(e.engine_tick))
            {
                accept(batch)?;
                batch.clear();
            }
            batch.push(e);
            Ok(())
        })?;
        for key in order {
            accept(&pending[&key])?;
        }
        ensure!(count > 0, "No eligible frames");
        Ok(())
    }
}
#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use serde_json::json;
    use std::{fs::File, io::Write};
    pub(in crate::offline) fn write_sample(
        path: &Path,
        mid: u32,
        ticks: &[(u32, u32, u32)],
    ) -> Result<()> {
        let mut f = File::create_new(path)?;
        writeln!(
            f,
            "{}",
            json!({"schema":1,"match":mid,"client":6965,"play":{"start":2,"end_exclusive":10000,"winner":2},"recording":"a".repeat(64),"stride":2,"offset":0,"tick_rate":64})
        )?;
        for &(tick, engine_tick, serial) in ticks {
            writeln!(
                f,
                "{}",
                json!({"tick":tick,"engine_tick":engine_tick,"heroes":[{"entity":77,"serial":serial,"team":2,"hero":52,"origin":[511.0,-0.01,0.0],"eye":[356.0,30.0]}]})
            )?;
        }
        Ok(())
    }
    fn settings() -> Sampling {
        Sampling {
            every: 64,
            offset: 0,
            start: 0,
            stop: 1 << 32,
            heroes: vec![],
            limit: None,
            chunk: 8,
        }
    }
    #[test]
    fn new_spawns_skipped_ticks_and_changed_clocks_open_new_chunks() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("track.jsonl");
        write_sample(
            &path,
            1,
            &[
                (64, 1200, 1),
                (128, 1264, 1),
                (192, 1328, 2),
                (320, 1456, 2),
                (384, 1540, 2),
            ],
        )?;
        let mut chunks = Vec::new();
        let track = Track::open(&path)?;
        let h = track.header.clone();
        settings().batches(track, |events| {
            check_chunk(&h, events)?;
            chunks.push(events.iter().map(|e| e.tick).collect::<Vec<_>>());
            Ok(())
        })?;
        assert_eq!(chunks, vec![vec![64, 128], vec![192], vec![320], vec![384]]);
        let mut only = settings();
        only.start = 100;
        only.stop = 193;
        only.limit = Some(1);
        let mut found = Vec::new();
        only.batches(Track::open(&path)?, |batch| {
            found.extend(batch.iter().map(|e| e.tick));
            Ok(())
        })?;
        assert_eq!(found, vec![128]);
        Ok(())
    }
    #[test]
    fn missing_grid_points_and_repeated_ticks_are_refused() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("bad.jsonl");
        write_sample(&path, 2, &[(64, 128, 1), (64, 128, 2)])?;
        let h = Track::open(&path)?.header;
        let mut bad = settings();
        bad.offset = 1;
        assert!(bad.check(&h).is_err());
        bad.offset = 0;
        bad.heroes = vec![52, 52];
        assert!(bad.check(&h).is_err());
        assert!(settings().batches(Track::open(&path)?, |_| Ok(())).is_err());
        Ok(())
    }
}
