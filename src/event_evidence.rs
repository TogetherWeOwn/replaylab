//! Observed messages from a recording. The damage channel includes zeroes.
//! A currency change may have no corresponding damage message or vice versa.
use super::{Index, Study, clock, integer, window};
use anyhow::{Context as _, Result, ensure};
use serde::{Deserialize, Serialize};
use source2_demo::{
    prelude::*,
    proto::{CCitadelUserMessageDamage as Damage, CCitadelUserMsgCurrencyChanged as Currency},
};
use std::collections::BTreeMap;

pub(crate) const NOTE: &str = "Research only. Messages refer to a launch or skull lifetime. They do not prove a shot, who received a particular orb, which pixels are visible, or when the subject is vulnerable. Missing messages do not establish a negative.";

#[derive(Debug, Copy, Clone, Serialize, Deserialize, Eq, PartialEq, Ord, PartialOrd)]
struct Subject {
    entity: u32,
    serial: u32,
    // Required for CItemXP because a single handle can serve many launches.
    launch: Option<i32>,
}
#[derive(Serialize, Debug, Deserialize)]
#[serde(tag = "channel", rename_all = "snake_case")]
enum Signal {
    Damage {
        server_net: Option<u32>,
        attacker: Option<i32>,
        attacker_kind: Option<String>,
        attacker_team: Option<u8>,
        damage: Option<i32>,
        health_lost: Option<i32>,
        damage_type: Option<i32>,
        flags: Option<String>,
        skull_state: Option<i32>,
        health_at_message: Option<i32>,
    },
    Currency {
        victim_handle: u32,
        handle_matches: bool,
        source: Option<i32>,
        currency_type: Option<i32>,
        delta: Option<i32>,
    },
}
#[derive(Debug, Serialize, Deserialize)]
struct Record {
    tick: u32,
    // The parser can advance the network clock after these messages.
    callback_net: u32,
    end_of_tick_net: Option<u32>,
    in_stream: bool,
    team: Option<u8>,
    #[serde(flatten)]
    message: Signal,
    #[serde(skip_serializing_if = "Option::is_none")]
    window: Option<Window>,
}
#[derive(Debug, Serialize, Deserialize)]
struct Window {
    stage: String,
    from_open_ms: f64,
    from_close_ms: f64,
}
impl Window {
    fn at(t: f64, l: &super::Launch) -> Self {
        let (a, b) = (f64::from(l.open), f64::from(l.close));
        Self {
            stage: if t < a {
                "before"
            } else if t < b {
                "inside"
            } else {
                "at_or_after_close"
            }
            .into(),
            from_open_ms: (t - a) * 1000.,
            from_close_ms: (t - b) * 1000.,
        }
    }
}
fn team(x: &Entity) -> Option<u8> {
    if let Ok(FieldValue::Unsigned8(side)) = x.get_property("m_iTeamNum") {
        Some(*side)
    } else {
        None
    }
}

