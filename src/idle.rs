use super::{BTreeMap, BTreeSet, RecipeSource, Selection, Snapshot, integer, snapshot};
use source2_demo::prelude::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
pub(crate) struct Source {
    pub tick: u32,
    net: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    repeated_at: Option<RecipeSource>,
}

struct Anchor {
    fresh: Snapshot,
    health: i32,
    repeated_at: Option<RecipeSource>,
}

impl Anchor {
    fn new(fresh: Snapshot, health: i32) -> Option<Self> {
        (fresh.kind == "CNPC_TrooperNeutral"
            && fresh.graph_update_enabled == Some(true)
            && fresh.network_stamp() == Some(fresh.net)
            && fresh.graph_iteration.is_some()
            && fresh.interpolation_frame.is_some()
            && fresh.context_iteration == Some(1)
            && !fresh.external_resources
            && fresh.origin.is_some()
            && fresh.root_angles.is_some()
            && fresh.scale.is_some_and(|s| s > 0. && s.is_finite())
            && fresh.parent_handle == Some(0x00ff_ffff)
            && fresh.root_bone_offset == Some([0.; 3])
            && health > 0)
            .then_some(Self {
                fresh,
                health,
                repeated_at: None,
            })
    }

    fn same_body(&self, current: &Snapshot) -> bool {
        let start = &self.fresh;
        current.origin == start.origin
            && current.root_angles == start.root_angles
            && current.eye_angles == start.eye_angles
    }

    fn last_enabled(&self) -> u32 {
        self.repeated_at.map_or(self.fresh.tick, |r| r.tick)
    }

    fn confirms(&self, current: &Snapshot) -> bool {
        let start = &self.fresh;
        current.graph_update_enabled == Some(false)
            && !current.external_resources
            && current.tick > self.last_enabled()
            && current.net.checked_sub(start.net) == Some(current.tick - start.tick)
            && self.same_body(current)
            && current.same_recipe(start)
    }

    fn follow(mut self, next: &Snapshot, hp: i32, repeats: bool) -> Option<Self> {
        if self.health != hp {
            return None;
        }
        if repeats && next.graph_update_enabled == Some(true) && self.same_body(next) {
            next.repeat_source(&self.fresh)?;
            self.repeated_at = Some(RecipeSource {
                tick: next.tick,
                net: next.net,
            });
            return Some(self);
        }
        self.confirms(next).then_some(self)
    }
}

#[derive(Default)]
pub(super) struct History {
    last_request: BTreeMap<(u32, u32), u32>,
    dirty: BTreeSet<u32>,
    anchors: BTreeMap<u32, Anchor>,
    clock: Option<(u32, u32)>,
    repeats: bool,
}

impl History {
    pub fn new(actors: &[Selection], repeats: bool) -> Self {
        let mut history = Self {
            repeats,
            ..Self::default()
        };
        for actor in actors {
            let end = history
                .last_request
                .entry((actor.entity, actor.serial))
                .or_default();
            if let Some(&last) = actor.ticks.iter().max() {
                *end = last.max(*end);
            }
        }
        history
    }

    pub fn observe(&mut self, event: EntityEvents, x: &Entity) {
        let index = x.index();
        if !matches!(event, EntityEvents::Updated) {
            self.anchors.remove(&index);
        }
        if x.class().name() == "CNPC_TrooperNeutral"
            && self.last_request.contains_key(&(index, x.serial()))
        {
            self.dirty.insert(index);
        }
    }

    fn begin(&mut self, tick: u32, net: u32) {
        if let Some((prev, prev_net)) = self.clock.replace((tick, net))
            && (prev.checked_add(1) != Some(tick) || prev_net.checked_add(1) != Some(net))
        {
            self.anchors.clear();
        }
    }

    fn update(
        anchors: &mut BTreeMap<u32, Anchor>,
        index: u32,
        state: Option<(Snapshot, i32)>,
        repeats: bool,
    ) {
        let last = anchors.remove(&index);
        let Some((current, hp)) = state else { return };
        let next = if current.network_stamp() == Some(current.net) {
            Anchor::new(current, hp)
        } else {
            last.and_then(|a| a.follow(&current, hp, repeats))
        };
        if let Some(anchor) = next {
            anchors.insert(index, anchor);
        }
    }

