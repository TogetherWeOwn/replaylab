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

#[derive(serde::Serialize, serde::Deserialize, Debug)]
#[serde(deny_unknown_fields)]
pub(super) struct Delivery {
    pub tick: u32,
    pub engine: u32,
    pub client: f32,
    pub effect: f32,
    pub elapsed_us: u64,
    pub resource_pause: bool,
    pub resource_step: bool,
}

#[derive(serde::Serialize, serde::Deserialize, Debug)]
#[serde(deny_unknown_fields)]
pub(super) struct Jump {
    pub opening: Vec<f32>,
    pub origin: u32,
    pub requested: u32,
    pub checkpoint: u32,
    pub interval: f32,
    pub signon: u32,
    pub delivered: Vec<Delivery>,
    pub stops: Vec<Stop>,
}

#[derive(serde::Serialize, serde::Deserialize, Debug)]
#[serde(deny_unknown_fields)]
pub(super) struct Stop {
    tick: u32,
    engine: u32,
    client: f32,
    interval: f32,
    elapsed_us: u64,
    simulated: bool,
}

pub(super) struct Entry {
    pub trial: super::history::Trial,
    pub lead: u32,
    pub trace: bool,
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
        self.deliver(self.packet()?)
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
    pub fn replay_hold(&self) -> Result<[bool; 3]> {
        self.verify()?;
        let demo = self.demo;
        let base = self.rt.base;
        let lib = self.rt.host.module("client")?;
        let game = self.rt.host.get(GAME)?;
        ensure!(
            ptr(demo) == base + 0x4d9ed8
                && ptr(base + 0x8b3fb0) == self.local
                && slot(demo, 12) == base + 0x34c30
                && slot(demo, 18) == base + 0x346c0
                && int(demo + 0x10) == 1
                && self.rt.client.client_type == lib.base + 0x2d966a0
                && ptr(base + 0x62f7f8) == game
                && ptr(game) == self.rt.client.client_type
                && slot(game, 27) == lib.base + 0x1a4fd30
                && 0x40da8d0 + 8 <= lib.len,
            "Unexpected match playback route"
        );
        let rules = ptr(lib.base + 0x40da8d0);
        ensure!(
            rules != 0
                && ptr(rules) == lib.base + 0x292ee08
                && slot(rules, 59) == lib.base + 0x1a7b690,
            "Unconfirmed game rules during playback"
        );
        Ok([
            method!(demo, 12, B),
            flag(rules + 0x38),
            flag(self.local + 0x2a5),
        ])
    }
    fn verify_demo_route(&self) -> Result<()> {
        let flags = self.replay_hold()?;
        ensure!(
            flags == [false; 3] && !flag(self.demo + 0x1231),
            "Expected an active match before pause, received {flags:?}"
        );
        Ok(())
    }
    fn pause_recording(&self) -> Result<()> {
        self.verify_demo_route()?;
        let current = self.tick();
        method!(self.demo,18,(),f32=>0.);
        let flags = self.replay_hold()?;
        ensure!(
            flags == [true, true, false] && flag(self.demo + 0x1231) && self.tick() == current,
            "Demo player did not hold the current match tick {flags:?}"
        );
        Ok(())
    }
    pub(super) fn opening(
        &self,
        world: &World,
        stop: u32,
        trial: super::history::Trial,
        mut prepare: impl FnMut(u32, f32) -> Result<()>,
    ) -> Result<Vec<f32>> {
        ensure!(
            self.relative() == 1 && (3..=16384).contains(&stop),
            "Unsupported opening"
        );
        ensure!(
            float(self.local + 0xe4) == 1. / 64.,
            "Opening interval changed"
        );
        let mut times = Vec::new();
        let initial = self.tick();
        let network = self.rt.host.get(NETWORK)?;
        let observed = || {
            (
                method!(network, 57, I),
                int(self.demo + 0x204),
                int(self.demo + 0x22c),
                int(self.local + 0x238),
                int(self.local + 0x3a0),
                int(self.local + 0x3a4),
                self.tick(),
            )
        };
        let startup = observed();
        ensure!(
            startup.0 == 0 && startup.1 == 0 && startup.3 == 6,
            "Unexpected first state {startup:?}"
        );
        let prefix = trial.opening_frames();
        let total = 2 * stop + 1;
        ensure!(
            trial.history_frames() <= total,
            "Opening shorter than output interval"
        );
        if trial.hold_demo() {
            self.verify_demo_route()
                .context("Unconfirmed recording at the opening")?;
        }
        if trial.demo_timer() {
            ensure!(
                world.monitor.enabled() && stop == 9202,
                "Unplanned demo timer"
            );
            let timer = super::demo_timer::DemoTimer::schedule(self, stop)?;
            ensure!(
                world.demo_timer.replace(Some(timer)).is_none(),
                "Repeated demo setup"
            );
        }
        world.monitor.opening_boundary(true)?;
        let mut clock = trial
            .host_clock()
            .then(|| ElapsedClock::begin(self.rt))
            .transpose()?;
        for n in 1..=total {
            if let Some(clock) = clock.as_mut() {
                let t = clock.sample(n)?;
                world.begin_frame(t, n.is_multiple_of(2))?;
            }
            let last = n == 2 * stop + 1;
            let fraction = if !last && n % 2 == 1 { 0.5 } else { 0. };
            world.replay_fraction(fraction)?;
            let before = observed();
            if n <= 12 || n.is_multiple_of(32) || last {
                stage("reading opening", &format!("{n} {before:?}"));
            }
            let elapsed = n % 2 == 0;
            let mut arrived = n == 1;
            if n > 1 {
                self.pump()?;
                let packet = self.packet()?;
                arrived = packet != 0;
                ensure!(
                    arrived == (n >= 5 && !elapsed),
                    "Opening packet at {n} present {arrived} before {before:?} after {:?}",
                    observed()
                );
                if arrived {
                    if n <= 12 || n % 32 == 1 || last {
                        stage("delivering opening", &format!("{n} {before:?}"));
                    }
                    self.deliver(packet)
                        .with_context(|| format!("Opening delivery {n} at {before:?}"))?;
                }
            }
            let dt = if last && !trial.flow() { 0. } else { 1. / 128. };
            if n <= 12 || n.is_multiple_of(32) || last {
                stage("simulating opening", &format!("{n} {:?}", observed()));
            }
            if arrived || elapsed {
                let step = if arrived {
                    world.sync_recording()?
                } else {
                    int(self.local + 0x3a0)
                        .checked_add(1)
                        .context("Replay overflow")?
                };
                world.advance_recording(step, elapsed, dt, true)?;
            } else {
                world.replay_frame(dt)?;
            }
            if n + 550 > 2 * stop + 1
                && matches!(
                    trial,
                    super::history::Trial::NonRendered | super::history::Trial::Prepared
                )
            {
                if trial == super::history::Trial::Prepared {
                    world.pre_output(n as I, dt)?;
                }
                world.advance_without_drawing()?;
            }
            if trial == super::history::Trial::FullPrep {
                world.pre_output(n as I - 2, dt)?;
                world.advance_without_drawing()?;
            }
            if prefix > 0 {
                if n <= prefix {
                    prepare(n - 1, dt)?;
                }
            } else if trial.draw_history() && n > total - trial.history_frames() {
                prepare(n - 1 - (total - trial.history_frames()), dt)?;
            }
            let after = observed();
            let recorded = ((n - 1) / 2).max(1);
            let expected = if n <= 4 {
                initial as f32 + n as f32 / 2.
            } else if last {
                (initial + stop - 1) as f32
            } else {
                initial as f32 + (n - 2) as f32 / 2.
            };
            let t = float(self.local + 0xc0) * 64.;
            ensure!(
                self.relative() == recorded
                    && self.tick() == initial + recorded - 1
                    && t == expected
                    && float(self.local + 0xc4) == dt
                    && after.0 == (n / 2) as I,
                "Opening sample {n} at {before:?} -> {after:?}, time {t}, want {expected}"
            );
            times.push(t);
        }
        world.timing.set(None);
        if trial.held_clock() {
            ensure!(
                world.continuation.replace(clock).is_none(),
                "Opening clock already exists"
            );
        }
        world.monitor.opening_boundary(false)?;
        if trial.demo_timer() {
            ensure!(
                self.replay_hold()? == [false; 3],
                "Match stopped before frame boundary"
            );
        } else if trial.hold_demo() {
            self.pause_recording()?;
        }
        Ok(times)
    }
    fn seek(
        &self,
        recording: &Recording,
        shot: &Shot,
        entry: Entry,
        world: &World,
    ) -> Result<Option<Jump>> {
        let lead = entry.lead;
        let target = shot
            .tick
            .checked_sub(lead)
            .filter(|n| *n > 1)
            .context("Not enough pre-roll")?;
        ensure!(
            self.relative() == 1 && self.tick() - 1 == shot.engine_tick - shot.tick,
            "Recording clock does not match the camera"
        );
        let start = Instant::now();
        if entry.trial.continuous() {
            ensure!(entry.trace && shot.tick == 9202, "Unplanned full playback");
            let opening = if entry.trial.draw_history() {
                Vec::new()
            } else {
                let opening = self.opening(world, shot.tick, entry.trial, |_, _| {
                    anyhow::bail!("Unexpected drawing during opening")
                })?;
                ensure!(
                    self.relative() == shot.tick && self.tick() == shot.engine_tick,
                    "Incomplete full playback"
                );
                stage("finished", "full playback");
                opening
            };
            return Ok(Some(Jump {
                opening,
                origin: 1,
                requested: shot.tick,
                checkpoint: 1,
                interval: float(self.local + 0xe4),
                signon: recording.signon,
                delivered: Vec::new(),
                stops: Vec::new(),
            }));
        }
        let opening = if entry.trial == super::history::Trial::Opening {
            ensure!(entry.trace && target > 2047, "Need a traced forward jump");
            self.opening(world, 2047, entry.trial, |_, _| {
                anyhow::bail!("Unexpected drawing before seek")
            })?
        } else {
            Vec::new()
        };
        let mut observed = entry.trace.then(|| Jump {
            opening,
            origin: self.relative(),
            requested: target,
            checkpoint: recording
                .snapshots
                .iter()
                .rev()
                .find(|r| r.0 <= target)
                .map_or(1, |r| r.0),
            interval: float(self.local + 0xe4),
            signon: recording.signon,
            delivered: Vec::new(),
            stops: Vec::new(),
        });
        let grouped = entry.trial.grouped();
        let checkpoint = recording
            .snapshots
            .iter()
            .rev()
            .find(|r| r.0 <= target)
            .map_or(1, |r| r.0);
        if grouped {
            ensure!(
                entry.trace
                    && target > checkpoint
                    && (target - checkpoint + 1).div_ceil(100) % 2 == 1
                    && float(self.local + 0xe4) == 1. / 64.,
                "Expected a grouped jump with an odd number of stops"
            );
        }
        if observed
            .as_ref()
            .is_some_and(|jump| !jump.opening.is_empty())
        {
            stage(
                "seeking",
                &format!(
                    "after opening {:?}",
                    (
                        self.relative(),
                        int(self.local + 0x238),
                        int(self.local + 0x3a0),
                        int(self.local + 0x3a4)
                    )
                ),
            );
        }
        let mut stops = 0u32;
        method!(self.demo,19,(),u32=>target,I=>0);
        let detailed = entry.trial == super::history::Trial::Opening;
        for i in 0..=recording.last_tick {
            if detailed && (i < 100 || i % 100 == 0) {
                stage(
                    "reading jump packet",
                    &format!(
                        "{i} after {} in {}",
                        self.relative(),
                        int(self.local + 0x238)
                    ),
                );
            }
            let mut packet = self.packet()?;
            let resource_pause = packet == 0;
            if resource_pause {
                if grouped {
                    if observed
                        .as_ref()
                        .is_some_and(|jump| !jump.opening.is_empty())
                    {
                        stage("servicing jump", &format!("{} {}", i, self.relative()));
                    }
                    ensure!(
                        i > 0 && i.is_multiple_of(100) && self.relative() == checkpoint + i - 1,
                        "Unexpected packet stop"
                    );
                }
                self.pump()?;
                if grouped {
                    let simulate = entry.trial.simulated_stops();
                    let fraction = if stops.is_multiple_of(2) { 0. } else { 0.5 };
                    if simulate {
                        world.replay_fraction(fraction)?;
                        world.simulate(1. / 128., true)?;
                        ensure!(
                            float(self.local + 0xc0) == (self.tick() as f32 + fraction) / 64.
                                && float(self.local + 0xc4) == 1. / 128.,
                            "Mismatched simulation at resource stop {stops}"
                        );
                        world.replay_fraction(0.)?;
                    }
                    observed
                        .as_mut()
                        .context("Missing delivery log")?
                        .stops
                        .push(Stop {
                            tick: self.relative(),
                            engine: self.tick(),
                            client: float(self.local + 0xc0),
                            interval: float(self.local + 0xc4),
                            elapsed_us: start.elapsed().as_micros().try_into()?,
                            simulated: simulate,
                        });
                    stops += 1;
                }
                packet = self.packet()?;
            }
            ensure!(packet != 0, "Ended before the requested frame");
            if detailed && (i < 100 || i % 100 == 0) {
                stage(
                    "delivering jump packet",
                    &format!(
                        "{i} after {} in {}",
                        self.relative(),
                        int(self.local + 0x238)
                    ),
                );
            }
            self.deliver(packet)?;
            if grouped {
                ensure!(
                    self.relative() == checkpoint + i,
                    "Nonsequential checkpoint delivery"
                );
            }
            let resource_step = if grouped {
                self.relative() == target
            } else {
                (recording.signon + i + 1).is_multiple_of(8)
            };
            if resource_step {
                self.pump()?;
            }
            if let Some(trace) = &mut observed {
                ensure!(
                    trace.delivered.len() < 65536,
                    "Too many deliveries to trace"
                );
                trace.delivered.push(Delivery {
                    tick: self.relative(),
                    engine: self.tick(),
                    client: float(self.local + 0xc0),
                    effect: float(self.local + 0xc4),
                    elapsed_us: start.elapsed().as_micros().try_into()?,
                    resource_pause,
                    resource_step,
                });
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
                if grouped {
                    ensure!(
                        stops == (target - checkpoint) / 100,
                        "Missing intermediate resource stops"
                    );
                }
                return Ok(observed);
            }
        }
        anyhow::bail!("Did not reach requested tick")
    }
}

