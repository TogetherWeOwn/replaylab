//! Render a settled camera while the replay clock stays fixed for visibility passes.
use super::{
    Shot,
    boundary::Offline,
    diagnostics::Listener,
    ffi::*,
    history::{Advance, Playback, Trial},
    host::RS,
    player::{Player, WARMUP, World},
    stage,
    start::Runtime,
    surface::shown,
    view::{Camera, Observer, completed},
};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use windows_sys::Win32::System::Threading::GetCurrentThreadId;
struct Graphics<'a> {
    scene: P,
    service: P,
    gpu: P,
    device: P,
    pool: P,
    chain: P,
    hwnd: P,
    thread_id: u32,
    messages: &'a Listener,
}
impl<'a> Graphics<'a> {
    fn new(rt: &Runtime, messages: &'a Listener) -> Result<Self> {
        let surface = rt.target()?;
        let host = rt.host;
        let scene = host.get("SceneSystem_002")?;
        let scbase = host.module("scenesystem")?.base;
        ensure!(
            slot(scene, 193) == scbase + 0x145b90
                && slot(scene, 194) == scbase + 0x145c50
                && slot(scene, 26) == scbase + 0x1018d0,
            "Scene lock interface differs"
        );
        let thread_id = unsafe { GetCurrentThreadId() };
        ensure!(thread_id != 0, "Unknown thread");
        let tier = host.module("tier0")?;
        let pool = ptr(tier.symbol(c"g_pThreadPool")?);
        ensure!(
            pool != 0 && slot(pool, 18) == tier.base + 0xa5280,
            "Invalid thread pool"
        );
        ensure!(
            ptr(rt.client.server_engine) == host.get("Source2EngineToServer001")?
                && ptr(rt.client.physics) == host.get("VPhysics2_Interface_001")?,
            "Missing frame service"
        );
        let gpu = host.get("RenderDevice003")?;
        let device = ptr(gpu + 0x1f1 * 8);
        let dx = host.module("rendersystemdx11")?.base;
        ensure!(
            device != 0
                && device == rt.device
                && slot(gpu, 16) == dx + 0x3f780
                && slot(gpu, 17) == dx + 0x2e790
                && slot(gpu, 18) == dx + 0x2e840
                && slot(gpu, 74) == dx + 0x3fa20,
            "Frame device mismatch"
        );
        Ok(Self {
            scene,
            service: host.get("RenderService_001")?,
            gpu,
            device,
            pool,
            chain: surface.chain,
            hwnd: surface.hwnd,
            thread_id,
            messages,
        })
    }
    fn owned(&self) -> bool {
        read::<u32>(self.scene + 0x2b88) == self.thread_id
    }
    fn check_lock(&self) -> Result<()> {
        ensure!(
            read::<u16>(self.scene + 0x2b84) == 1 && self.owned(),
            "Scene lock mismatch"
        );
        Ok(())
    }
    fn enter(&self) -> Result<()> {
        method!(self.scene, 193, ());
        self.check_lock()
    }
    fn leave(&self) -> Result<()> {
        self.check_lock()?;
        method!(self.scene,194,(),B=>true);
        ensure!(!self.owned(), "Unbalanced scene lock");
        Ok(())
    }
    fn locked<T>(&self, action: impl FnOnce() -> Result<T>) -> Result<T> {
        self.enter()?;
        let result = action();
        if self.owned() {
            self.leave()?;
        }
        result
    }
    fn check(&self, point: &str) -> Result<()> {
        let hr = method!(self.device, 39, I);
        self.messages.check()?;
        ensure!(
            hr == 0 && !shown(self.hwnd),
            "Graphics unavailable at {point} {hr:#x}"
        );
        Ok(())
    }
    fn request(&self, step: I, first: bool, session: P) -> Result<()> {
        self.check("preflight")?;
        ensure!(
            int(self.gpu + 0x20) == step && (first || flag(session + 0x32c3)),
            "Graphics and loop clocks disagree"
        );
        method!(self.service, 36, ());
        ensure!(
            method!(self.service, 37, B) && !shown(self.hwnd),
            "Hidden frame request failed"
        );
        Ok(())
    }
    fn flush(&self, world: &World, draw: bool) -> Result<()> {
        self.leave()?;
        method!(self.scene, 26, B);
        method!(self.pool, 18, B);
        self.enter()?;
        if draw {
            world.change_thread(false)?;
            self.check("completed scene")?;
            method!(self.gpu, 17, ());
            method!(self.gpu,18,(),P=>self.chain);
            self.check("flushed")?;
        }
        Ok(())
    }
    fn present(&self, rt: &Runtime, dt: f32, draw: bool, endpoints: &mut Offline) -> Result<()> {
        self.check("leaving")?;
        let before = int(self.gpu + 0x20);
        let presented = method!(self.gpu,16,B,P=>if draw{self.chain}else{0},P=>0,I=>0,I=>0);
        ensure!(int(self.gpu + 0x20) == before + 1, "Frame clock mismatch");
        self.check("closed")?;
        rt.end_frame(dt)?;
        endpoints.check()?;
        ensure!(presented == draw, "Unexpected presentation status");
        Ok(())
    }
}
pub(super) struct HeldView {
    observer: Observer,
    last_step: u32,
    identity: String,
}
pub(super) struct Capture {
    pub pixels: Vec<u8>,
    pub arrival: Option<Vec<u8>>,
    pub frame: Value,
    pub held: HeldView,
}
pub(super) trait Samples {
    fn last_step(&self) -> u32;
    fn sampled(&self, step: u32) -> bool;
    fn is_hidden(&self, id: u16) -> bool;
    fn begin(&mut self, p: &Player, step: u32) -> Result<()>;
    fn restore(&mut self, p: &Player) -> Result<()>;
    fn measure(&mut self, p: &Player, step: u32, frame: &Value, pixels: &[u8]) -> Result<()>;
}
pub(super) struct Sequence<'a, 'b> {
    pub world: &'a World<'b>,
    pub messages: &'a Listener,
    pub shot: &'a Shot,
    pub follow: Option<(u32, u8)>,
    pub advance_free: bool,
    pub held: Option<&'a HeldView>,
}

