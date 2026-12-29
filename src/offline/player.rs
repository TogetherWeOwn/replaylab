//! Drive only the client's local DEMO channel. Validate the map, clock and every seek.
use super::{Recording, Shot, ffi::*, host::RS, stage, start::Runtime, surface::shown};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::ffi::{CStr, CString};
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::time::{Duration, Instant};

pub(super) const WARMUP: u32 = 8;
const NETWORK: &str = "NetworkClientService_001";
const GAME: &str = "Source2Client002";
const RESOURCES: &str = "GameResourceServiceClientV001";
const RENDER: &str = "RenderService_001";
#[repr(C)]
struct Jobs {
    vtable: P,
    append: P,
    root: P,
    count: usize,
}

unsafe extern "system" fn enqueue(sink: *mut Jobs, job: P) {
    let jobs = unsafe { &mut *sink };
    jobs.count += 1;
    jobs.root = job;
}

fn prerequisites(rt: &Runtime, path: &Path, level: &str) -> Result<(Box<Jobs>, [P; 6])> {
    let ns = rt.host.get(NETWORK)?;
    let tier = rt.host.module("tier0")?;
    let demo = CString::new(path.to_str().context("Unsupported replay path")?)?;
    let level = CString::new(level)?;
    let new = tier.symbol(c"?FromString@KeyValues@@SAPEAV1@PEBD0PEAPEBD@Z")?;
    let kv = call!(new,P,S=>c"Game".as_ptr(),S=>c"".as_ptr(),P=>0);
    ensure!(kv != 0, "Missing game metadata service");
    let set = tier.symbol(c"?SetString@KeyValues@@QEAAXPEBD0@Z")?;
    for (key, value) in [
        (c"mode", c"remoteclient"),
        (c"levelname", level.as_c_str()),
        (c"demofile", demo.as_c_str()),
    ] {
        call!(set,(),P=>kv,S=>key.as_ptr(),S=>value.as_ptr());
    }
    let mut sink = Box::new(Jobs {
        vtable: 0,
        append: enqueue as *const () as P,
        root: 0,
        count: 0,
    });
    sink.vtable = at(&sink.append);
    method!(ns,25,(),I=>2,S=>c"GameSessionManifest".as_ptr(),S=>demo.as_ptr(),B=>false,P=>out(&mut *sink),P=>kv);
    let root = ptr(ns + 0x98);
    ensure!(
        root != 0 && sink.count == 1 && sink.root == root && ptr(root) == rt.base + 0x522068,
        "Unexpected client manifest"
    );
    let count = read::<u16>(root + 0x2e);
    let mut idx = read::<u16>(root + 0x28);
    let rows = ptr(root + 0x20);
    ensure!(count == 6 && rows != 0, "Unexpected startup sequence");
    let mut jobs = [0; 6];
    for (i, expected) in [0x522220, 0x522300, 0x5221c8, 0x522160, 0x522128, 0x522290]
        .into_iter()
        .enumerate()
    {
        ensure!(idx < count, "Unexpected client startup order");
        let row = rows + 40 * usize::from(idx);
        let job = ptr(row);
        ensure!(
            job != 0 && !jobs.contains(&job) && ptr(job) == rt.base + expected,
            "Unexpected demo prerequisite"
        );
        jobs[i] = job;
        idx = read(row + 0x22);
    }
    ensure!(idx == u16::MAX, "Unexpected extra startup task");
    Ok((sink, jobs))
}

fn index(client: P, demo: P, recording: &Recording) -> Result<Value> {
    let count = int(client + 0x188);
    let stream = ptr(client + 0x190);
    ensure!(
        count >= 0
            && count as u64 <= u64::from(recording.last_tick) * 128
            && (count == 0 || stream != 0),
        "Invalid ability index"
    );
    let mut hash = Sha256::new();
    for i in 0..count as usize {
        let row = stream + 24 * i;
        let name = ptr(row + 16);
        let bytes = if name == 0 {
            &[][..]
        } else {
            unsafe { CStr::from_ptr(name as S) }.to_bytes()
        };
        ensure!(bytes.len() <= 256, "Ability name too long");
        hash.update(copy::<12>(row));
        hash.update((bytes.len() as u32).to_le_bytes());
        hash.update(bytes);
    }
    let snapshots = int(demo + 0x18a8);
    let rows = ptr(demo + 0x18b0);
    ensure!(
        snapshots as usize == recording.snapshots.len() && rows != 0,
        "Invalid snapshot count"
    );
    for (n, &(tick, offset)) in recording.snapshots.iter().enumerate() {
        ensure!(
            read::<[u32; 2]>(rows + 8 * n) == [tick, offset],
            "Engine seek points differ from the recording"
        );
    }
    Ok(
        json!({"snapshots":snapshots,"abilities":count,"ability_sha256":format!("{:x}",hash.finalize())}),
    )
}