#[derive(Clone, Copy)]
pub(super) struct LoopTime {
    pub demo: Option<super::demo_timer::Sample>,
    pub number: I,
    pub elapsed: f64,
    pub duration: f32,
}

#[derive(Clone, Copy)]
struct ElapsedClock {
    now: P,
    origin: f64,
    previous: f64,
}
impl ElapsedClock {
    fn begin(rt: &Runtime) -> Result<Self> {
        let now = rt.host.module("tier0")?.symbol(c"Plat_FloatTime")?;
        let origin = call!(now, f64);
        ensure!(origin.is_finite() && origin >= 0., "Missing playback clock");
        Ok(Self {
            now,
            origin,
            previous: 0.,
        })
    }
    fn sample(&mut self, n: u32) -> Result<LoopTime> {
        let elapsed = call!(self.now, f64) - self.origin;
        ensure!(
            elapsed.is_finite() && elapsed >= self.previous,
            "Playback timer moved backward"
        );
        self.previous = elapsed;
        Ok(LoopTime {
            demo: None,
            number: n as I,
            elapsed,
            duration: 1. / 128.,
        })
    }
}

pub(super) struct World<'a> {
    pub player: Player<'a>,
    pub session: P,
    pub monitor: super::calls::Monitor,
    pub trial: super::history::Trial,
    pub timing: std::cell::Cell<Option<LoopTime>>,
    continuation: std::cell::Cell<Option<ElapsedClock>>,
    demo_timer: std::cell::Cell<Option<super::demo_timer::DemoTimer>>,
    context: Box<[u64; 12]>,
    pub groups: Vec<String>,
}
impl<'a> World<'a> {
    fn client_time(&self, time: LoopTime, tick: bool) -> Result<()> {
        use super::history::Trial;
        let p = &self.player;
        let (index, durations, clocks) = match self.trial {
            Trial::HoldLocalIndex => (true, false, false),
            Trial::HoldLocalTimes => (false, true, false),
            trial if trial.hold_demo() => (true, true, true),
            Trial::HoldLocalFrame | Trial::HoldLocalOpening | Trial::HoldLocalFull => {
                (true, true, true)
            }
            _ => return Ok(()),
        };
        p.verify()?;
        ensure!(
            p.local.is_multiple_of(8)
                && ptr(p.rt.client.loop_state) == p.local + 0x90
                && slot(p.local, 73) == p.rt.base + 0x6a020
                && slot(p.local, 74) == p.rt.base + 0x6a030
                && slot(p.local, 11) == p.rt.base + 0x5d670,
            "Local clock inputs unavailable"
        );
        let value = time.elapsed as f32;
        ensure!(
            self.monitor.enabled()
                && time.number > 0
                && value.is_finite()
                && value >= 0.
                && time.duration == 1. / 128.
                && float(p.local + 0xe4) == 1. / 64.,
            "Unexpected fixed-rate client frame"
        );
        // engine2's frame accumulator populates these inputs in its own local
        // client before the two fraction setters. Simulation time remains the client's.
        unsafe {
            if index {
                ((p.local + 0x94) as *mut I).write(time.number - 1);
            }
            if durations {
                ((p.local + 0x98) as *mut [f32; 2]).write([time.duration; 2]);
            }
            if clocks {
                ((p.local + 0x90) as *mut f32).write(value);
                if time.demo.is_none() {
                    ((p.local + 0xa8) as *mut I).write(I::from(tick));
                }
            }
        }
        Ok(())
    }

