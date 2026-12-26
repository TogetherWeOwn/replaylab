#[path = "appearance.rs"]
pub(crate) mod appearance;
#[path = "breakables.rs"]
pub(crate) mod breakables;
#[path = "combat.rs"]
pub(crate) mod combat;
#[path = "entity_index.rs"]
pub(crate) mod entity_index;
#[path = "event_evidence.rs"]
pub(crate) mod evidence;
#[path = "hero_tracks.rs"]
pub(crate) mod hero_tracks;
#[path = "motion.rs"]
pub(crate) mod motion;
#[path = "play.rs"]
pub(crate) mod play;
#[path = "rear_camps.rs"]
pub(crate) mod rear_camps;
#[path = "recording.rs"]
mod recording;
pub(crate) use recording::Recording;
use source2_demo::prelude::*;
use std::{
    collections::{BTreeMap as Map, BTreeSet as Set},
    fs::File,
    io::BufReader,
};
#[derive(Default)]
struct Study {
    formats: Option<motion::Unsupported>,
    units: Option<crate::npc::Catalog>,
    prior_troopers: Map<u32, Set<Presence>>,
    helpers: HelperMap,
    match_id: Option<u32>,
    frames: Vec<Frame>,
    ticks: Set<u32>,
    stride: u32,
    pauses: Map<u32, (i32, bool)>,
    orbs: Map<(u32, u32, i32), Launch>,
    skulls: Set<(u32, u32)>,
    states: Set<i32>,
    missing: usize,
}
#[derive(Debug)]
struct Launch {
    start: f32,
    open: f32,
    close: f32,
    class: u32,
    first: u32,
    last: u32,
    unstable: bool,
}
fn integer(x: &Entity, k: &str) -> Option<i32> {
    if let Ok(FieldValue::Signed32(v)) = x.get_property(k) {
        Some(*v)
    } else {
        None
    }
}
fn time(x: &Entity, k: &str) -> Option<f32> {
    if let Ok(FieldValue::Float(v)) = x.get_property(k)
        && v.is_finite()
    {
        return Some(*v);
    }
    None
}
fn flag(x: &Entity, k: &str) -> Option<bool> {
    if let Ok(FieldValue::Boolean(v)) = x.get_property(k) {
        Some(*v)
    } else {
        None
    }
}
fn window(x: &Entity) -> Option<(i32, f32, f32, f32, u32)> {
    let Ok(FieldValue::Unsigned32(id)) = x.get_property("m_nSubclassID") else {
        return None;
    };
    Some((
        integer(x, "m_nLaunchNum")?,
        time(x, "m_timeLaunch")?,
        time(x, "m_flAttackableTime")?,
        time(x, "m_flEndAttackableTime")?,
        *id,
    ))
}
// Troopers can re-enter with the same entity, serial and positive health while
// only spawn particles are rendered. Use this check for view selection only.
const PREVIOUS: [u32; 3] = [8, 32, 64];
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
struct Presence(u32, u32, u32, u8, u8);
fn present(x: &Entity) -> Option<Presence> {
    if x.class().name() != "CNPC_Trooper" || x.left_stream() || integer(x, "m_iHealth")? <= 0 {
        return None;
    }
    let Ok(FieldValue::Unsigned8(0)) = x.get_property("m_lifeState") else {
        return None;
    };
    let Ok(FieldValue::Unsigned8(side)) = x.get_property("m_iTeamNum") else {
        return None;
    };
    let Ok(FieldValue::Unsigned8(generation)) = x.get_property("m_ubInterpolationFrame") else {
        return None;
    };
    Some(Presence(
        x.index(),
        x.serial(),
        uint(x, "m_nSubclassID")?,
        *side,
        *generation,
    ))
}
// A helper can jump across the map while still alive and in the stream.
// Use samples on both sides of the frame to plan a close view. A cooldown
// or an availability flag by itself is never evidence of visible pixels.
const HELPER_OFFSETS: [i32; 5] = [-8, -4, 0, 4, 8];
#[derive(Clone, Copy)]
struct HelperSample {
    serial: u32,
    side: u8,
    available: bool,
    position: [f32; 3],
    cooldown_end: Option<f32>,
}
#[derive(Serialize, Deserialize)]
pub struct HelperHistory {
    pub available: bool,
    pub cooldown_end: Option<f32>,
    // Missing for a stream gap, a change in state, or an incomplete window.
    pub max_motion_m: Option<f32>,
}
impl HelperHistory {
    pub fn steady(&self) -> bool {
        // Roughly a body length in either direction at 64 Hz.
        self.max_motion_m.is_some_and(|d| (0.0..=0.45).contains(&d))
    }
}
type HelperMap = Map<(u32, u32), HelperSample>;
fn helper_history(history: &HelperMap, tick: u32, id: u32, serial: u32) -> Option<HelperHistory> {
    let now = history.get(&(tick, id)).filter(|n| n.serial == serial)?;
    let max_motion_m = HELPER_OFFSETS.into_iter().try_fold(0f32, |max, dt| {
        let then = history.get(&(tick.checked_add_signed(dt)?, id))?;
        if now.serial != then.serial || now.side != then.side || now.available != then.available {
            return None;
        }
        let d = now
            .position
            .iter()
            .zip(then.position)
            .map(|(a, b)| (a - b).powi(2))
            .sum::<f32>()
            .sqrt()
            * 0.0254;
        d.is_finite().then(|| max.max(d))
    });
    Some(HelperHistory {
        available: now.available,
        cooldown_end: now.cooldown_end,
        max_motion_m,
    })
}
#[test]
fn helper_view_requires_continuity_in_both_directions() {
    let base = HelperSample {
        serial: 200,
        side: 3,
        available: false,
        position: [0.; 3],
        cooldown_end: Some(55.),
    };
    let mut m = HelperMap::new();
    for dt in HELPER_OFFSETS {
        m.insert((100u32.checked_add_signed(dt).unwrap(), 1), base);
    }
    let steady = |m: &HelperMap| helper_history(m, 100, 1, 200).unwrap().steady();
    assert!(steady(&m));
    assert!(helper_history(&m, 100, 1, 100).is_none());
    for dt in [92, 96, 104, 108] {
        m.remove(&(dt, 1));
        assert!(!steady(&m));
        for other in [
            HelperSample {
                serial: 201,
                ..base
            },
            HelperSample { side: 2, ..base },
            HelperSample {
                available: true,
                ..base
            },
            HelperSample {
                position: [1400., 0., 0.],
                ..base
            },
        ] {
            m.insert((dt, 1), other);
            assert!(!steady(&m));
        }
        m.insert(
            (dt, 1),
            HelperSample {
                position: [0., 0., 2.],
                ..base
            },
        );
        assert!(steady(&m));
    }
    for x in m.values_mut() {
        x.available = true;
    }
    assert!(steady(&m));
}
impl Study {
    fn selected(&self, tick: u32) -> bool {
        tick > 0
            && tick != u32::MAX
            && (self.ticks.contains(&tick) || (self.stride > 0 && tick.is_multiple_of(self.stride)))
    }
    fn stable(&self, tick: u32, key: Presence) -> bool {
        PREVIOUS.into_iter().all(|d| {
            tick.checked_sub(d)
                .and_then(|k| self.prior_troopers.get(&k))
                .is_some_and(|s| s.contains(&key))
        })
    }
}
#[test]
fn returning_trooper_needs_prior_samples() {
    let p = Presence(15, 9, 83, 2, 1);
    let mut s = Study::default();
    for t in [72, 104] {
        s.prior_troopers.insert(t, Set::from([p]));
    }
    assert!(!s.stable(136, p));
    s.prior_troopers
        .insert(128, Set::from([Presence(15, 9, 83, 2, 0)]));
    assert!(!s.stable(136, p));
    s.prior_troopers.insert(128, Set::from([p]));
    assert!(s.stable(136, p));
    assert!(!s.stable(136, Presence(15, 10, 83, 2, 1)));
    assert!(!s.stable(136, Presence(15, 9, 83, 3, 1)));
    assert!(!s.stable(5, p));
}
impl Observer for Study {
    fn on_tick_end(&mut self, c: &Context) -> ObserverResult {
        let tick = c.tick();
        if self.units.is_some()
            && PREVIOUS
                .into_iter()
                .any(|d| tick.checked_add(d).is_some_and(|v| self.selected(v)))
        {
            self.prior_troopers
                .retain(|t, _| t.saturating_add(64) >= tick);
            self.prior_troopers
                .insert(tick, c.entities().iter().filter_map(present).collect());
        }
        if self.units.is_some()
            && HELPER_OFFSETS
                .into_iter()
                .any(|d| tick.checked_add_signed(d).is_some_and(|t| self.selected(t)))
        {
            for x in c
                .entities()
                .iter()
                .filter(|x| x.class().name() == "CNPC_FamiliarHelper" && !x.left_stream())
            {
                let (Some(position), Some(available), Ok(FieldValue::Unsigned8(side)), Some(hp)) = (
                    origin(x),
                    flag(x, "m_bIsHelperAvailableNet"),
                    x.get_property("m_iTeamNum"),
                    integer(x, "m_iHealth"),
                ) else {
                    continue;
                };
                if hp > 0 && matches!(side, 2 | 3) {
                    self.helpers.insert(
                        (tick, x.index()),
                        HelperSample {
                            serial: x.serial(),
                            side: *side,
                            available,
                            position,
                            cooldown_end: time(x, "m_tCooldownEndTime"),
                        },
                    );
                }
            }
        }
        if !self.selected(tick) {
            return Ok(());
        }
        let mut actors = Vec::new();
        for x in c.entities().iter() {
            let name = x.class().name();
            if !matches!(
                name,
                "CCitadelPlayerPawn" | "CItemXP" | "CNecro_HauntingSkullEntity"
            ) && !name.starts_with("CNPC_")
                && !(self.units.is_some()
                    && (name == "CCitadel_Destroyable_Building"
                        || name.starts_with("CCitadel_Pickup_")))
            {
                continue;
            }
            let Some(pos) = origin(x) else { continue };
            let hero = uint(x, "m_CCitadelHeroComponent.m_spawnedHero.m_nHeroID");
            let controller = uint(x, "m_hController")
                .and_then(|h| c.entities().get_by_handle(h as usize).ok())
                .map(|y| y.index());
            let angles = if let Ok(FieldValue::Vector3D(v)) = x.get_property("m_angEyeAngles") {
                Some([v[0], v[1]])
            } else {
                None
            };
            let team = if let Ok(FieldValue::Unsigned8(v)) = x.get_property("m_iTeamNum") {
                Some(*v)
            } else {
                None
            };
            let hp = integer(x, "m_iHealth");
            let skull = integer(x, "m_eSkullState");
            let orb = window(x);
            let unit = self
                .units
                .as_ref()
                .filter(|_| name.starts_with("CNPC_") || name == "CCitadel_Destroyable_Building")
                .map(|registry| {
                    let model = match x
                        .get_property("CBodyComponent.m_skeletonInstance.m_modelState.m_hModel")
                    {
                        Ok(FieldValue::Unsigned64(v)) => Some(*v),
                        _ => None,
                    };
                    registry.observed(
                        uint(x, "m_nSubclassID"),
                        model,
                        team,
                        name,
                        !x.left_stream(),
                    )
                });
            let patron_phase = if name == "CNPC_Boss_Tier3" {
                uint(x, "m_ePhase")
            } else {
                None
            };
            if let Some(unsupported) = &mut self.formats
                && (name == "CCitadelPlayerPawn" || name.starts_with("CNPC_"))
                && !x.left_stream()
                && hp.is_some_and(|v| v > 0)
            {
                let format = motion::Format::read(x);
                if !format.supported() {
                    unsupported.insert((tick, [x.index(), x.serial()]), format);
                }
            }
            actors.push(Actor {
                hero_model: None,
                zipline_lane: if name == "CCitadelPlayerPawn" {
                    uint(x, "m_eZipLineLaneColor")
                } else {
                    None
                },
                in_stream: Some(!x.left_stream()),
                pickup: name.starts_with("CCitadel_Pickup_").then(|| Pickup {
                    subclass: uint(x, "m_nSubclassID"),
                    moving_to_recipient: uint(x, "m_hVacuumTarget")
                        .map(|h| c.entities().get_by_handle(h as usize).is_ok()),
                }),
                patron_phase,
                helper_history: None,
                trooper_history: (self.units.is_some() && name == "CNPC_Trooper")
                    .then(|| present(x).is_some_and(|k| self.stable(tick, k))),
                unit,
                entity: x.index(),
                serial: x.serial(),
                kind: name.into(),
                pos,
                hero,
                controller,
                angles,
                team,
                hp,
                skull,
                orb,
            });
        }
        actors.sort_by_key(|a| a.entity);
        self.frames.push(Frame {
            tick,
            net: c.net_tick(),
            actors,
        });
        Ok(())
    }
    fn interests(&self) -> Interests {
        Interests::ENTITY_STATE | Interests::ENTITY_EVENTS | Interests::TICK_END
    }
    fn on_entity(&mut self, c: &Context, e: EntityEvents, x: &Entity) -> ObserverResult {
        if matches!(e, EntityEvents::Deleted) {
            return Ok(());
        }
        let n = c.net_tick();
        match x.class().name() {
            "CCitadelGameRulesProxy" => {
                if let Some(mid) = uint(x, "m_pGameRules.m_unMatchID")
                    && mid > 0
                {
                    self.match_id = Some(mid);
                }
                if let (Some(p), Some(b)) = (
                    integer(x, "m_pGameRules.m_nTotalPausedTicks"),
                    flag(x, "m_pGameRules.m_bGamePaused"),
                ) && self.pauses.last_key_value().map(|(_, v)| *v) != Some((p, b))
                {
                    self.pauses.insert(n, (p, b));
                }
            }
            "CNecro_HauntingSkullEntity" => {
                self.skulls.insert((x.index(), x.serial()));
                if let Some(s) = integer(x, "m_eSkullState") {
                    self.states.insert(s);
                }
            }
            "CItemXP" => {
                if let Some((id, start, open, close, class)) = window(x) {
                    let l = self
                        .orbs
                        .entry((x.index(), x.serial(), id))
                        .or_insert(Launch {
                            start,
                            open,
                            close,
                            class,
                            first: n,
                            last: n,
                            unstable: false,
                        });
                    l.unstable |=
                        (start, open, close, class) != (l.start, l.open, l.close, l.class);
                    l.last = n;
                } else {
                    self.missing += 1;
                }
            }
            _ => {}
        }
        Ok(())
    }
}
pub(crate) fn game_seconds(c: &Context) -> Option<f64> {
    let x = c
        .entities()
        .get_by_class_name("CCitadelGameRulesProxy")
        .ok()?;
    if x.left_stream() || flag(x, "m_pGameRules.m_bGamePaused")? {
        return None;
    }
    let paused = u32::try_from(integer(x, "m_pGameRules.m_nTotalPausedTicks")?).ok()?;
    Some(f64::from(c.net_tick().checked_sub(paused)?) / 64.)
}
pub(crate) fn orb_phase(e: &Entity, now: f64) -> Option<&'static str> {
    let (launch, start, open, close, _) = window(e)?;
    orb_key(launch, start.into(), open.into(), close.into(), now)
}
fn orb_key(launch: i32, start: f64, open: f64, close: f64, now: f64) -> Option<&'static str> {
    if launch < 0 || !(start > 0. && start < open && open < close && start <= now) {
        return None;
    }
    Some(if now < open {
        "soul_closed"
    } else if now < close {
        "soul_ready"
    } else {
        "soul_expired"
    })
}

