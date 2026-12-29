//! The game's client replay events and its original local-only end-of-frame callbacks.
use super::{ffi::*, player::World, start::Runtime, surface::shown};
use anyhow::{Result, ensure};
use std::collections::BTreeSet;

#[repr(align(16))]
struct Event([u8; 144]);
impl Event {
    fn new() -> Self {
        Self([0; 144])
    }
}

macro_rules! event{
    ($payload:ident, $world:expr,$rva:expr $(,$t:ty=>$value:expr)* $(,)?)=>{
        let mut $payload=Event::new();
        let data=out(&mut $payload.0);
        ensure!(call!($world.player.rt.base+$rva,P,P=>data,P=>$world.ctx() $(,$t=>$value)*)==data,"Invalid client event");
    }
}
trait Snapshot {
    fn before(&self) -> Option<[u8; 144]> {
        None
    }
}
impl Snapshot for Event {
    fn before(&self) -> Option<[u8; 144]> {
        Some(self.0)
    }
}
impl Snapshot for bool {}
impl Snapshot for i32 {}
impl World<'_> {
    fn dispatch<T: Snapshot>(&self, rva: P, payload: &mut T, expected: &str) -> Result<()> {
        let p = &self.player;
        let base = p.rt.base;
        let token = ptr(base + rva);
        ensure!(
            token != 0 && cstring(ptr(base + rva + 8))? == expected,
            "Unregistered event {expected}"
        );
        let input = if self.monitor.enabled() {
            payload.before()
        } else {
            None
        };
        ensure!(
            call!(base+0x46b20,B,P=>p.dispatcher,P=>out(payload),P=>0,P=>token)
                && !shown(p.rt.target()?.hwnd),
            "Client stopped during {expected}"
        );
        self.monitor.accepted(expected, input, p)
    }
    fn advance_event(&self) -> Event {
        let mut event = Event::new();
        event.0[..40].copy_from_slice(&copy::<40>(self.ctx()));
        event.0[40..42].fill(1);
        event
    }
    pub fn simulate(&self, interval: f32, advance_effects: bool) -> Result<()> {
        let tick = self.sync_recording()?;
        self.advance_recording(tick, true, interval, advance_effects)
    }
    pub fn sync_recording(&self) -> Result<I> {
        let p = &self.player;
        let base = p.rt.base;
        p.verify()?;
        ensure!(slot(p.local, 75) == base + 0x67010, "Tick binding changed");
        let synced = method!(p.local,75,I,I=>int(p.local+0x3a0),I=>0);
        ensure!(synced as u32 == p.tick(), "Clock mismatch");
        Ok(synced)
    }
    pub fn advance_recording(
        &self,
        tick: I,
        elapsed: bool,
        interval: f32,
        advance_effects: bool,
    ) -> Result<()> {
        let p = &self.player;
        p.verify()?;
        let base = p.rt.base;
        let ns = p.rt.host.get("NetworkClientService_001")?;
        let mut advance = self.advance_event();
        write(
            &mut advance.0,
            48,
            [tick, 0, 1, method!(ns, 57, I) + I::from(elapsed)],
        );
        self.dispatch(0x5b88b0, &mut advance, "EventClientAdvanceTick_t")?;
        let mut sim = self.advance_event();
        self.dispatch(0x5b9410, &mut sim, "EventClientPreSimulate_t")?;
        self.dispatch(0x5b9480, &mut sim, "EventClientSimulate_t")?;
        self.dispatch(0x5b91e0, &mut sim, "EventClientPostSimulate_t")?;
        self.dispatch(0x5b8920, &mut advance, "EventClientPostAdvanceTick_t")?;
        ensure!(
            ptr(base + 0x62f858) == p.rt.host.get("Source2ClientPrediction001")?,
            "Prediction not registered"
        );
        p.verify()?;
        ensure!(
            slot(p.local, 25) == base + 0x659d0,
            "Invalid playback routine"
        );
        if advance_effects {
            self.replay_frame(interval)?;
        } else {
            self.simulate_frame(interval)?;
        }
        ensure!(!flag(ns + 0x6a), "Pending client change");
        Ok(())
    }
    pub fn replay_fraction(&self, phase: f32) -> Result<()> {
        let p = &self.player;
        p.verify()?;
        ensure!(
            matches!(phase, 0. | 0.5)
                && slot(p.local, 73) == p.rt.base + 0x6a020
                && slot(p.local, 74) == p.rt.base + 0x6a030,
            "Unsupported replay interpolation"
        );
        if self.trial.demo_timer() {
            let result = self
                .timing
                .get()
                .and_then(|t| t.demo)
                .ok_or_else(|| anyhow::anyhow!("No timer step"))?;
            ensure!(
                result.fraction == phase
                    && float(p.local + 0x2c355c) == result.fraction
                    && float(p.local + 0x2c3560) == result.command_fraction
                    && float(p.local + 0x2c3564) == 1. / 128.,
                "Incorrect native fractions at {phase}: {result:?}"
            );
            return self.monitor.incoming(p);
        }
        method!(p.local,73,(),f32=>phase);
        method!(p.local,74,(),f32=>phase);
        if self.trial.flow() {
            ensure!(
                slot(p.local, 11) == p.rt.base + 0x5d670,
                "Missing frame interval"
            );
            let dt = self
                .timing
                .get()
                .ok_or_else(|| anyhow::anyhow!("No local time"))?
                .duration;
            method!(p.local,11,(),f32=>dt);
        }
        self.monitor.incoming(p)
    }
    pub fn replay_frame(&self, elapsed: f32) -> Result<()> {
        let p = &self.player;
        p.verify()?;
        ensure!(
            ptr(p.rt.client.loop_state) == p.local + 0x90
                && slot(p.local, 11) == p.rt.base + 0x5d670
                && slot(p.local, 25) == p.rt.base + 0x659d0,
            "Invalid local replay clock"
        );
        if self.trial.flow() {
            ensure!(
                float(p.local + 0x2c3564) == 1. / 128.,
                "Lost frame interval"
            );
        } else {
            method!(p.local,11,(),f32=>elapsed);
        }
        self.simulate_frame(elapsed)?;
        ensure!(
            float(p.local + 0xc4) == elapsed,
            "Client effect clock drifted ({} vs {elapsed})",
            float(p.local + 0xc4)
        );
        Ok(())
    }
    pub fn simulate_frame(&self, interval: f32) -> Result<()> {
        let real = self.timing.get().map_or(interval, |t| t.elapsed as f32);
        event!(simulate,self,0x21d660,f32=>real,f32=>self.timing.get().map_or_else(||self.monitor.duration(interval),|t|t.duration),B=>false);
        self.dispatch(0x5b8d80, &mut simulate, "EventClientFrameSimulate_t")
    }
    fn time(&self) -> f32 {
        float(self.player.local + 0xc0)
    }
    pub fn pre_output(&self, step: I, interval: f32) -> Result<()> {
        let timing = self.timing.get();
        let dt = f64::from(timing.map_or(interval, |t| t.duration));
        let elapsed = timing.map_or(dt, |t| t.elapsed);
        ensure!(
            timing.is_none_or(|t| t.number == step + 1),
            "Output frame number shifted"
        );
        let fraction_seconds = timing
            .and_then(|t| t.demo)
            .map_or(0., |part| part.remainder);
        event!(time,self,0x21d500,I=>step+1,f64=>elapsed,f64=>self.time().into(),f64=>dt,f64=>dt,f64=>self.monitor.fixed_interval(dt),f64=>fraction_seconds);
        self.dispatch(0x5b85a0, &mut time, "EventSetTime_t")?;
        event!(pre,self,0x21d590,f64=>self.time().into(),f64=>dt,f64=>dt,f32=>elapsed as f32,B=>false);
        self.dispatch(0x5b83e0, &mut pre, "EventClientPreOutput_t")?;
        self.dispatch(
            0x5b8290,
            &mut pre,
            "EventClientPreOutputParallelWithServer_t",
        )
    }
    pub fn change_thread(&self, mut active: bool) -> Result<()> {
        self.dispatch(
            0x5b8300,
            &mut active,
            "EventClientSceneSystemThreadStateChange_t",
        )
    }
    pub fn output(&self, interval: f32) -> Result<()> {
        self.change_thread(true)?;
        let timing = self.timing.get();
        let elapsed = timing.map_or(interval, |t| t.elapsed as f32);
        let duration = timing.map_or(interval, |t| t.duration);
        event!(frame,self,0x21d5e0,f32=>self.time(),f32=>elapsed,f32=>duration,B=>false);
        self.dispatch(0x5b8df0, &mut frame, "EventClientOutput_t")?;
        event!(post,self,0x21d620,f64=>self.time().into(),f32=>duration,f32=>duration,B=>false);
        self.dispatch(0x5b8e60, &mut post, "EventClientPostOutput_t")
    }
    pub fn advance_without_drawing(&self) -> Result<()> {
        self.dispatch(0x5b8d10, &mut 0i32, "EventClientAdvanceNonRenderedFrame_t")
    }
}
const FRAME_SLOT: P = 48;
const FRAME_LISTENERS: [&str; 9] = [
    "CCitadelVScriptGameSystem@@",
    "CBodyGameSystem@@",
    "CPhysicsGameSystem@@",
    "CSparseShadowTreeGameSystem@@",
    "CGameJobSystem@@",
    "CSpawnGroupMgrGameSystem@@",
    "C_Peer2PeerInit@@",
    "CCitadelClientGCSystem@@",
    "CCitadelSteamInputHandler@@",
];
fn local_clients(entries: &[(String, P)]) -> Result<Vec<usize>> {
    let names: BTreeSet<_> = entries.iter().map(|(name, _)| name.as_str()).collect();
    let pointers: BTreeSet<_> = entries.iter().map(|(_, object)| *object).collect();
    ensure!(
        names == BTreeSet::from(FRAME_LISTENERS)
            && names.len() == entries.len()
            && pointers.len() == names.len()
            && !pointers.contains(&0),
        "Unrecognized frame listeners"
    );
    Ok(entries
        .iter()
        .enumerate()
        .filter(|(_, r)| FRAME_LISTENERS[..6].contains(&r.0.as_str()))
        .map(|(i, _)| i)
        .collect())
}
impl Runtime {
    pub fn end_frame(&self, interval: f32) -> Result<()> {
        let c = &self.client;
        ensure!(
            (49..=256).contains(&int(c.system_event_count))
                && int(c.boundary_index) == FRAME_SLOT as i32,
            "Frame boundary registration changed"
        );
        let table = ptr(c.system_event_table);
        ensure!(table != 0, "Client event table unavailable");
        let entry = table + FRAME_SLOT * 24;
        let data = ptr(entry + 8);
        let count = int(entry);
        ensure!(
            count as usize == FRAME_LISTENERS.len() && data != 0,
            "Unexpected frame listener count"
        );
        let registered: Vec<_> = (0..count as usize)
            .map(|i| {
                let obj = ptr(data + 8 * i);
                Ok((self.class_id(obj)?, obj))
            })
            .collect::<Result<_>>()?;
        let render = self.host.get("RenderService_001")?;
        ensure!(render == self.base + 0x8b4670, "Unexpected render service");
        let client = self.host.module("client")?;
        for i in local_clients(&registered)? {
            let (name, obj) = &registered[i];
            ensure!(
                ptr(c.system_event_table) == table
                    && int(entry) == count
                    && ptr(entry + 8) == data
                    && ptr(data + 8 * i) == *obj
                    && self.class_id(*obj)? == *name
                    && (client.base + 1..client.base + client.len)
                        .contains(&slot(*obj, FRAME_SLOT)),
                "Frame listener changed during rendering"
            );
            method!(*obj,FRAME_SLOT,(),P=>at(&interval));
        }
        call!(self.base+0x1e62f0,(),P=>render,P=>at(&interval));
        Ok(())
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_known_local_callbacks_in_registration_order() {
        let mut entries: Vec<_> = FRAME_LISTENERS
            .iter()
            .rev()
            .enumerate()
            .map(|(i, n)| (n.to_string(), i + 1))
            .collect();
        assert_eq!(local_clients(&entries).unwrap(), [3, 4, 5, 6, 7, 8]);
        entries[0].0 = String::from("unknown");
        assert!(local_clients(&entries).is_err());
        entries[0] = (FRAME_LISTENERS[8].to_string(), 2);
        assert!(local_clients(&entries).is_err());
    }
}
