//! A hero ID can stay fixed while the visible model changes. Keep the
//! original identity in the inventory. Never infer a different class from a
//! model handle. This evidence can only withhold a normal positive label.
use super::{Frame, Map, Set, integer, uint};
use anyhow::{Context as _, Result, ensure};
use serde::{Deserialize, Serialize};
use source2_demo::prelude::*;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HeroModel {
    // Strings keep all 64 bits intact for JSON readers.
    pub first: Option<String>,
    pub current: Option<String>,
}
impl HeroModel {
    pub fn unchanged(&self) -> bool {
        self.first == self.current
            && self
                .first
                .as_ref()
                .is_some_and(|s| s.len() == 16 && u64::from_str_radix(s, 16).is_ok_and(|n| n != 0))
    }
}
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct State {
    serial: u32,
    hero: u32,
    team: u8,
    model: u64,
}
fn living(x: &Entity) -> Option<State> {
    if x.class().name() != "CCitadelPlayerPawn" || x.left_stream() || integer(x, "m_iHealth")? <= 0
    {
        return None;
    }
    let hero = uint(x, "m_CCitadelHeroComponent.m_spawnedHero.m_nHeroID")?;
    let Ok(FieldValue::Unsigned8(team)) = x.get_property("m_iTeamNum") else {
        return None;
    };
    let Ok(FieldValue::Unsigned64(model)) =
        x.get_property("CBodyComponent.m_skeletonInstance.m_modelState.m_hModel")
    else {
        return None;
    };
    (hero != 0 && *model != 0 && matches!(*team, 2 | 3)).then_some(State {
        serial: x.serial(),
        hero,
        team: *team,
        model: *model,
    })
}

#[derive(Default)]
pub(crate) struct History {
    dirty: Set<u32>,
    // The slot may be reused. A replacement pawn gets its own reference.
    first: Map<(u32, u32, u32, u8), u64>,
    changes: Map<u32, Vec<(u32, Option<State>)>>,
}
impl History {
    fn record(&mut self, tick: u32, id: u32, state: Option<State>) {
        if let Some(s) = state {
            self.first
                .entry((id, s.serial, s.hero, s.team))
                .or_insert(s.model);
        }
        let rows = self.changes.entry(id).or_default();
        if rows.last().and_then(|r| r.1) != state {
            rows.push((tick, state));
        }
    }
    fn at(&self, tick: u32, id: u32) -> Option<(State, HeroModel)> {
        let v = self.changes.get(&id)?;
        let n = v.partition_point(|(t, _)| *t <= tick);
        let s = v.get(n.checked_sub(1)?)?.1?;
        let initial = self.first.get(&(id, s.serial, s.hero, s.team))?;
        Some((
            s,
            HeroModel {
                first: Some(format!("{initial:016x}")),
                current: Some(format!("{:016x}", s.model)),
            },
        ))
    }
    pub fn fill(&self, frames: &mut [Frame]) {
        for frame in frames {
            for a in &mut frame.actors {
                if !a.living_hero() {
                    continue;
                }
                a.hero_model = Some(
                    self.at(frame.tick, a.entity)
                        .filter(|(s, _)| {
                            s.serial == a.serial && Some(s.hero) == a.hero && Some(s.team) == a.team
                        })
                        .map(|(_, m)| m)
                        .unwrap_or_default(),
                );
            }
        }
    }
    pub fn check(&self, tick: u32, id: u32, hero: u32, team: Option<u32>) -> Result<()> {
        let (s, m) = self
            .at(tick, id)
            .context("No living hero model at this tick")?;
        ensure!(
            hero == s.hero && team == Some(u32::from(s.team)),
            "Hero or team differs from recording"
        );
        ensure!(
            m.unchanged(),
            "Hero model changed. Hold this frame for appearance review"
        );
        Ok(())
    }
}
impl Observer for History {
    fn interests(&self) -> Interests {
        Interests::ENTITY_STATE | Interests::ENTITY_EVENTS | Interests::TICK_END
    }
    fn on_entity(&mut self, _: &Context, _: EntityEvents, x: &Entity) -> ObserverResult {
        if x.class().name() == "CCitadelPlayerPawn" {
            self.dirty.insert(x.index());
        }
        Ok(())
    }
    fn on_tick_end(&mut self, c: &Context) -> ObserverResult {
        let tick = c.tick();
        if tick == 0 || tick == u32::MAX {
            return Ok(());
        }
        // Resolve once the tick has settled, even if a field changed
        // multiple times. Only transitions are retained.
        while let Some(id) = self.dirty.pop_first() {
            let state = c.entities().get_by_index(id as usize).ok().and_then(living);
            self.record(tick, id, state);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn pawn(model: u64) -> State {
        State {
            serial: 456,
            hero: 12,
            team: 2,
            model,
        }
    }
    #[test]
    fn short_change_between_samples_keeps_the_first_model() {
        let mut h = History::default();
        for (t, m) in [
            (1, u64::MAX),
            (3, u64::MAX),
            (100, 12),
            (108, 12),
            (109, u64::MAX),
        ] {
            h.record(t, 98, Some(pawn(m)));
        }
        assert_eq!(h.changes[&98].len(), 3);
        assert!(h.check(0, 98, 12, Some(2)).is_err());
        assert!(h.check(99, 98, 12, Some(2)).is_ok());
        assert!(h.check(100, 98, 12, Some(2)).is_err());
        assert!(h.check(108, 98, 12, Some(2)).is_err());
        let shown = h.at(103, 98).unwrap().1;
        assert_eq!(shown.first.as_deref(), Some("ffffffffffffffff"));
        assert_eq!(shown.current.as_deref(), Some("000000000000000c"));
        assert!(h.check(109, 98, 12, Some(2)).is_ok());
        assert!(h.check(109, 98, 11, Some(2)).is_err());
        assert!(h.check(109, 98, 12, Some(3)).is_err());
        assert!(h.check(109, 98, 12, None).is_err());
    }
    #[test]
    fn returning_pawn_keeps_reference_but_new_pawn_does_not_inherit_it() {
        let mut h = History::default();
        h.record(1, 98, Some(pawn(12)));
        h.record(9, 98, None);
        h.record(11, 98, Some(pawn(77)));
        h.record(
            20,
            98,
            Some(State {
                serial: 457,
                ..pawn(77)
            }),
        );
        assert!(h.at(10, 98).is_none());
        assert!(!h.at(11, 98).unwrap().1.unchanged());
        assert!(h.at(20, 98).unwrap().1.unchanged());
        assert!(!HeroModel::default().unchanged());
        for v in ["", "9", "0000000000000000", "fffffffffffffffg"] {
            let s = Some(v.to_owned());
            assert!(
                !HeroModel {
                    first: s.clone(),
                    current: s
                }
                .unchanged()
            );
        }
    }
}