#[test]
fn orb_expiry_and_arming_are_half_open() {
    let key = |time| orb_key(1, 8., 9., 10., time);
    assert_eq!(key(7.99), None);
    assert_eq!(key(8.), Some("soul_closed"));
    assert_eq!(key(8.99), Some("soul_closed"));
    assert_eq!(key(9.), Some("soul_ready"));
    assert_eq!(key(10.), Some("soul_expired"));
    assert_eq!(orb_key(1, 9., 8., 10., 9.1), None);
    assert_eq!(orb_key(-1, 8., 9., 10., 9.1), None);
}

fn clock(t: u32, pauses: &Map<u32, (i32, bool)>) -> Option<i64> {
    let (_, &(p, b)) = pauses.range(..=t).next_back()?;
    if b || p < 0 || p as u32 > t {
        return None;
    }
    Some(t as i64 - p as i64)
}
use anyhow::{Context as _, ensure};
use serde::{Deserialize, Serialize};
use std::path::Path;
fn uint(x: &Entity, k: &str) -> Option<u32> {
    if let Ok(FieldValue::Unsigned32(v)) = x.get_property(k) {
        Some(*v)
    } else {
        None
    }
}
fn origin(x: &Entity) -> Option<[f32; 3]> {
    let mut pos = [0.; 3];
    for (i, axis) in ["X", "Y", "Z"].iter().enumerate() {
        let key = "CBodyComponent.m_skeletonInstance.m_vecOrigin.m_";
        let Ok(FieldValue::Unsigned16(cell)) = x.get_property(&format!("{key}cell{axis}")) else {
            return None;
        };
        pos[i] = (*cell as f32 - 64.) * 512. + time(x, &format!("{key}vec{axis}"))?;
    }
    Some(pos)
}
/// Distinguish client pickup candidates from the flying, timed CItemXP actor.
/// Do not assume the rendered effect is attached to this network origin.
#[derive(Serialize, Deserialize)]
pub struct Pickup {
    pub subclass: Option<u32>,
    pub moving_to_recipient: Option<bool>,
}
#[derive(Serialize, Deserialize)]
pub struct Actor {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hero_model: Option<appearance::HeroModel>,
    // Measured hero travel hint only. Old recordings indexed without this
    // field cannot distinguish a zero lane from missing data.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub zipline_lane: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pickup: Option<Pickup>,
    // Legacy indices did not retain stream membership for heroes or timed objects.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub in_stream: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unit: Option<crate::npc::Unit>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trooper_history: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub helper_history: Option<HelperHistory>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub patron_phase: Option<u32>,
    pub entity: u32,
    pub serial: u32,
    pub kind: String,
    pub pos: [f32; 3],
    pub hero: Option<u32>,
    pub controller: Option<u32>,
    pub angles: Option<[f32; 2]>,
    pub team: Option<u8>,
    pub hp: Option<i32>,
    pub skull: Option<i32>,
    pub orb: Option<(i32, f32, f32, f32, u32)>,
}
impl Actor {
    pub fn living_hero(&self) -> bool {
        self.kind == "CCitadelPlayerPawn"
            && self.hero.is_some_and(|id| id > 0)
            && self.in_stream != Some(false)
            && self.hp.is_some_and(|v| v > 0)
    }
    // A respawn effect can include an entire hero even at zero health.
    // It may obscure the target, but cannot supply a normal hero label.
    pub fn transitioning_hero(&self) -> bool {
        self.kind == "CCitadelPlayerPawn"
            && self.hero.is_some_and(|id| id > 0)
            && self.in_stream != Some(false)
            && self.hp.is_none_or(|v| v <= 0)
    }
    // The full-size boss and core can reuse the effigy's identity and origin.
    // Keep unverified phases in the scene inventory, never as positive examples.
    pub fn known_form(&self) -> bool {
        if self.kind == "CCitadelPlayerPawn" {
            return self
                .hero_model
                .as_ref()
                .is_some_and(appearance::HeroModel::unchanged);
        }
        self.kind != "CNPC_Boss_Tier3" || self.patron_phase == Some(0)
    }
    // Review eligibility only. Network health is absent on two critter
    // definitions and is always zero on these spell pieces on client 6916.
    // Unknown, dead or stale actors must not get a general exemption.
    pub fn review_candidate(&self) -> bool {
        if self.in_stream == Some(false) || self.unit.as_ref().is_some_and(|u| !u.in_stream) {
            return false;
        }
        if self.hp.is_some_and(|h| h > 0) {
            return true;
        }
        let Some(u) = &self.unit else {
            return false;
        };
        if !u.in_stream
            || u.reason.is_some()
            || u.class.is_none()
            || u.token.is_none()
            || u.model
                .as_deref()
                .and_then(|s| u64::from_str_radix(s, 16).ok())
                .is_none_or(|m| m == 0 || m == u64::MAX)
        {
            return false;
        }
        matches!(
            (
                self.kind.as_str(),
                self.team,
                self.hp,
                u.definition.as_deref()
            ),
            (
                "CNPC_Neutral_Bug",
                Some(4),
                None,
                Some("npc_neutral_bug" | "npc_neutral_bug_rat")
            ) | (
                "CNPC_ChessPiece",
                Some(2 | 3),
                Some(0),
                Some("citadel_chesspiece_bishop" | "citadel_chesspiece_queen")
            )
        )
    }
}
#[derive(Serialize, Deserialize)]
pub struct Frame {
    pub tick: u32,
    pub net: u32,
    pub actors: Vec<Actor>,
}
#[derive(Serialize, Deserialize)]
pub struct Index {
    #[serde(default)]
    pub(crate) play: Option<play::Play>,
    pub demo: String,
    pub match_id: u32,
    pub client: u32,
    #[serde(default)]
    pub pickup_scan: bool,
    pub frames: Vec<Frame>,
    pub pauses: Map<u32, (i32, bool)>,
}
impl Index {
    pub fn needs_hero_models(&self) -> bool {
        self.frames
            .iter()
            .flat_map(|f| &f.actors)
            .any(|a| a.living_hero() && a.hero_model.is_none())
    }
    pub(crate) fn active(&self) -> anyhow::Result<play::Play> {
        self.play
            .context("Re-index with active play boundaries into a fresh directory")
    }
    pub fn seconds(&self, f: &Frame) -> Option<f64> {
        self.play.filter(|p| p.contains(f.tick))?;
        clock(f.net, &self.pauses).map(|t| t as f64 / 64.)
    }
}
pub fn run_with_units(
    input: &Path,
    out: &Path,
    ticks: Vec<u32>,
    stride: u32,
    client: u32,
    units: Option<crate::npc::Catalog>,
) -> anyhow::Result<()> {
    build_index(input, out, ticks, stride, client, units, false).map(|_| ())
}
pub(crate) fn initial_client(input: &Path) -> anyhow::Result<u32> {
    let mut parser = Parser::from_reader(BufReader::new(File::open(input)?))?;
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| parser.run_to_tick(1)))
        .map_err(|_| anyhow::anyhow!("Unrecognized replay preamble"))??;
    Ok(parser.context().game_build())
}

