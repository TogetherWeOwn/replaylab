//! Observe only the entities the offline client has reconstructed for the requested tick.
use super::{
    Shot,
    ffi::*,
    plan::{Subject, confirm_pose},
    player::{Player, World},
    start::Runtime,
    surface::shown,
};
use anyhow::{Result, ensure};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::ffi::CStr;

#[derive(Debug)]
pub(crate) struct Held(pub String);
impl std::fmt::Display for Held {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for Held {}

pub(super) fn require_view(ok: bool, reason: impl Into<String>) -> Result<()> {
    if !ok {
        return Err(Held(reason.into()).into());
    }
    Ok(())
}
pub(super) struct Members([u64; 256]);
impl Members {
    pub(super) fn has(&self, idx: u16) -> bool {
        self.0
            .get(usize::from(idx / 64))
            .is_some_and(|&n| n & (1u64 << (idx % 64)) != 0)
    }
    pub fn indices(&self) -> impl Iterator<Item = u16> + '_ {
        self.0.iter().enumerate().flat_map(|(n, &word)| {
            let mut left = word;
            std::iter::from_fn(move || {
                if left == 0 {
                    return None;
                }
                let id = (n as u16) * 64 + left.trailing_zeros() as u16;
                left &= left - 1;
                Some(id)
            })
        })
    }
}
pub(super) struct Entity {
    pub obj: P,
    pub serial: u32,
    pub label: Vec<u8>,
}
impl Player<'_> {
    pub fn members(&self) -> Result<Members> {
        let tick = self.tick();
        let frame = call!(self.rt.base+0x52780,P,P=>self.local+0x2c1460,u32=>tick,B=>true);
        ensure!(
            frame != 0 && ptr(frame) == self.rt.base + 0x4dd020 && read::<u32>(frame + 8) == tick,
            "Missing current network frame"
        );
        Ok(Members(read(frame + 0x20)))
    }
    pub fn entity(&self, idx: u16) -> Result<Entity> {
        ensure!(idx < 16384, "Entity outside recorded frame");
        let block = ptr(self.entities + 16 + usize::from(idx / 512) * 8);
        ensure!(block != 0, "Missing entity block");
        let identity = block + 112 * usize::from(idx % 512);
        let obj = ptr(identity);
        let handle = read::<u32>(identity + 16);
        ensure!(
            obj != 0 && handle & 32767 == u32::from(idx) && ptr(obj + 16) == identity,
            "Invalid entity slot"
        );
        let serial = (handle >> 15).wrapping_sub(read::<u32>(identity + 0x30) & 1) & 0x1ffff;
        let name = ptr(identity + 32);
        let label = if name == 0 {
            Vec::new()
        } else {
            let bytes = unsafe { CStr::from_ptr(name as S) }.to_bytes();
            bytes[..128.min(bytes.len())].to_vec()
        };
        Ok(Entity { obj, serial, label })
    }
    pub fn actor(&self, subject: &Subject, ready: bool) -> Result<(P, Value)> {
        let id = subject.entity;
        let transient = subject.event.is_some();
        let check = |ok: bool, msg: &str| -> Result<()> {
            if transient {
                return require_view(ok, format!("Subject #{id}: {msg}"));
            }
            ensure!(ok, "Subject #{id}: {msg}");
            Ok(())
        };
        if let Some(event) = &subject.event {
            check(
                (self.relative(), self.tick()) == (event.tick, event.engine_tick),
                "event clock mismatch",
            )?;
        }
        check(self.members()?.has(id), "missing at requested tick")?;
        let Entity { obj, serial, label } = self.entity(id)?;
        check(serial == subject.serial, "slot reused")?;
        let node = ptr(obj + 0x330);
        check(node != 0 && ptr(node + 0x30) == obj, "missing scene node")?;
        if !transient {
            let rc = ptr(obj + 0x338);
            check(rc != 0, "missing render component")?;
            if ready {
                let model = ptr(node + 0x1e0);
                check(
                    model != 0
                        && ptr(model) != 0
                        && flag(rc + 0xa8)
                        && flag(rc + 0x58)
                        && !flag(node + 0x103)
                        && int(obj + 0x528) & 0x20 == 0,
                    "no drawable pose",
                )?;
            }
        }
        let xyz = read::<[f32; 3]>(node + 0xc8).map(f64::from);
        ensure!(
            xyz.iter().all(|n| n.is_finite()),
            "Invalid scene coordinates"
        );
        let mut meta = json!({"entity":id,"serial":serial,"type":std::str::from_utf8(&label)?,"scene_origin":xyz,"packet_origin":subject.origin});
        if let Some(event) = &subject.event {
            let class = self.rt.class_id(obj)?;
            let expected = match event.identity.as_str() {
                "orb_window" | "orb_closed" => "CItemXP",
                "deadhead" => "CNecro_HauntingSkullEntity",
                _ => anyhow::bail!("Unknown event class"),
            };
            check(
                class == format!("{expected}@@") || class == format!("C_{}@@", &expected[1..]),
                "wrong event class",
            )?;
            if label.is_empty() {
                meta["type"] = json!(class);
            }
            meta["event_class"] = json!(class);
            meta["identity"] = json!(event.identity);
        }
        Ok((obj, meta))
    }
    pub fn identities(&self) -> Result<(usize, String)> {
        let mut hash = Sha256::new();
        let mut count = 0;
        for i in self.members()?.indices() {
            let e = self.entity(i)?;
            hash.update(u32::from(i).to_le_bytes());
            hash.update(e.serial.to_le_bytes());
            hash.update((e.label.len() as u32).to_le_bytes());
            hash.update(e.label);
            count += 1;
        }
        Ok((count, format!("{:x}", hash.finalize())))
    }
}
impl Runtime {
    pub fn class_id(&self, obj: P) -> Result<String> {
        ensure!(obj != 0, "Missing client object");
        let vt = ptr(obj);
        for name in [
            "client",
            "engine2",
            "scenesystem",
            "worldrenderer",
            "rendersystemdx11",
            "materialsystem2",
        ] {
            let module = self.host.module(name)?;
            let base = module.base;
            let end = base + module.len;
            if !(base + 8..end).contains(&vt) {
                continue;
            }
            let col = ptr(vt - 8);
            if (base + 1..end - 24).contains(&col)
                && int(col) == 1
                && base + read::<u32>(col + 20) as P == col
            {
                let start = base + read::<u32>(col + 12) as P + 16;
                ensure!(start < end, "Unexpected class name");
                let len = 65.min(end - start);
                let bytes = unsafe { std::slice::from_raw_parts(start as *const u8, len) };
                let name = bytes.split(|&v| v == 0).next().unwrap_or_default();
                return Ok(String::from_utf8_lossy(name.get(4..).unwrap_or_default()).into_owned());
            }
            return Ok(format!("{name} {:#x}", vt - base));
        }
        Ok("unknown".to_owned())
    }
}
#[derive(Clone, Copy)]
pub(super) struct Observer {
    pawn: P,
    service: P,
}
pub(super) type Camera = [f64; 7];
impl Observer {
    pub fn new(p: &Player, shot: &Shot) -> Result<Self> {
        let c = &p.rt.client;
        let pawn = call!(c.local_pawn,P,I=>0);
        ensure!(
            pawn != 0
                && ptr(pawn) == c.observer_pawn_type
                && p.rt.class_id(pawn)? == "C_CitadelObserverPawn@@",
            "No replay observer"
        );
        let service = ptr(pawn + 0xe98);
        ensure!(
            service != 0 && ptr(service) == c.observer_services_type && ptr(service + 0x38) == pawn,
            "Invalid observer service"
        );
        ensure!(ptr(c.director + 8) != 0, "Spectator director unavailable");
        call!(c.select_director,(),P=>c.director,I=>-1,B=>false);
        ensure!(
            !flag(ptr(c.director + 8) + 0x58),
            "Automatic camera enabled"
        );
        let (target, info) = p.actor(&shot.hero, false)?;
        ensure!(
            info["type"] == "player"
                && method!(service,41,B,P=>target)
                && method!(service,35,B,P=>target)
                && method!(service, 32, P) == target,
            "No initial observer view"
        );
        Ok(Self { pawn, service })
    }
    pub fn roam(&self, rt: &Runtime, pose: [f64; 6]) -> Result<()> {
        let Self { pawn, service } = *self;
        let c = &rt.client;
        if method!(service, 30, I) != 4 {
            ensure!(method!(service,38,B,I=>4), "Observer free view unavailable");
        }
        ensure!(
            method!(service, 30, I) == 4 && ptr(pawn) == c.observer_pawn_type,
            "Observer not roaming"
        );
        let controller = call!(c.observer_controller,P,P=>service);
        ensure!(
            controller != 0 && call!(c.controller_pawn,P,P=>controller) == pawn,
            "Inactive roaming spectator"
        );
        let [x, y, z, rx, ry, rz] = pose.map(|v| v as f32);
        let point = [x, y, z];
        let angle = [rx, ry, rz];
        call!(c.set_abs_origin,(),P=>pawn,P=>at(&point));
        call!(c.set_abs_angles,(),P=>pawn,P=>at(&angle));
        let mut slots = [-1i32, 0, 0, 0];
        let slot = out(&mut slots);
        ensure!(
            call!(c.observer_slot,P,P=>pawn,P=>slot) == slot && slots[0] == 0,
            "Invalid primary slot"
        );
        let input = ptr(c.input_service);
        ensure!(input != 0 && ptr(input) != 0, "Missing camera input");
        call!(c.set_view_angles,(),P=>input,I=>slots[0],P=>at(&angle));
        let tracker = call!(c.camera_tracker,P,I=>-1);
        ensure!(tracker != 0, "Missing camera tracker");
        let camera = call!(c.current_camera,P,P=>tracker);
        if camera != 0 {
            call!(c.set_camera_angles,(),P=>camera,P=>at(&angle),f32=>0.0);
        }
        Ok(())
    }
    pub fn camera(&self, world: &World, shot: &Shot, follow: Option<(u32, u8)>) -> Result<Camera> {
        let p = &world.player;
        let view = self.checked_view(world, shot, follow)?;
        ensure!(
            read::<u32>(p.local + 0x3a0) == p.tick(),
            "Camera still simulating"
        );
        Ok(view)
    }
    pub(super) fn approach_camera(&self, world: &World, shot: &Shot, step: u32) -> Result<Camera> {
        ensure!(shot.tick == 9202 && step < 550, "Unexpected moving camera");
        let p = &world.player;
        let view = self.checked_view(world, shot, None)?;
        let recorded = shot.engine_tick - 275 + (step + 1) / 2;
        let simulated = recorded + u32::from(step % 2 == 0);
        let phase = if step % 2 == 1 && step != 549 {
            0.5
        } else {
            0.
        };
        let now = read::<u32>(p.local + 0x3a0);
        let time = float(p.local + 0xc0) * 64.;
        let delta = float(p.local + 0xc4);
        ensure!(
            p.tick() == recorded
                && now == simulated
                && time == simulated as f32 + phase
                && delta == if step == 549 { 0. } else { 1. / 128. },
            "Camera at {step} requires {recorded}/{simulated}+{phase}, saw {}/{now} at {time} with delta {delta}",
            p.tick()
        );
        Ok(view)
    }
    fn checked_view(
        &self,
        world: &World,
        shot: &Shot,
        follow: Option<(u32, u8)>,
    ) -> Result<Camera> {
        let Self { pawn, service } = *self;
        let p = &world.player;
        let rt = p.rt;
        let c = &rt.client;
        let surface = rt.target()?;
        let owner = ptr(c.view_owner);
        ensure!(owner != 0 && ptr(owner) != 0, "Missing view owner");
        let setup = method!(owner,6,P,I=>-1);
        ensure!(setup != 0 && !shown(surface.hwnd), "View unavailable");
        let [near, far] = read::<[f32; 2]>(setup + 0x4c4);
        let [x, y, z] = read::<[f32; 3]>(setup + 0x4a0);
        let [rx, ry, rz] = read::<[f32; 3]>(setup + 0x4b8);
        let fov = float(setup + 0x498);
        let values = [x, y, z, rx, ry, rz, fov].map(f64::from);
        let (w, h) = (surface.width as u32, surface.height as u32);
        ensure!(
            values.iter().all(|v| v.is_finite())
                && near > 0.0
                && near < far
                && far.is_finite()
                && fov > 0.
                && fov < 179.
                && read::<[u32; 4]>(setup + 0x430) == [w, w, h, h],
            "Invalid clip or viewport"
        );
        let mode = method!(service, 30, I);
        let target = method!(service, 32, P);
        ensure!(
            rt.class_id(pawn)? == "C_CitadelObserverPawn@@"
                && call!(c.local_pawn,P,I=>0) == pawn
                && ptr(pawn) == c.observer_pawn_type,
            "Inactive replay observer"
        );
        if let Some((hero, team)) = follow {
            let (player, meta) = p.actor(&shot.hero, false)?;
            require_view(
                mode == 2
                    && target == player
                    && meta["type"] == "player"
                    && rt.class_id(player)? == "C_CitadelPlayerPawn@@"
                    && read::<u32>(player + 0x1640) == hero
                    && byte(player + 0x3ef) == team,
                "Observer lost the selected hero",
            )?;
            let origin = super::plan::vector::<3>(&meta["scene_origin"])?;
            require_view(
                values[..3].iter().any(|&v| v != 0.)
                    && values
                        .iter()
                        .zip(origin)
                        .map(|(a, b)| (a - b).powi(2))
                        .sum::<f64>()
                        < 1024. * 1024.,
                "Unsettled follow camera",
            )?;
        } else {
            ensure!(mode == 4 && target == 0, "Inactive roaming spectator");
            confirm_pose(&values, &shot.pose)?;
        }
        ensure!(
            !flag(ptr(c.director_state) + 0x58),
            "Client changed spectator director"
        );
        ensure!(!flag(ptr(c.loop_state) + 0x40), "Camera still simulating");
        p.verify()?;
        Ok(values)
    }
}
fn presentation_tick(tick: u32, phase: f32) -> Option<u32> {
    match phase {
        0. => Some(tick),
        0.5 => tick.checked_add(1),
        _ => None,
    }
}