fn probe_step(history: u32, step: u32) -> Option<u32> {
    step.checked_sub(history)
        .filter(|&n| history == 0 || n >= WARMUP - 2)
}

impl Sequence<'_, '_> {
    pub fn approach(&self, endpoints: &mut Offline, trial: Trial) -> Result<(Vec<f32>, Value)> {
        let world = self.world;
        let p = &world.player;
        let rt = p.rt;
        let host = rt.host;
        ensure!(
            trial.draw_history()
                && self.held.is_none()
                && self.follow.is_none()
                && self.shot.tick == 9202,
            "Unplanned playback history"
        );
        let gfx = Graphics::new(rt, self.messages)?;
        let prefix = trial.opening_frames() > 0;
        let count = trial.history_frames();
        let mut observer = None;
        let mut arrived = Vec::new();
        let start = endpoints.checks;
        let times = p.opening(world, self.shot.tick, trial, |step, dt| {
            ensure!(
                step as usize == arrived.len(),
                "Unexpected preparation step"
            );
            endpoints.check()?;
            if step == 0 && !prefix {
                observer = Some(Observer::new(p, self.shot)?);
            }
            let draw = if prefix {
                trial != Trial::StartOnly
            } else {
                step >= 6
                    && (trial == Trial::Approach || trial == Trial::PacketDraw && step % 2 == 1)
            };
            let first_draw = if prefix {
                0
            } else if trial == Trial::PacketDraw {
                7
            } else {
                6
            };
            let camera = || -> Result<()> {
                if !prefix {
                    observer
                        .context("No free camera")?
                        .approach_camera(world, self.shot, step)?;
                }
                Ok(())
            };
            let stationary = dt == 0.;
            let current = float(p.local + 0xc0) * 64.;
            let initial = p.relative();
            stage(
                "rendering before pause",
                &format!("frame {step} at {initial} / {current}"),
            );
            gfx.locked(|| {
                gfx.check("entered preparation")?;
                method!(gfx.gpu,171,(),I=>6);
                core_call!(host, RS, 14, ());
                core_call!(host, "VMaterialSystem2_001", 20, ());
                if draw {
                    camera().with_context(|| format!("Approach camera at {step}"))?;
                    gfx.request(step as I, step == first_draw, world.session)?;
                }
                let raw_index = prefix && trial != Trial::Numbered && !trial.host_clock();
                world.pre_output(step as I - I::from(raw_index), dt)?;
                if step == 3 && !prefix {
                    observer
                        .context("No free camera")?
                        .roam(rt, self.shot.pose)?;
                }
                if draw {
                    camera()?;
                    gfx.check("before approach output")?;
                    method!(gfx.gpu,171,(),I=>1);
                    world.output(dt)?;
                } else {
                    world.advance_without_drawing()?;
                    method!(gfx.scene, 144, ());
                    method!(gfx.gpu,171,(),I=>1);
                }
                gfx.flush(world, draw)?;
                let mut digest = None;
                if draw {
                    camera()?;
                    if stationary || step >= count - 4 {
                        digest = Some(super::capture::digest(&rt.target()?.rgba()?));
                    }
                }
                gfx.present(rt, dt, draw, endpoints)?;
                ensure!(
                    initial == p.relative() && float(p.local + 0xc0) * 64. == current,
                    "Preparation shifted the replay"
                );
                arrived.push((
                    initial,
                    current,
                    dt,
                    draw,
                    digest,
                    int(p.local + 0x3a0),
                    int(p.local + 0x3a4),
                ));
                Ok(())
            })
        })?;
        let checks = endpoints.checks - start;
        ensure!(
            checks == 2 * count as usize
                && arrived.len() == count as usize
                && int(gfx.gpu + 0x20) == count as I
                && p.relative() == self.shot.tick
                && p.tick() == self.shot.engine_tick,
            "Incomplete approach"
        );
        Ok((times, json!({"checks":checks,"frames":arrived})))
    }
    fn subjects(&self, samples: Option<&dyn Samples>, at_end: bool) -> Result<Vec<Value>> {
        let p = &self.world.player;
        let mut subjects = Vec::with_capacity(2);
        let event = self.shot.unit.event.is_some();
        for subject in [&self.shot.hero, &self.shot.unit] {
            if !at_end
                && subject
                    .event
                    .as_ref()
                    .is_some_and(|e| p.relative() < e.tick)
            {
                continue;
            }
            let ready = !(event || samples.is_some_and(|s| s.is_hidden(subject.entity)));
            subjects.push(p.actor(subject, ready)?.1);
            if self.follow.is_some() {
                break;
            }
        }
        Ok(subjects)
    }
    fn camera(&self, observer: Observer, samples: Option<&dyn Samples>) -> Result<Camera> {
        let view = observer.camera(self.world, self.shot, self.follow)?;
        self.subjects(samples, false)?;
        Ok(view)
    }
    pub fn capture(
        &self,
        endpoints: &mut Offline,
        mut samples: Option<&mut dyn Samples>,
        mut playback: Option<&mut Playback>,
        trial: Trial,
    ) -> Result<Capture> {
        let world = self.world;
        let p = &world.player;
        let rt = p.rt;
        let host = rt.host;
        let shot = self.shot;
        let follow = self.follow.is_some();
        let held = self.held.is_some();
        let arrived = trial.continuous();
        ensure!(
            !self.advance_free || (held && samples.is_some() && !follow),
            "Invalid free camera continuation"
        );
        let continuing = (follow || self.advance_free) && held;
        let ticks = if continuing {
            shot.tick
                .checked_sub(p.relative())
                .context("Camera before held frame")?
        } else {
            trial.lead(shot)
        };
        let count = trial.presentations();
        let lead = trial.arrival(ticks);
        let history = trial.arrival(trial.lead(shot)) - WARMUP;
        let pulse = shot.lead() != WARMUP || trial.pulse();
        ensure!(
            history == 0 || (!held && !follow),
            "Orb history needs a fresh camera"
        );
        if follow || self.advance_free {
            ensure!(
                samples.is_some() && (1..=128).contains(&lead),
                "Invalid replay interval"
            );
        }
        let (observer, offset) = match self.held {
            Some(h) => (h.observer, h.last_step),
            None => (Observer::new(p, shot)?, trial.history_frames()),
        };
        let dt = float(p.local + 0xe4);
        ensure!(dt > 0. && dt < 0.1, "Invalid client tick interval");
        let frame_time = trial.seconds(dt);
        let gfx = Graphics::new(rt, self.messages)?;
        let pose_start = if self.advance_free { lead } else { 0 };
        let first_draw = pose_start
            + if follow {
                lead.saturating_sub(2).max(1)
            } else if held {
                WARMUP + 1
            } else {
                trial.arrival(WARMUP - 2)
            };
        let mut pixels = Vec::new();
        let mut arrival = None;
        let mut first_seen = None;
        let mut final_frame = None;
        let mut image_step = None;
        let mut step = 0;
        let started = playback.as_ref().map(|_| std::time::Instant::now());
        stage("rendering", "settled camera");
        loop {
            endpoints.check()?;
            let inspect = trial.inspect() && image_step.is_some();
            let repeat = inspect && trial.keep_frame();
            if trial.held_clock() {
                ensure!(
                    arrived
                        && !held
                        && !follow
                        && !self.advance_free
                        && probe_step(history, step) == Some(step),
                    "Expected one fixed pause"
                );
                if !repeat {
                    world.paused_time(2 * shot.tick + 2 + step)?;
                }
            }
            if let Some(h) = self.held
                && step == 0
            {
                let shift = if continuing { lead } else { 0 };
                ensure!(
                    p.relative() + shift == shot.tick
                        && p.tick() + shift == shot.engine_tick
                        && p.identities()?.1 == h.identity,
                    "Replay changed between cameras"
                );
                endpoints.check()?;
                step += 1;
                continue;
            }
            gfx.locked(|| {
                gfx.check("enter")?;
                method!(gfx.gpu,171,(),I=>6);
                core_call!(host, RS, 14, ());
                core_call!(host, "VMaterialSystem2_001", 20, ());
                let intermediate = trial.reuses_packet(step, lead);
                let phase = trial.position(step, lead);
                if count == 2 && step <= lead {
                    world.replay_fraction(phase)?;
                }
                if !arrived && (!held || continuing) && step > 0 && step <= lead && !intermediate {
                    p.next()?;
                }
                let advancing = if arrived || (held && !continuing) {
                    ticks
                } else {
                    trial.advances(step).min(ticks)
                };
                ensure!(
                    p.relative() + ticks - advancing == shot.tick
                        && p.tick() + ticks - advancing == shot.engine_tick,
                    "Missing client tick"
                );
                let mut advance = Advance::Held;
                if trial.held_frames() {
                    let duration = trial.held_duration(frame_time);
                    if trial.match_clock() {
                        ensure!(
                            p.replay_hold()? == [true, true, false],
                            "Lost match pause at {step}"
                        );
                    }
                    world.replay_fraction(0.)?;
                    if inspect {
                        advance = Advance::Inspect;
                    } else if trial.held_ticks() && step % 2 == 1 {
                        let same = world.sync_recording()?;
                        world.advance_recording(same, false, duration, true)?;
                        advance = Advance::PausedCommand;
                    } else {
                        world.replay_frame(duration)?;
                        advance = Advance::PausedFrame;
                    }
                    ensure!(
                        p.relative() == shot.tick
                            && p.tick() == shot.engine_tick
                            && float(p.local + 0xc0) * 64. == shot.engine_tick as f32
                            && float(p.local + 0xc4) == duration,
                        "Pause moved the simulation at frame {step}"
                    );
                } else if intermediate {
                    world.replay_frame(frame_time)?;
                    advance = Advance::Intermediate;
                } else if !arrived && (!held || continuing) && step <= lead {
                    world.simulate(frame_time, pulse)?;
                    advance = if !pulse {
                        Advance::Tick
                    } else {
                        Advance::Replay
                    };
                    if history != 0
                        && first_seen.is_none()
                        && p.members()?.has(shot.unit.entity)
                        && p.entity(shot.unit.entity)?.serial == shot.unit.serial
                    {
                        first_seen = Some(p.tick());
                    }
                } else if pulse && (step == lead + 1 || trial.repeat_pause()) {
                    world.replay_frame(0.)?;
                    advance = Advance::Pause;
                } else if (held || arrived)
                    && !follow
                    && (pose_start + 4..=pose_start + 5).contains(&step)
                {
                    world.simulate_frame(dt)?;
                }
                let draw = step >= first_draw;
                let present = draw || trial.all_output();
                let probe = probe_step(history, step);
                if draw {
                    self.camera(observer, samples.as_deref()).with_context(|| {
                        format!(
                            "Camera at presentation {step}, tick {} before output",
                            p.relative()
                        )
                    })?;
                    gfx.request((offset + step) as I, step == first_draw, world.session)?;
                    if let (Some(s), Some(n)) = (samples.as_deref_mut(), probe) {
                        s.begin(p, n)?;
                    }
                }
                if present && !draw {
                    gfx.request((offset + step) as I, step == 0, world.session)?;
                }
                let pre_time = (trial.all_output() || step >= 3 || continuing)
                    .then_some(trial.pre_time(frame_time, step > lead));
                if let Some(duration) = pre_time {
                    let before = if trial.held_clock() {
                        2 * shot.tick + 1
                    } else {
                        offset
                    };
                    let requested = if repeat {
                        image_step.context("No image to inspect")?
                    } else {
                        step
                    };
                    world.pre_output((before + requested) as I, duration)?;
                }
                if step == pose_start + trial.arrival(3) && !follow {
                    observer.roam(rt, shot.pose)?;
                }
                if draw {
                    self.camera(observer, samples.as_deref()).with_context(|| {
                        format!(
                            "Camera at presentation {step}, tick {} before output",
                            p.relative()
                        )
                    })?;
                }
                if present {
                    gfx.check("pre-output")?;
                    method!(gfx.gpu,171,(),I=>1);
                    world.output(frame_time)?;
                } else {
                    world.advance_without_drawing()?;
                    method!(gfx.scene, 144, ());
                    method!(gfx.gpu,171,(),I=>1);
                }
                gfx.flush(world, present)?;
                if draw {
                    if let Some(s) = samples.as_deref_mut()
                        && probe.is_some()
                    {
                        s.restore(p)?;
                    }
                    let view = self.camera(observer, samples.as_deref()).with_context(|| {
                        format!(
                            "Camera at presentation {step}, tick {} after output",
                            p.relative()
                        )
                    })?;
                    let mut state = completed(
                        world,
                        view,
                        f64::from(dt),
                        if follow { 2 } else { 4 },
                        phase,
                    )?;
                    let sampled = probe
                        .is_some_and(|n| samples.as_ref().map_or(n == WARMUP, |s| s.sampled(n)));
                    if (probe.is_some() && step <= lead) || sampled {
                        let readout = rt.target()?.rgba()?;
                        if history != 0 && step == lead && samples.is_some() {
                            arrival = Some(readout);
                        } else if sampled {
                            if history != 0 && shot.unit.event.is_some() {
                                state["orb_first_seen_engine_tick"] =
                                    json!(first_seen.context("No recorded orb arrival")?);
                            }
                            let (count, identity) = p.identities()?;
                            state["entities"] = json!(count);
                            state["identity_sha256"] = json!(identity);
                            state["subjects"] = json!(self.subjects(None, true)?);
                            if let Some(s) = samples.as_deref_mut() {
                                s.measure(p, step - history, &state, &readout)?;
                            }
                            if final_frame.is_none() {
                                world.monitor.targets(p)?;
                                image_step = Some(step);
                                if let Some(trace) = playback.as_deref_mut() {
                                    trace.image(step, &readout);
                                    if trial.match_clock()
                                        && samples.is_some()
                                        && std::env::var_os("REPLAYLAB_DIAGNOSTICS").is_some()
                                        && std::env::var_os("REPLAYLAB_EFFECT_REPORT").is_some()
                                    {
                                        trace.effects = Some(self.messages.effects(rt)?);
                                    }
                                }
                                pixels = readout;
                            }
                            final_frame = Some(state);
                        }
                    }
                    gfx.check("readback")?;
                }
                gfx.present(rt, frame_time, present, endpoints)?;
                if let (Some(trace), Some(start)) = (playback.as_deref_mut(), started) {
                    trace.presented(p, dt, advance, present, pre_time, start.elapsed())?;
                }
                Ok(())
            })?;
            let last = history + samples.as_ref().map_or(WARMUP, |s| s.last_step());
            ensure!(step <= last && last <= 4096, "Invalid capture sequence");
            if step == last {
                break;
            }
            step += 1;
        }
        world.timing.set(None);
        gfx.check("finished")?;
        let frame = final_frame.context("No recorded image")?;
        ensure!(
            frame["tick"] == shot.tick && frame["engine_tick"] == shot.engine_tick,
            "Mismatched final tick"
        );
        let identity = frame["identity_sha256"]
            .as_str()
            .context("No identities")?
            .to_owned();
        Ok(Capture {
            pixels,
            arrival,
            frame,
            held: HeldView {
                observer,
                last_step: offset + step,
                identity,
            },
        })
    }
}

#[test]
fn orb_history_replays_the_launch_before_selection_and_depth() {
    let extra = crate::sequence::SEEK_LEAD - WARMUP;
    for step in 0..=128 {
        assert_eq!(probe_step(0, step), Some(step));
    }
    let mut draws = (6..=395).filter_map(|step| probe_step(extra, step).map(|p| (step, p)));
    assert_eq!(draws.next(), Some((273, 6)));
    assert_eq!(draws.next(), Some((274, 7)));
    assert_eq!(draws.next(), Some((275, 8)));
    assert_eq!(draws.find(|&(_, p)| p == 72), Some((339, 72)));
    assert_eq!(draws.next_back(), Some((395, 128)));
}