pub(crate) fn build_index(
    input: &Path,
    out: &Path,
    ticks: Vec<u32>,
    stride: u32,
    client: u32,
    units: Option<crate::npc::Catalog>,
    event_evidence: bool,
) -> anyhow::Result<Option<evidence::Report>> {
    index(
        input,
        out,
        ticks,
        stride,
        (client, units),
        event_evidence,
        None,
    )
    .map(|result| result.0)
}

pub(crate) fn index_study(
    study: &crate::install::Study<'_>,
    input: &Path,
    out: &Path,
    ticks: Vec<u32>,
    units: crate::npc::Catalog,
) -> anyhow::Result<motion::Unsupported> {
    index(
        input,
        out,
        ticks,
        0,
        (study.source.client, Some(units)),
        false,
        Some(study),
    )
    .map(|result| result.1)
}

fn index(
    input: &Path,
    out: &Path,
    ticks: Vec<u32>,
    stride: u32,
    (client, units): (u32, Option<crate::npc::Catalog>),
    event_evidence: bool,
    study: Option<&crate::install::Study<'_>>,
) -> anyhow::Result<(Option<evidence::Report>, motion::Unsupported)> {
    ensure!(!out.exists(), "Choose a new index directory");
    let demo = crate::install::sha(input)?;
    let mut p = Parser::from_reader(BufReader::new(File::open(input)?))?;
    let rules = p.register_observer::<play::Rules>();
    let history = p.register_observer::<appearance::History>();
    let evidence = event_evidence.then(|| p.register_observer::<evidence::Messages>());
    let r = p.register_observer::<Study>();
    r.borrow_mut().formats = study.map(|_| Map::new());
    r.borrow_mut().ticks = ticks.into_iter().collect();
    r.borrow_mut().stride = stride;
    r.borrow_mut().units = units;
    let parsed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| p.run_to_end()));
    parsed.map_err(|_| {
        anyhow::anyhow!("Unrecognized replay encoding. Recording held out without writing labels.")
    })??;
    let build = p.context().game_build();
    ensure!(
        build == client,
        "Different replay client {build}. Current client {client}. Quarantine this recording"
    );
    let info = p.replay_info();
    let rate = info.playback_ticks.context("Missing ticks")? as f32
        / info.playback_time.context("Missing duration")?;
    ensure!((rate - 64.).abs() < 0.1, "Unsupported tick rate {rate}");
    let mut s = r.borrow_mut();
    let mid = s.match_id.context("Missing match ID")?;
    ensure!(
        s.missing == 0 && !s.orbs.is_empty(),
        "Unsupported orb schema"
    );
    ensure!(
        s.ticks
            .iter()
            .all(|t| s.frames.iter().any(|f| f.tick == *t)),
        "Requested tick unavailable"
    );
    ensure!(
        s.frames.iter().any(|f| f
            .actors
            .iter()
            .any(|a| a.hero.is_some() && a.angles.is_some())),
        "Missing player data"
    );
    let mut launches = vec![];
    let mut shortened = 0;
    for (&(entity, serial, id), l) in &s.orbs {
        ensure!(
            !l.unstable && 0. < l.start && l.start <= l.open && l.open < l.close,
            "Unstable launch"
        );
        let a = clock(l.first, &s.pauses).context("Pause at launch")?;
        let b = clock(l.last, &s.pauses).context("Pause at last update")?;
        ensure!(
            (0..=1).contains(&(a - (l.start * 64.).round() as i64)),
            "Clock disagreement"
        );
        if (b as f64) < l.close as f64 * 64. {
            shortened += 1;
        }
        launches.push(serde_json::json!({"entity":entity,"serial":serial,"launch":id,"start":l.start,"open":l.open,"close":l.close,"subclass":l.class,"first_net":l.first,"last_net":l.last}));
    }
    if !s.helpers.is_empty() {
        let helpers = std::mem::take(&mut s.helpers);
        for f in &mut s.frames {
            for a in f
                .actors
                .iter_mut()
                .filter(|a| a.kind == "CNPC_FamiliarHelper")
            {
                a.helper_history = helper_history(&helpers, f.tick, a.entity, a.serial);
            }
        }
    }
    history.borrow().fill(&mut s.frames);
    let index = Index {
        play: Some(rules.borrow().finish(mid)?),
        demo,
        match_id: mid,
        client: build,
        pickup_scan: s.units.is_some(),
        frames: std::mem::take(&mut s.frames),
        pauses: s.pauses.clone(),
    };
    ensure!(
        index.demo == crate::install::sha(input)?,
        "Recording changed"
    );
    let parent = out
        .parent()
        .filter(|x| !x.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    std::fs::create_dir_all(parent)?;
    let stage = tempfile::tempdir_in(parent)?;
    if let Some(registry) = &s.units {
        let matches = match study {
            Some(study) => {
                study.check()?;
                registry.source == study.source
            }
            None => registry.source == crate::install::identity()?.1,
        };
        ensure!(
            registry.source.client == build && matches,
            "NPC definitions changed during indexing"
        );
        crate::write(&stage.path().join("npcs.json"), &registry.report(&index))?;
    }
    let evidence = evidence
        .map(|r| std::mem::take(&mut *r.borrow_mut()).finish(&s, &index))
        .transpose()?;
    if let Some(report) = &evidence {
        crate::write(&stage.path().join("event-evidence.json"), report)?;
    }
    crate::write(&stage.path().join("launches.json"), &launches)?;
    crate::write(&stage.path().join("index.json"), &index)?;
    std::fs::rename(stage.path(), out)?;
    println!(
        "Match {mid}, {build}, {} snapshots, {} launches, {shortened} end early, {} skulls",
        index.frames.len(),
        launches.len(),
        s.skulls.len()
    );
    Ok((evidence, s.formats.take().unwrap_or_default()))
}
#[test]
fn pause_intervals() {
    let p = Map::from([(1, (0, false)), (6, (0, true)), (15, (9, false))]);
    assert_eq!(clock(0, &p), None);
    assert_eq!(clock(5, &p), Some(5));
    assert_eq!(clock(8, &p), None);
    assert_eq!(clock(15, &p), Some(6));
}