fn deliver_next(
    build: (u64, u32),
    local: P,
    demo: P,
    loop_state: P,
    deliver: impl FnOnce() -> Result<()>,
) -> Result<()> {
    if build != (27678042, 6965) {
        return deliver();
    }
    let previous = int(local + 0x3a4);
    let interval = float(local + 0xe4);
    ensure!(
        int(local + 0x244) == -1
            && int(local + 0x238) == 6
            && int(demo + 0x208) == -1
            && ptr(loop_state) == local + 0x90
            && !flag(local + 0x2a5)
            && (0..I::MAX).contains(&previous)
            && int(local + 0x254) == previous,
        "Missing preceding DEMO tick"
    );
    // The packet handler subtracts this tick before the frame update replaces its interval.
    unsafe { ((local + 0x2c356c) as *mut I).write_unaligned(previous) };
    deliver()?;
    ensure!(
        int(local + 0x3a4) == previous + 1 && float(local + 0xc4) == interval,
        "Unexpected DEMO packet interval after tick {previous}"
    );
    Ok(())
}

pub(super) struct Player<'a> {
    pub rt: &'a Runtime,
    jobs: [P; 6],
    _sink: Box<Jobs>,
    pub local: P,
    pub channel: P,
    pub dispatcher: P,
    pub entities: P,
    pub demo: P,
    pub metadata: Value,
}
impl<'a> Player<'a> {
    pub fn tick(&self) -> u32 {
        read(self.local + 0x254)
    }
    pub fn relative(&self) -> u32 {
        self.tick().wrapping_sub(read(self.demo + 0x200))
    }
    pub fn verify(&self) -> Result<()> {
        ensure!(
            ptr(self.rt.base + 0x5ba440) == self.demo
                && method!(self.demo, 11, B)
                && ptr(self.local + 0xf0) == self.channel,
            "Lost replay"
        );
        let tag = ptr(self.channel + 0x8fb0);
        ensure!(
            tag != 0 && copy::<5>(tag) == *b"DEMO\0",
            "The client is not playing a local recording"
        );
        Ok(())
    }
    fn packet(&self) -> Result<P> {
        self.verify()?;
        Ok(method!(self.demo, 22, P))
    }
    fn deliver(&self, packet: P) -> Result<()> {
        self.verify()?;
        ensure!(
            packet != 0
                && ptr(packet + 0x50) != 0
                && (1..=16_777_216).contains(&int(packet + 0x74)),
            "Invalid recorded packet"
        );
        ensure!(
            method!(self.channel,72,B,P=>packet) && method!(self.channel, 73, B),
            "Packet rejected by client"
        );
        Ok(())
    }
    pub fn next(&self) -> Result<()> {
        self.verify()?;
        let files = &self.rt.host.files;
        deliver_next(
            (files.build, files.version),
            self.local,
            self.demo,
            self.rt.client.loop_state,
            || self.deliver(self.packet()?),
        )
    }
    fn pump(&self) -> Result<()> {
        core_call!(self.rt.host, RS, 14, ());
        call!(self.rt.base+0x68fb0,(),P=>self.local);
        Ok(())
    }
    fn begin(rt: &'a Runtime, path: &Path, recording: &Recording) -> Result<Self> {
        let host = rt.host;
        let client = &rt.client;
        let ns = host.get(NETWORK)?;
        let mgr = host.get("EngineServiceMgr001")?;
        let (sink, jobs) = prerequisites(rt, path, recording.level)?;
        ensure!(
            method!(jobs[0], 3, I) == 1 && method!(ns, 23, P) != 0,
            "Client initialization failed"
        );
        let resource = host.get(RESOURCES)?;
        ensure!(
            ptr(client.entity_factory) == client.entity_factory_type
                && ptr(client.game_resources) == resource,
            "Missing entity services"
        );
        let entities = ptr(client.entity_system);
        ensure!(
            entities != 0 && ptr(entities + 0x2110) != 0,
            "Missing client entity manager"
        );
        let dispatcher = method!(mgr, 28, P);
        ensure!(
            dispatcher == mgr + 0x178 && int(dispatcher) == 0,
            "Missing engine loop queue"
        );
        let before = int(dispatcher + 0x20);
        method!(rt.loop_obj,4,(),P=>dispatcher,I=>0);
        ensure!(
            int(dispatcher + 0x20) > before
                && ptr(resource + 0x58) == entities
                && ptr(entities) == client.entity_system_type,
            "Client did not register its callbacks"
        );
        let demo = rt.base + 0x632f68;
        ensure!(
            ptr(demo) == rt.base + 0x4d9ed8
                && ptr(demo + 32) == rt.base + 0x4da030
                && ptr(demo + 0x48) == 0,
            "Previous replay still active"
        );
        let result = method!(jobs[1], 3, I);
        let resources = ptr(demo + 0x19b0);
        if resources != 0 {
            core_call!(host,RS,27,(),P=>resources);
        }
        ensure!(
            result == 1 && resources != 0 && core_call!(host,RS,24,B,P=>resources),
            "Playback resources unavailable"
        );
        let mut metadata = index(host.get(GAME)?, demo, recording)?;
        metadata["resources"] = json!(int(resources + 16));
        let local = method!(ns, 23, P);
        let channel = ptr(local + 0xf0);
        ensure!(
            channel != 0 && ptr(channel) == host.module("networksystem")?.base + 0x238d80,
            "Missing DEMO channel"
        );
        let p = Self {
            rt,
            jobs,
            _sink: sink,
            local,
            channel,
            dispatcher,
            entities,
            demo,
            metadata,
        };
        p.verify()?;
        Ok(p)
    }
    fn world_groups(&self, level: &str, build: u64) -> Result<Vec<String>> {
        let host = self.rt.host;
        let resource = host.get(RESOURCES)?;
        let task = self.jobs[2];
        let n = int(task + 0x18);
        let count = int(task + 0x48);
        ensure!(
            ptr(task + 16) == resource && (0..=32).contains(&count) && (0..=100).contains(&n),
            "Unexpected resource list"
        );
        for i in 0..count as usize {
            let secondary = ptr(ptr(task + 0x50) + 8 * i);
            ensure!(
                ptr(secondary) == self.rt.client.manifest_task_type
                    && (0..=200).contains(&int(secondary + 16)),
                "Unexpected secondary load"
            );
            for j in 0..int(secondary + 16) as usize {
                let handle = ptr(ptr(secondary + 24) + 8 * j);
                if handle != 0 && !core_call!(host,RS,24,B,P=>handle) {
                    core_call!(host,RS,27,(),P=>handle);
                }
            }
        }
        for i in 0..n as usize {
            let handle = ptr(ptr(task + 0x20) + i * 8);
            if handle != 0 {
                method!(resource,30,(),P=>handle);
            }
        }
        core_call!(host, RS, 14, ());
        let groups = self.jobs[3];
        let practice = level == "dl_midtown";
        let code = method!(task,3,I,I=>0);
        let count = int(groups + 24);
        ensure!(
            code == 1
                && ((if practice { 1 } else { 2 })..=4096).contains(&count)
                && ptr(groups + 32) != 0,
            "Unexpected group count"
        );
        let ids = (0..count as usize)
            .map(|k| int(ptr(groups + 32) + 4 * k))
            .collect::<Vec<_>>();
        let deadline = Instant::now() + Duration::from_secs(32);
        while read::<u16>(self.local + 0x3f0) != u16::MAX {
            ensure!(Instant::now() < deadline, "Map load timed out");
            self.pump()?;
        }
        let mut names = vec![];
        for id in ids {
            let geo = call!(self.rt.base+0x80240,P,P=>self.local,I=>id);
            ensure!(geo != 0, "Missing map group");
            let name = cstring(method!(geo, 0, P))?;
            if method!(geo, 1, P) == 0 {
                let reference = method!(ptr(self.local+0x3a8),16,P,I=>id);
                ensure!(reference != 0, "Missing world reference");
                let ready = method!(reference, 2, B);
                method!(reference, 1, ());
                ensure!(ready, "Incomplete world");
            }
            names.push(name);
        }
        let prefix = if practice {
            &["dl_midtown"][..]
        } else {
            &["start", "dl_midtown"][..]
        };
        ensure!(
            names
                .iter()
                .take(prefix.len())
                .map(String::as_str)
                .eq(prefix.iter().copied())
                && names[prefix.len()..].iter().all(|n| n == "maps/dl_midtown")
                && (!practice || names.len() == if build == 27678042 { 7 } else { 1 }),
            "Unexpected recording world"
        );
        ensure!(
            method!(groups,3,I,I=>0) == 1 && method!(self.jobs[4],3,I,I=>0) == 1,
            "World or shaders are not ready"
        );
        self.verify()?;
        ensure!(method!(self.jobs[5],3,I,I=>0) == 1, "Replay did not resume");
        Ok(names)
    }
    fn seek(&self, recording: &Recording, shot: &Shot, lead: u32) -> Result<()> {
        let target = shot
            .tick
            .checked_sub(lead)
            .filter(|n| *n > 1)
            .context("Not enough pre-roll")?;
        ensure!(
            self.relative() == 1 && self.tick() - 1 == shot.engine_tick - shot.tick,
            "Recording clock does not match the camera"
        );
        method!(self.demo,19,(),u32=>target,I=>0);
        for i in 0..=recording.last_tick {
            let mut packet = self.packet()?;
            if packet == 0 {
                self.pump()?;
                packet = self.packet()?;
            }
            ensure!(packet != 0, "Ended before the requested frame");
            self.deliver(packet)?;
            if (recording.signon + i + 1).is_multiple_of(8) {
                self.pump()?;
            }
            ensure!(self.relative() <= target, "Engine advanced past target");
            if self.relative() == target {
                ensure!(int(self.demo + 0x208) == target as I, "Seek interrupted");
                for _ in 0..2 {
                    ensure!(self.packet()? == 0, "Unexpected packet at end of seek");
                    if int(self.demo + 0x208) == -1 {
                        break;
                    }
                }
                ensure!(
                    int(self.demo + 0x208) == -1
                        && self.relative() == target
                        && int(self.demo + 0x22c) == target as I,
                    "Unfinished seek"
                );
                return Ok(());
            }
        }
        anyhow::bail!("Did not reach requested tick")
    }
}

