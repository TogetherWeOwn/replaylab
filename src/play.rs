// The replay continues after victory. Keep raw samples for research, but
// select camera targets only during the observed match in demo ticks.
// Pause counters and the engine clock are independent of these boundaries.
use super::{Recording, appearance::History, integer, rear_camps::Positions, uint};
use anyhow::{Context as _, Result, ensure};
use serde::{Deserialize, Serialize};
use source2_demo::prelude::*;
use std::{fs::File, io::BufReader, path::Path};

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Play {
    pub start: u32,
    pub end_exclusive: u32,
    pub winner: i32,
}
impl Play {
    pub fn contains(self, tick: u32) -> bool {
        self.start > 0
            && matches!(self.winner, 2 | 3)
            && (self.start..self.end_exclusive).contains(&tick)
    }
    pub fn check(self, tick: u32) -> Result<()> {
        ensure!(
            self.contains(tick),
            "Tick {tick} outside active play [{}..{}). Hold this frame",
            self.start,
            self.end_exclusive
        );
        Ok(())
    }
}

#[derive(Default)]
pub(super) struct Rules {
    mid: Option<u32>,
    start: Option<u32>,
    finish: Option<(u32, i32)>,
    invalid: bool,
}
impl Rules {
    fn record(&mut self, tick: u32, mid: Option<u32>, state: Option<u32>, winner: Option<i32>) {
        if tick == u32::MAX {
            return;
        }
        if let Some(id) = mid.filter(|v| *v > 0) {
            self.invalid |= self.mid.replace(id).is_some_and(|prev| prev != id);
        }
        match (state, winner) {
            (Some(7), Some(-1)) if self.finish.is_none() => {
                self.start.get_or_insert(tick);
            }
            (Some(8), Some(side @ (2 | 3))) if self.start.is_some() => {
                self.invalid |= self.finish.get_or_insert((tick, side)).1 != side;
            }
            (Some(11), Some(side)) if self.finish.is_some_and(|(_, team)| team == side) => {}
            _ if self.start.is_none() && winner.is_none_or(|v| v == -1) => {}
            _ => self.invalid = true,
        }
    }
    pub(super) fn finish(&self, mid: u32) -> Result<Play> {
        ensure!(
            !self.invalid && self.mid == Some(mid) && mid > 0,
            "Unrecognized match state or winner. Hold recording"
        );
        let start = self.start.context("No start of active play")?;
        let (end_exclusive, winner) = self.finish.context("No confirmed victory in replay")?;
        let play = Play {
            start,
            end_exclusive,
            winner,
        };
        play.check(start)?;
        Ok(play)
    }
}
impl Observer for Rules {
    fn interests(&self) -> Interests {
        Interests::ENTITY_STATE | Interests::ENTITY_EVENTS
    }
    fn on_entity(&mut self, c: &Context, e: EntityEvents, x: &Entity) -> ObserverResult {
        if !matches!(e, EntityEvents::Deleted) && x.class().name() == "CCitadelGameRulesProxy" {
            self.record(
                c.tick(),
                uint(x, "m_pGameRules.m_unMatchID"),
                uint(x, "m_pGameRules.m_eGameState"),
                integer(x, "m_pGameRules.m_iWinningTeam"),
            );
        }
        Ok(())
    }
}

// Read the original once when admitting an existing queue, independently
// of its claims about the target or any older index.
pub(crate) fn scan(path: &Path, mid: u32, client: u32) -> Result<Play> {
    Ok(read_recording::<History>(path, mid, client, None)?.0)
}

pub(crate) fn with_models(path: &Path, mid: u32, client: u32) -> Result<(Play, History)> {
    read_recording(path, mid, client, Some(History::default()))
}

pub(crate) fn with_camps(
    recording: &Recording,
    ticks: impl Iterator<Item = u32>,
) -> Result<(Play, Positions)> {
    read_recording(
        &recording.path,
        recording.match_id(),
        recording.client(),
        Some(Positions::new(ticks)),
    )
}

fn read_recording<T: Observer + Default>(
    path: &Path,
    mid: u32,
    client: u32,
    observer: Option<T>,
) -> Result<(Play, T)> {
    let mut p = Parser::from_reader(BufReader::new(File::open(path)?))?;
    let rules = p.register_observer::<Rules>();
    let history = observer.map(|extra| p.add_observer(extra));
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| p.run_to_end()))
        .map_err(|_| anyhow::anyhow!("Unrecognized replay encoding. Hold recording"))??;
    ensure!(
        p.context().game_build() == client,
        "Unexpected client in recording"
    );
    let play = rules.borrow().finish(mid)?;
    let history = history
        .map(|h| std::mem::take(&mut *h.borrow_mut()))
        .unwrap_or_default();
    Ok((play, history))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn game() -> Rules {
        let mut r = Rules::default();
        for (t, s, w) in [
            (1, 6, -1),
            (2, 7, -1),
            (1700, 7, -1),
            (58023, 8, 3),
            (58024, 8, 3),
            (58664, 11, 3),
        ] {
            r.record(t, Some(91), Some(s), Some(w));
        }
        r
    }
    #[test]
    fn stops_at_victory_even_while_actors_remain() {
        let r = game();
        let p = r.finish(91).unwrap();
        for t in [0, 1, 58023, 58664, 60160, u32::MAX] {
            assert!(p.check(t).is_err())
        }
        for t in [2, 47360, 58022] {
            assert!(p.check(t).is_ok())
        }
        assert!(r.finish(92).is_err());
    }
    #[test]
    fn incomplete_or_contradictory_match_is_held() {
        for (s, w) in [
            (None, Some(2)),
            (Some(8), None),
            (Some(8), Some(-1)),
            (Some(8), Some(4)),
            (Some(11), Some(2)),
            (Some(9), Some(3)),
        ] {
            let mut r = Rules::default();
            r.record(2, Some(1), Some(7), Some(-1));
            assert!(r.finish(1).is_err());
            r.record(20, Some(1), s, w);
            assert!(r.finish(1).is_err());
        }
        for (mid, s, w) in [(91, 7, -1), (91, 8, 2), (90, 11, 3)] {
            let mut r = game();
            r.record(61000, Some(mid), Some(s), Some(w));
            assert!(r.finish(91).is_err());
        }
    }
}