#[derive(Default)]
pub(super) struct Messages {
    rows: Vec<(Subject, Record)>,
    completed: usize,
    // Unresolved victims can belong to any entity class.
    unresolved_damage: usize,
    unresolved_currency: usize,
}
impl Messages {
    fn save(&mut self, c: &Context, x: &Entity, m: Signal) -> Result<()> {
        let launch = match x.class().name() {
            "CItemXP" => Some(
                window(x)
                    .context("Missing orb launch for observed message")?
                    .0,
            ),
            "CNecro_HauntingSkullEntity" if matches!(m, Signal::Damage { .. }) => None,
            _ => return Ok(()),
        };
        let subject = Subject {
            entity: x.index(),
            serial: x.serial(),
            launch,
        };
        self.rows.push((
            subject,
            Record {
                tick: c.tick(),
                callback_net: c.net_tick(),
                end_of_tick_net: None,
                in_stream: !x.left_stream(),
                team: team(x),
                message: m,
                window: None,
            },
        ));
        Ok(())
    }
}
impl Observer for Messages {
    fn interests(&self) -> Interests {
        Interests::CITADEL_USER_MESSAGE | Interests::ENTITY_STATE | Interests::TICK_END
    }
    fn on_citadel_user_message(
        &mut self,
        c: &Context,
        kind: CitadelUserMessageIds,
        bytes: &[u8],
    ) -> ObserverResult {
        match kind {
            CitadelUserMessageIds::KEUserMsgDamage => {
                let m = Damage::decode(bytes)?;
                let resolve =
                    |id: Option<i32>| c.entities().get_by_index(usize::try_from(id?).ok()?).ok();
                let Some(x) = resolve(m.entindex_victim) else {
                    self.unresolved_damage += 1;
                    return Ok(());
                };
                if !matches!(x.class().name(), "CItemXP" | "CNecro_HauntingSkullEntity") {
                    return Ok(());
                }
                let a = resolve(m.entindex_attacker);
                self.save(
                    c,
                    x,
                    Signal::Damage {
                        server_net: m.server_tick.and_then(|v| u32::try_from(v).ok()),
                        attacker: m.entindex_attacker,
                        attacker_kind: a.map(|u| u.class().name().to_owned()),
                        attacker_team: a.and_then(team),
                        damage: m.damage,
                        health_lost: m.health_lost,
                        damage_type: m.citadel_type,
                        flags: m.flags.map(|f| format!("{f:016x}")),
                        skull_state: integer(x, "m_eSkullState"),
                        health_at_message: integer(x, "m_iHealth"),
                    },
                )?;
            }
            CitadelUserMessageIds::KEUserMsgCurrencyChanged => {
                let m = Currency::decode(bytes)?;
                let Some(handle) = m.victim else {
                    return Ok(());
                };
                let Ok(x) = c.entities().get_by_handle(handle as usize) else {
                    self.unresolved_currency += 1;
                    return Ok(());
                };
                self.save(
                    c,
                    x,
                    Signal::Currency {
                        victim_handle: handle,
                        handle_matches: handle == x.handle(),
                        source: m.currency_source,
                        currency_type: m.currency_type,
                        delta: m.delta,
                    },
                )?;
            }
            _ => (),
        }
        Ok(())
    }
    fn on_tick_end(&mut self, c: &Context) -> ObserverResult {
        for (_, v) in &mut self.rows[self.completed..] {
            if v.tick == c.tick() {
                v.end_of_tick_net = Some(c.net_tick())
            }
        }
        self.completed = self.rows.len();
        Ok(())
    }
}

impl Record {
    fn associate(
        &mut self,
        s: Subject,
        study: &Study,
        idx: &Index,
        shift: u32,
    ) -> std::result::Result<(), &'static str> {
        let end = self.end_of_tick_net.ok_or("missing_tick_end")?;
        if end.checked_sub(self.tick) != Some(shift)
            || !matches!(end.checked_sub(self.callback_net), Some(0 | 1))
        {
            return Err("message_clock");
        }
        let net = match &self.message {
            Signal::Damage { server_net, .. } => server_net.ok_or("missing_server_tick")?,
            // Associate awards only at the exact final network update. Do not
            // choose the closest launch for late notifications.
            Signal::Currency {
                handle_matches: false,
                ..
            } => return Err("different_handle"),
            Signal::Currency { .. } => self.callback_net,
        };
        if !(self.callback_net..=end).contains(&net) {
            return Err("server_clock");
        }
        let Some(play) = idx.play else {
            return Err("unknown_phase");
        };
        if !play.contains(self.tick) || !net.checked_sub(shift).is_some_and(|t| play.contains(t)) {
            return Err("outside_play");
        }
        let seconds = clock(net, &idx.pauses).ok_or("paused_or_unknown")? as f64 / 64.;
        if !self.in_stream {
            return Err("out_of_stream");
        }
        if let Some(id) = s.launch {
            let l = study
                .orbs
                .get(&(s.entity, s.serial, id))
                .ok_or("unknown_launch")?;
            if matches!(self.message, Signal::Currency { .. }) && net != l.last {
                return Err("different_last_update");
            }
            if !(l.first..=l.last).contains(&net) {
                return Err("outside_observations");
            }
            if matches!(self.message, Signal::Damage { .. }) {
                self.window = Some(Window::at(seconds, l));
            }
        } else if !study.skulls.contains(&(s.entity, s.serial))
            || !matches!(self.message, Signal::Damage { .. })
        {
            return Err("unknown_skull");
        }
        Ok(())
    }
}
#[derive(Serialize, Deserialize)]
pub(crate) struct Lifetime {
    #[serde(flatten)]
    subject: Subject,
    subclass: Option<u32>,
    first_net: Option<u32>,
    last_net: Option<u32>,
    messages: Vec<Record>,
}
#[derive(Serialize, Deserialize)]
struct Held {
    subject: Subject,
    record: Record,
    reason: String,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Report {
    research_only: bool,
    labels_produced: usize,
    note: String,
    match_id: u32,
    client: u32,
    demo_sha256: String,
    network_offset: u32,
    unresolved_damage_all_classes: usize,
    unresolved_currency_all_classes: usize,
    linked_messages: usize,
    subjects: Vec<Lifetime>,
    held: Vec<Held>,
}
impl Report {
    pub(crate) fn check_source(&self, idx: &Index) -> Result<()> {
        ensure!(
            self.client == idx.client
                && self.match_id == idx.match_id
                && self.demo_sha256 == idx.demo,
            "Event evidence belongs to another replay"
        );
        Ok(())
    }