pub(super) struct World<'a> {
    pub player: Player<'a>,
    pub session: P,
    context: Box<[u64; 12]>,
    pub groups: Vec<String>,
}
impl<'a> World<'a> {
    pub fn ctx(&self) -> P {
        at(&*self.context)
    }
    fn activate(player: Player<'a>, groups: Vec<String>) -> Result<Self> {
        let rt = player.rt;
        let target = rt.target()?;
        let ns = rt.host.get(NETWORK)?;
        let local = player.local;
        let dispatcher = player.dispatcher;
        let session = ptr(rt.loop_obj + 0x60);
        ensure!(
            session != 0
                && session == ptr(local + 0x3a8)
                && method!(session, 8, P) == ptr(session + 0x32c8)
                && ptr(session + 0x32c8) != 0,
            "Invalid native session"
        );
        let rend = rt.host.get(RENDER)?;
        ensure!(
            int(session + 0xfc) == 0 && ptr(rt.base + 0x8b83c0) == 0,
            "Already active"
        );
        let mut context = Box::new([0u64; 12]);
        context[..5].copy_from_slice(&read::<[u64; 5]>(rt.base + 0x8b8350));
        let ctx = out(&mut *context);
        ensure!(
            ptr(ctx) == target.window && ptr(ctx + 8) == target.chain && !shown(target.hwnd),
            "Expected hidden target"
        );
        ensure!(
            method!(ns, 23, P) == local && slot(ns, 19) == rt.base + 0x1ce090,
            "Invalid event service"
        );
        method!(ns,19,(),P=>dispatcher,I=>0);
        method!(rend,19,(),P=>dispatcher,I=>0);
        method!(rend,14,(),P=>ctx,P=>dispatcher);
        ensure!(
            rt.pipeline != 0 && ptr(rt.pipeline) != 0 && ptr(session + 0xe0) == 0,
            "Missing world pipeline"
        );
        method!(session,6,(),P=>rt.pipeline);
        ensure!(
            method!(session, 7, P) == rt.pipeline,
            "Unable to bind world pipeline"
        );
        let bridge = rt.base + 0x8b5e50;
        ensure!(
            ptr(bridge) == rt.base + 0x530b20
                && ptr(bridge + 64) == rt.base + 0x530bf0
                && ptr(bridge + 0x118) == 0,
            "Bridge mismatch"
        );
        unsafe {
            ((bridge + 0x118) as *mut P).write(rt.loop_obj);
        }
        method!(rend,23,(),P=>rt.base+0x530040,I=>1000,P=>bridge+64);
        method!(rt.loop_obj,2,(),P=>ctx,P=>dispatcher);
        Ok(Self {
            player,
            session,
            context,
            groups,
        })
    }
    fn finish(&self) -> Result<()> {
        let rt = self.player.rt;
        let rend = rt.host.get(RENDER)?;
        let ns = rt.host.get(NETWORK)?;
        let bridge = rt.base + 0x8b5e50;
        let ctx = self.ctx();
        let dispatcher = self.player.dispatcher;
        method!(rend,24,(),P=>bridge+64);
        ensure!(ptr(bridge + 0x118) == rt.loop_obj, "Unexpected loop owner");
        unsafe {
            ((bridge + 0x118) as *mut P).write(0);
        }
        method!(rt.loop_obj,3,(),P=>ctx,P=>dispatcher);
        method!(rend,15,(),P=>ctx,P=>dispatcher);
        method!(rend,19,(),P=>dispatcher,I=>1);
        method!(ns,19,(),P=>dispatcher,I=>1);
        Ok(())
    }
    pub fn playback<T>(
        rt: &'a Runtime,
        path: &Path,
        recording: &Recording,
        shot: &Shot,
        lead: u32,
        draw: impl FnOnce(&Self) -> Result<T>,
    ) -> Result<T> {
        stage("opening", "local recording");
        let p = Player::begin(rt, path, recording)?;
        let mut stream = std::fs::File::open(path)?;
        let mut packet_type = |packet: P| -> Result<u8> {
            stream.seek(SeekFrom::Start(ptr(packet + 0x68) as u64))?;
            let mut byte = [0];
            stream.read_exact(&mut byte)?;
            Ok(byte[0] & !64)
        };
        let mut first = None;
        for i in 0..=recording.signon {
            let packet = p.packet()?;
            if packet == 0 {
                first = Some(i);
                break;
            }
            ensure!(
                packet_type(packet)? == 8,
                "Missing resource pause during sign-on"
            );
            p.deliver(packet)?;
        }
        let first = first.context("No startup resource pause")?;
        ensure!(flag(p.jobs[2] + 0x68), "Missing startup resources");
        stage("loading", "map");
        let groups = p.world_groups(recording.level, shot.build)?;
        let world = Self::activate(p, groups)?;
        let run = || -> Result<T> {
            ensure!(
                ptr(rt.loop_obj + 0x60) == world.session
                    && ptr(rt.base + 0x8b83c0) == world.session,
                "World activation failed"
            );
            let p = &world.player;
            for j in first..=recording.signon {
                let packet = p.packet()?;
                ensure!(
                    packet != 0 && packet_type(packet)? == if j < recording.signon { 8 } else { 7 },
                    "Missing sign-on record"
                );
                p.deliver(packet)?;
            }
            stage("seeking", "requested tick");
            p.seek(recording, shot, lead)?;
            draw(&world)
        };
        let result = run();
        world.finish()?;
        result
    }
}