    fn begin_frame(&self, mut t: LoopTime, tick: bool) -> Result<()> {
        self.monitor.sample_time(t.number, t.elapsed)?;
        if self.trial.demo_timer() {
            let mut timer = self
                .demo_timer
                .take()
                .context("Missing native frame timer")?;
            let result = timer.step(&self.player, t.duration)?;
            let commands = if t.number <= 18405 {
                I::from(tick)
            } else {
                t.number % 2
            };
            ensure!(
                result.simulation == I::from(tick) && result.commands == commands,
                "Game clock disagrees at {}: {result:?}",
                t.number
            );
            self.monitor.timer_step(t.number, result)?;
            t.demo = Some(result);
            self.demo_timer.set(Some(timer));
        }
        self.client_time(t, tick)?;
        if let Some(result) = t.demo {
            result.submit(&self.player, t.duration)?;
            let stopped = t.number > 18405;
            ensure!(
                self.player.replay_hold()? == [stopped, stopped, false],
                "Engine pause disagrees at {}: {result:?}",
                t.number
            );
        }
        self.timing.set(Some(t));
        Ok(())
    }
    pub fn paused_time(&self, n: u32) -> Result<()> {
        let mut clock = self.continuation.take().context("Missing opening timer")?;
        let t = clock.sample(n)?;
        self.begin_frame(t, false)?;
        self.continuation.set(Some(clock));
        Ok(())
    }
    pub fn ctx(&self) -> P {
        at(&*self.context)
    }
    fn activate(player: Player<'a>, groups: Vec<String>, entry: &Entry) -> Result<Self> {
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
            monitor: super::calls::Monitor::new(entry.trace, entry.trial),
            trial: entry.trial,
            timing: std::cell::Cell::new(None),
            continuation: std::cell::Cell::new(None),
            demo_timer: std::cell::Cell::new(None),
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
        entry: Entry,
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
        let mut world = Self::activate(p, groups, &entry)?;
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
            if let Some(observed) = p.seek(recording, shot, entry, &world)? {
                world.player.metadata["jump"] = serde_json::to_value(observed)?;
            }
            draw(&world)
        };
        let result = run();
        world.finish()?;
        result
    }
}