    pub(crate) fn for_actor(&self, a: &super::Actor) -> Option<&Lifetime> {
        if a.kind != "CItemXP" && a.kind != "CNecro_HauntingSkullEntity" {
            return None;
        }
        let launch = if a.kind == "CItemXP" {
            Some(a.orb?.0)
        } else {
            None
        };
        let s = Subject {
            entity: a.entity,
            serial: a.serial,
            launch,
        };
        let i = self.subjects.binary_search_by_key(&s, |l| l.subject).ok()?;
        self.subjects.get(i)
    }
}
impl Messages {
    pub(super) fn finish(self, study: &Study, idx: &Index) -> Result<Report> {
        let f = idx.frames.first().context("Missing replay clock")?;
        let shift = f
            .net
            .checked_sub(f.tick)
            .context("Negative replay offset")?;
        ensure!(
            idx.frames
                .iter()
                .all(|f| f.net.checked_sub(f.tick) == Some(shift)),
            "Changing replay offset"
        );
        let mut groups = BTreeMap::<Subject, Vec<Record>>::new();
        let mut held = Vec::new();
        let count = self.rows.len();
        for (subject, mut record) in self.rows {
            match record.associate(subject, study, idx, shift) {
                Ok(()) => groups.entry(subject).or_default().push(record),
                Err(reason) => held.push(Held {
                    subject,
                    record,
                    reason: reason.into(),
                }),
            }
        }
        let subjects: Vec<_> = groups
            .into_iter()
            .map(|(subject, messages)| {
                let l = subject
                    .launch
                    .and_then(|id| study.orbs.get(&(subject.entity, subject.serial, id)));
                Lifetime {
                    subject,
                    subclass: l.map(|l| l.class),
                    first_net: l.map(|l| l.first),
                    last_net: l.map(|l| l.last),
                    messages,
                }
            })
            .collect();
        let linked = count - held.len();
        println!(
            "{linked} messages linked to {} subjects, {} held. No labels.",
            subjects.len(),
            held.len()
        );
        Ok(Report {
            research_only: true,
            labels_produced: 0,
            note: NOTE.into(),
            match_id: idx.match_id,
            client: idx.client,
            demo_sha256: idx.demo.clone(),
            network_offset: shift,
            unresolved_damage_all_classes: self.unresolved_damage,
            unresolved_currency_all_classes: self.unresolved_currency,
            linked_messages: linked,
            subjects,
            held,
        })
    }
}

type MessageTimes = BTreeMap<(u32, u32, i32), u32>;

impl Lifetime {
    // A single, in-window player message and at least one later or simultaneous
    // currency row. Multiple recipients are allowed. Never choose between
    // conflicting players or assign a payment to the attacker.
    fn isolated(&self) -> Option<u32> {
        let mut signal = None;
        let mut credit = false;
        for r in &self.messages {
            match &r.message {
                Signal::Damage {
                    server_net: Some(t),
                    attacker: Some(_),
                    attacker_kind: Some(kind),
                    ..
                } if kind == "CCitadelPlayerPawn"
                    && signal.is_none()
                    && r.window.as_ref()?.stage == "inside" =>
                {
                    signal = Some(*t)
                }
                Signal::Currency {
                    delta: Some(amount),
                    handle_matches: true,
                    ..
                } if *amount > 0 && self.last_net == Some(r.callback_net) => credit = true,
                _ => return None,
            }
        }
        let t = signal?;
        (credit && (self.first_net?..=self.last_net?).contains(&t)).then_some(t)
    }
}
impl Report {
    pub(crate) fn isolated_messages(&self, idx: &Index) -> Result<MessageTimes> {
        ensure!(
            self.research_only
                && self.labels_produced == 0
                && self.match_id == idx.match_id
                && self.demo_sha256 == idx.demo
                && self.client == idx.client
                && idx
                    .frames
                    .first()
                    .is_some_and(|f| f.net.checked_sub(f.tick) == Some(self.network_offset)),
            "Message report and recording do not agree"
        );
        let held: std::collections::BTreeSet<_> = self.held.iter().map(|h| h.subject).collect();
        let mut times = MessageTimes::new();
        for group in &self.subjects {
            let s = group.subject;
            if !held.contains(&s)
                && let (Some(id), Some(net)) = (s.launch, group.isolated())
            {
                ensure!(
                    times.insert((s.entity, s.serial, id), net).is_none(),
                    "Duplicate message group"
                );
            }
        }
        Ok(times)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::replay::{Frame, Launch, play::Play};

    fn fixture() -> (Study, Index, Subject) {
        let mut study = Study::default();
        let subject = Subject {
            entity: 12,
            serial: 8,
            launch: Some(2),
        };
        for id in [1, 2] {
            let d = if id == 1 { 64 } else { 0 };
            study.orbs.insert(
                (12, 8, id),
                Launch {
                    start: 1.5 - d as f32 / 64.,
                    open: 2. - d as f32 / 64.,
                    close: if id == 1 { 1.375 } else { 2.5 },
                    class: 5,
                    first: 128 - d,
                    last: if id == 1 { 126 } else { 228 },
                    unstable: false,
                },
            );
        }
        let idx = Index {
            play: Some(Play {
                start: 5,
                end_exclusive: 260,
                winner: 2,
            }),
            demo: "recording".to_owned(),
            match_id: 1,
            client: 7,
            pickup_scan: false,
            frames: vec![Frame {
                tick: 100,
                net: 164,
                actors: vec![],
            }],
            pauses: BTreeMap::from([(1, (32, false))]),
        };
        (study, idx, subject)
    }
    fn damage(net: u32) -> Record {
        Record {
            tick: net + 1 - 64,
            callback_net: net,
            end_of_tick_net: Some(net + 1),
            in_stream: true,
            team: Some(2),
            window: None,
            message: Signal::Damage {
                server_net: Some(net),
                attacker: Some(1),
                attacker_kind: None,
                attacker_team: None,
                damage: Some(0),
                health_lost: Some(0),
                damage_type: None,
                flags: None,
                skull_state: None,
                health_at_message: None,
            },
        }
    }
    fn award(net: u32, handle_matches: bool) -> Record {
        Record {
            message: Signal::Currency {
                victim_handle: 131084,
                handle_matches,
                source: Some(24),
                currency_type: Some(0),
                delta: Some(3),
            },
            ..damage(net)
        }
    }
    #[test]
    fn zero_damage_can_arrive_in_each_stage_and_is_never_a_label() {
        let (study, idx, s) = fixture();
        for (n, expected, offset) in [
            (159, "before", -15.625),
            (160, "inside", 0.),
            (191, "inside", 484.375),
            (192, "at_or_after_close", 500.),
        ] {
            let mut r = damage(n);
            r.associate(s, &study, &idx, 64).unwrap();
            let t = r.window.unwrap();
            assert_eq!(t.stage, expected);
            assert_eq!(t.from_open_ms, offset);
        }
    }
    #[test]
    fn server_and_end_of_tick_are_distinct_clocks() {
        let (study, idx, s) = fixture();
        let mut r = damage(159);
        if let Signal::Damage { server_net, .. } = &mut r.message {
            *server_net = Some(160)
        }
        r.associate(s, &study, &idx, 64).unwrap();
        assert_eq!(r.window.unwrap().stage, "inside");
        let mut r = damage(159);
        if let Signal::Damage { server_net, .. } = &mut r.message {
            *server_net = None
        }
        assert_eq!(r.associate(s, &study, &idx, 64), Err("missing_server_tick"));
        r.end_of_tick_net = Some(161);
        assert_eq!(r.associate(s, &study, &idx, 64), Err("message_clock"));
    }
    #[test]
    fn do_not_match_an_award_on_slot_alone_or_near_the_end() {
        let (study, idx, s) = fixture();
        let mut same_slot = s;
        same_slot.serial += 1;
        assert_eq!(
            award(228, false).associate(s, &study, &idx, 64),
            Err("different_handle")
        );
        assert_eq!(
            award(228, true).associate(same_slot, &study, &idx, 64),
            Err("unknown_launch")
        );
        assert_eq!(
            award(126, true).associate(s, &study, &idx, 64),
            Err("different_last_update")
        );
        assert_eq!(
            award(229, true).associate(s, &study, &idx, 64),
            Err("different_last_update")
        );
        award(228, true).associate(s, &study, &idx, 64).unwrap();
    }
    #[test]
    fn unknown_timing_and_missing_membership_are_held() {
        let (study, mut idx, s) = fixture();
        let mut r = damage(168);
        r.in_stream = false;
        assert_eq!(r.associate(s, &study, &idx, 64), Err("out_of_stream"));
        assert_eq!(
            damage(229).associate(s, &study, &idx, 64),
            Err("outside_observations")
        );
        idx.pauses.insert(151, (32, true));
        assert_eq!(
            damage(168).associate(s, &study, &idx, 64),
            Err("paused_or_unknown")
        );
        idx.play.as_mut().unwrap().end_exclusive = 105;
        assert_eq!(
            damage(168).associate(s, &study, &idx, 64),
            Err("outside_play")
        );
    }

    #[test]
    fn duplicate_messages_and_multiple_recipients_stay_on_one_launch() {
        let (study, idx, s) = fixture();
        let a = Subject {
            launch: Some(1),
            ..s
        };
        let m = Messages {
            rows: vec![
                (a, award(126, true)),
                (s, damage(160)),
                (s, damage(166)),
                (s, award(228, true)),
                (s, award(228, true)),
                (s, award(229, true)),
            ],
            ..Default::default()
        };
        let report = m.finish(&study, &idx).unwrap();
        assert_eq!(report.subjects.len(), 2);
        assert_eq!(report.linked_messages, 5);
        assert_eq!(report.held.len(), 1);
        assert_eq!(report.subjects[0].messages.len(), 1);
        assert_eq!(report.subjects[1].messages.len(), 4);
        let mut actor:super::super::Actor=serde_json::from_value(serde_json::json!({"kind":"CItemXP","entity":12,"serial":8,"pos":[0.0,0.0,0.0],"orb":[2,1.5,2.0,2.5,5]})).unwrap();
        assert_eq!(report.for_actor(&actor).unwrap().messages.len(), 4);
        actor.orb.as_mut().unwrap().0 += 1;
        assert!(report.for_actor(&actor).is_none());
        actor.orb = None;
        assert!(report.for_actor(&actor).is_none());
        assert!(report.research_only && report.labels_produced == 0);
    }
    #[test]
    fn skull_does_not_inherit_the_orb_schedule() {
        let (mut study, idx, s) = fixture();
        let skull = Subject {
            launch: None,
            serial: 25,
            ..s
        };
        let mut r = damage(192);
        assert_eq!(r.associate(skull, &study, &idx, 64), Err("unknown_skull"));
        study.skulls.insert((12, 25));
        r.associate(skull, &study, &idx, 64).unwrap();
        assert!(r.window.is_none());
    }

    #[test]
    fn choose_a_single_in_window_message_and_require_a_matching_award() {
        let (study, idx, s) = fixture();
        let wanted = (s.entity, s.serial, s.launch.unwrap());
        let check = |rows: Vec<Record>| {
            let m = Messages {
                rows: rows.into_iter().map(|r| (s, r)).collect(),
                ..Default::default()
            };
            let report = m.finish(&study, &idx).unwrap();
            let bytes = serde_json::to_vec(&report).unwrap();
            let restored: Report = serde_json::from_slice(&bytes).unwrap();
            let hit = restored
                .isolated_messages(&idx)
                .unwrap()
                .get(&wanted)
                .copied();
            let (_, mut other, _) = fixture();
            other.demo.push('x');
            assert!(restored.isolated_messages(&other).is_err());
            hit
        };
        let player = |n| {
            let mut r = damage(n);
            if let Signal::Damage { attacker_kind, .. } = &mut r.message {
                *attacker_kind = Some("CCitadelPlayerPawn".into());
            }
            r
        };
        assert_eq!(
            check(vec![player(175), award(228, true), award(228, true)]),
            Some(175)
        );
        for messages in [
            vec![player(175)],
            vec![award(228, true)],
            vec![player(175), award(228, true), award(229, true)],
            vec![player(175), player(176), award(228, true)],
            vec![player(192), award(228, true)],
            vec![player(159), award(228, true)],
            vec![damage(175), award(228, true)],
        ] {
            assert_eq!(check(messages), None);
        }
    }
}