    pub fn advance(&mut self, c: &Context) {
        let tick = c.tick();
        self.begin(tick, c.net_tick());
        let present = |index: u32| {
            c.entities().get_by_index(index as usize).ok().filter(|x| {
                x.index() == index
                    && !x.left_stream()
                    && self
                        .last_request
                        .get(&(index, x.serial()))
                        .is_some_and(|&last| last >= tick)
            })
        };

        // A stream exit and an enabled tick with a repeated recipe can both be silent.
        self.anchors.retain(|&index, a| {
            if a.last_enabled().checked_add(1) == Some(tick) {
                self.dirty.insert(index);
            }
            present(index).is_some_and(|x| x.serial() == a.fresh.serial)
        });
        while let Some(index) = self.dirty.pop_first() {
            let state = present(index).and_then(|x| {
                let hp = integer(x, "m_iHealth")?;
                if hp <= 0 || !matches!(x.get_property("m_lifeState"), Ok(FieldValue::Unsigned8(0)))
                {
                    return None;
                }
                Some((snapshot(x, tick, c.net_tick()).ok()?, hp))
            });
            Self::update(&mut self.anchors, index, state, self.repeats);
        }
    }

    pub fn source(&self, current: &Snapshot) -> Option<Source> {
        let anchor = self.anchors.get(&current.entity)?;
        (self.clock == Some((current.tick, current.net)) && anchor.confirms(current)).then_some(
            Source {
                tick: anchor.fresh.tick,
                net: anchor.fresh.net,
                repeated_at: anchor.repeated_at,
            },
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn neutral(tick: u32) -> Snapshot {
        Snapshot {
            entity: 3405,
            serial: 258,
            tick,
            net: tick + 6398,
            kind: "CNPC_TrooperNeutral".into(),
            graph_update_enabled: Some(tick == 34318),
            dynamic: 40716u32.to_le_bytes().to_vec(),
            topology: vec![3],
            algorithm: 2,
            version: 3,
            model: 42,
            graph: 91,
            primary_graph_id: Some("000000000000005b".into()),
            mesh_group_mask: Some("ffffffffffffffff".into()),
            origin: Some([-3328., -4288., 384.031_25]),
            root_angles: Some([0., -150., 0.]),
            scale: Some(2.),
            parent_handle: Some(0x00ff_ffff),
            root_bone_offset: Some([0.; 3]),
            graph_iteration: Some(1),
            context_iteration: Some(1),
            interpolation_frame: Some(2),
            ..Default::default()
        }
    }

    fn observe(h: &mut History, s: Snapshot, hp: i32) {
        h.begin(s.tick, s.net);
        History::update(&mut h.anchors, s.entity, Some((s, hp)), h.repeats);
    }

    #[test]
    fn idle_proof_preserves_the_original_stamp_across_quiet_ticks() {
        let mut h = History::default();
        observe(&mut h, neutral(34318), 150);
        assert!(h.source(&neutral(34318)).is_none());
        observe(&mut h, neutral(34319), 150);
        for tick in 34320..=34828 {
            h.begin(tick, tick + 6398);
        }
        let now = neutral(34828);
        assert_eq!(
            h.source(&now),
            Some(Source {
                repeated_at: None,
                tick: 34318,
                net: 40716
            })
        );
        assert_eq!(now.network_stamp(), Some(40716));
        assert_eq!(now.net, 41226);
        assert!(h.source(&neutral(34827)).is_none());
    }

    #[test]
    fn a_single_verified_repeat_requires_both_options_and_no_body_change() {
        let next = Snapshot {
            graph_update_enabled: Some(true),
            ..neutral(34319)
        };
        for (repeats, rotate, delay, valid) in [
            (true, false, false, true),
            (false, false, false, false),
            (true, true, false, false),
            (true, false, true, false),
        ] {
            let mut h = History::new(&[], repeats);
            observe(&mut h, neutral(34318), 150);
            let mut repeated = next.clone();
            if rotate {
                repeated.root_angles = Some([0., -140., 0.]);
            }
            observe(&mut h, repeated, 150);
            let mut paused = neutral(34320);
            if delay {
                paused.graph_update_enabled = Some(true);
            }
            observe(&mut h, paused, 150);
            observe(&mut h, neutral(34321), 150);
            let source = h.source(&neutral(34321));
            assert_eq!(source.is_some(), valid);
            if let Some(s) = source {
                assert_eq!((s.tick, s.net), (34318, 40716));
                assert_eq!(
                    s.repeated_at,
                    Some(RecipeSource {
                        tick: 34319,
                        net: 40717
                    })
                );
                assert_eq!(
                    serde_json::to_value(s).unwrap()["repeated_at"]["tick"],
                    34319
                );
            }
        }
    }

    #[test]
    fn matching_endpoints_never_restore_interrupted_idle_history() {
        let changes: &[fn(&mut Snapshot)] = &[
            |s| s.entity += 1,
            |s| s.serial += 1,
            |s| s.model += 1,
            |s| s.graph += 1,
            |s| s.primary_graph_id = None,
            |s| s.graph_iteration = None,
            |s| s.kind = "CNPC_Trooper".into(),
            |s| s.graph_update_enabled = None,
            |s| s.context_iteration = Some(2),
            |s| s.external_resources = true,
            |s| s.mesh_group_mask = None,
            |s| s.material_group = Some(4),
            |s| s.origin.as_mut().unwrap()[2] += 1.,
            |s| s.root_angles = None,
            |s| s.eye_angles = Some([0.; 3]),
            |s| s.root_bone_offset = None,
            |s| s.parent_handle = Some(5),
            |s| s.scale = Some(1.),
            |s| s.interpolation_frame = Some(3),
            |s| s.slot += 1,
            |s| s.topology.push(9),
            |s| s.dynamic.push(9),
            |s| s.version += 1,
            |s| s.algorithm += 1,
            |s| s.net += 1,
            |s| s.tick += 1,
            |s| s.graph_update_enabled = Some(true),
        ];
        for (i, change) in changes.iter().enumerate() {
            let mut h = History::default();
            observe(&mut h, neutral(34318), 150);
            observe(&mut h, neutral(34319), 150);
            let mut bad = neutral(34320);
            change(&mut bad);
            h.begin(bad.tick, bad.net);
            History::update(&mut h.anchors, 3405, Some((bad, 150)), h.repeats);
            observe(&mut h, neutral(34321), 150);
            assert!(h.source(&neutral(34321)).is_none(), "change {i}");
        }
    }

    #[test]
    fn both_clocks_and_living_identity_must_be_continuous() {
        for (tick, net) in [
            (34319, 40718),
            (34320, 40717),
            (34320, 40718),
            (34318, 40716),
        ] {
            let mut h = History::default();
            observe(&mut h, neutral(34318), 150);
            h.begin(tick, net);
            assert!(h.anchors.is_empty());
        }
        for state in [None, Some((neutral(34319), 149)), Some((neutral(34319), 0))] {
            let mut h = History::default();
            observe(&mut h, neutral(34318), 150);
            h.begin(34319, 40717);
            History::update(&mut h.anchors, 3405, state, h.repeats);
            observe(&mut h, neutral(34320), 150);
            assert!(h.source(&neutral(34320)).is_none());
        }
    }

    #[test]
    fn an_idle_run_needs_a_current_enabled_neutral_recipe() {
        let changes: &[fn(&mut Snapshot)] = &[
            |s| s.kind = "CCitadelPlayerPawn".into(),
            |s| s.kind = "CNPC_Trooper".into(),
            |s| s.graph_update_enabled = Some(false),
            |s| s.graph_update_enabled = None,
            |s| s.dynamic[0] -= 1,
            |s| s.dynamic.clear(),
            |s| s.root_angles = None,
            |s| s.origin = None,
            |s| s.parent_handle = None,
            |s| s.root_bone_offset = Some([1.; 3]),
            |s| s.scale = Some(f32::NAN),
            |s| s.graph_iteration = None,
            |s| s.interpolation_frame = None,
            |s| s.context_iteration = Some(2),
            |s| s.external_resources = true,
        ];
        for change in changes {
            let mut first = neutral(34318);
            change(&mut first);
            assert!(Anchor::new(first, 150).is_none());
        }
        assert!(Anchor::new(neutral(34318), 0).is_none());
    }
}