#[test]
fn ordinary_packets_measure_one_tick_after_a_seek() -> Result<()> {
    let mut client = vec![0u8; 0x2c3570];
    let mut demo = [0u8; 0x20c];
    write(&mut demo, 0x208, -1i32);
    write(&mut client, 0x238, 6i32);
    write(&mut client, 0x244, -1i32);
    write(&mut client, 0xe4, 1f32 / 64.);
    for incoming in [12991i32, 12992] {
        write(&mut client, 0x254, incoming - 1);
        write(&mut client, 0x3a4, incoming - 1);
        let local = client.as_mut_ptr() as P;
        let state = local + 0x90;
        let mut elapsed = None;
        deliver_next((27678042, 6965), local, at(&demo), at(&state), || {
            let ticks = incoming - int(local + 0x2c356c);
            let duration = ticks as f32 * float(local + 0xe4);
            elapsed = Some(duration);
            unsafe {
                ((local + 0x3a4) as *mut I).write_unaligned(incoming);
                ((local + 0xc4) as *mut f32).write_unaligned(duration);
            }
            Ok(())
        })?;
        assert_eq!(elapsed, Some(0.015625));
    }
    Ok(())
}

#[test]
fn ordinary_delivery_requires_a_finished_seek_only_on_the_verified_build() -> Result<()> {
    let mut client = vec![0u8; 0x2c3570];
    let mut demo = [0u8; 0x20c];
    write(&mut demo, 0x208, 51i32);
    write(&mut client, 0x238, 6i32);
    write(&mut client, 0x244, -1i32);
    write(&mut client, 0xe4, 1f32 / 64.);
    write(&mut client, 0x254, 12990i32);
    write(&mut client, 0x3a4, 12990i32);
    let local = client.as_mut_ptr() as P;
    let state = local + 0x90;
    let mut calls = 0;
    let mut send = |build| {
        deliver_next(build, local, at(&demo), at(&state), || {
            calls += 1;
            Ok(())
        })
    };
    send((27671643, 6962))?;
    assert!(send((27678042, 6965)).is_err());
    assert_eq!(calls, 1);
    assert_eq!(int(local + 0x2c356c), 0);
    Ok(())
}