pub(super) fn completed(
    world: &World,
    camera: Camera,
    interval: f64,
    mode: I,
    phase: f32,
) -> Result<Value> {
    let p = &world.player;
    let target = read::<[f32; 7]>(world.session + 0x1180).map(f64::from);
    let time = read::<f64>(world.session + 0x3360);
    let tick = p.tick();
    let first = read::<u32>(p.local + 0x3a0);
    let second = read::<u32>(ptr(p.rt.client.loop_state) + 0x44);
    let client = f64::from(float(p.local + 0xc0)) / interval;
    let session = time / interval;
    ensure!(
        camera == target
            && first == tick
            && Some(second) == presentation_tick(tick, phase)
            && client == f64::from(tick) + f64::from(phase)
            && session == client
            && read::<u32>(p.demo + 0x22c) == p.relative(),
        "Frame and view disagree at {tick}+{phase} (first {first}, second {second}, client {client}, session {session})"
    );
    Ok(
        json!({"tick":p.relative(),"engine_tick":tick,"clocks":[first,second,client,session],"camera":camera,"session_camera":target,"observer_mode":mode}),
    )
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn membership_includes_upper_boundary() {
        let mut set = Members([0; 256]);
        set.0[0] = 0x8000000000000001;
        set.0[1] = 1;
        set.0[255] = 1 << 63;
        assert_eq!(set.indices().collect::<Vec<_>>(), [0, 63, 64, 16383]);
        assert!(set.has(16383));
        assert!(!set.has(16384));
        assert!(!set.has(1));
    }
}

#[test]
fn presentation_counter_rounds_only_at_a_half_step() {
    assert_eq!(presentation_tick(12722, 0.), Some(12722));
    assert_eq!(presentation_tick(12722, 0.5), Some(12723));
    assert_eq!(presentation_tick(12723, 0.5), Some(12724));
    assert_eq!(presentation_tick(u32::MAX, 0.5), None);
    assert_eq!(presentation_tick(12722, 0.25), None);
    assert_eq!(presentation_tick(12722, f32::NAN), None);
}
