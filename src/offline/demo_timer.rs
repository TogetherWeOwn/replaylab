//! Drive the verified local demo timer with its own separate client and command accumulators.
use super::{ffi::*, player::Player};
use anyhow::{Result, ensure};
use std::mem::offset_of;

const INTERVAL: f32 = 1. / 64.;
const FRAME: f64 = 1. / 128.;

#[repr(C)]
struct ConsoleArgs {
    storage: [u8; 0x438],
    count: I,
    pad: I,
    args: P,
}
const _: () = assert!(offset_of!(ConsoleArgs, args) == 0x440);

#[repr(C)]
#[derive(Clone, Copy, Default, PartialEq, Debug)]
struct Accumulator {
    remainder: f64,
    count: I,
    padding: I,
}

#[derive(Clone, Copy, Debug, serde::Serialize)]
pub(super) struct Sample {
    pub simulation: I,
    pub commands: I,
    pub fraction: f32,
    pub command_fraction: f32,
    pub remainder: f64,
    pub check_stop: bool,
    pub tick: u32,
    pub local: I,
}

#[repr(C, align(16))]
#[derive(Clone, Copy)]
pub(super) struct DemoTimer {
    prefix: [u64; 28],
    server: Accumulator,
    simulation: Accumulator,
    commands: Accumulator,
    gap: [u64; 4],
    client: P,
    server_client: P,
    interval: f32,
    command_interval: f32,
}

const _: () = {
    assert!(offset_of!(DemoTimer, server) == 0xe0);
    assert!(offset_of!(DemoTimer, simulation) == 0xf0);
    assert!(offset_of!(DemoTimer, commands) == 0x100);
    assert!(offset_of!(DemoTimer, client) == 0x130);
    assert!(offset_of!(DemoTimer, interval) == 0x140);
};

impl DemoTimer {
    pub fn schedule(p: &Player, stop: u32) -> Result<Self> {
        p.verify()?;
        let rt = p.rt;
        let files = &rt.host.files;
        let base = rt.base;
        ensure!(
            files.hashes.get("engine2").map(String::as_str)
                == Some("fd3cca1b1a057f4768180e3a338a7f333c23473260c440c56f797d73310dbc04")
                && rt.host.module("engine2")?.has(base + 0x8b3fb7)
                && ptr(base + 0x8b3fb0) == p.local
                && p.demo == base + 0x632f68
                && flag(p.demo + 0x1230)
                && !flag(p.demo + 0x1231)
                && int(p.demo + 0x228) >= 0
                && int(p.demo + 0x208) == -1
                && !flag(base + 0x63480d)
                && int(p.demo + 0x234) <= 0
                && float(p.local + 0xe4) == INTERVAL,
            "Unsupported local demo timer"
        );
        let tick = int(p.demo + 0x200)
            .checked_add(I::try_from(stop)?)
            .ok_or_else(|| anyhow::anyhow!("Target tick overflow"))?;
        ensure!(
            tick > int(p.local + 0x3a0) && tick <= 1 << 24,
            "Invalid stop tick"
        );
        let name = c"demo_pauseatservertick";
        ensure!(
            cstring(base + 0x4d8708)? == name.to_str()?,
            "Missing pause command"
        );
        let arg = std::ffi::CString::new(tick.to_string())?;
        let argv = [name.as_ptr(), arg.as_ptr()];
        let args = ConsoleArgs {
            storage: [0; 0x438],
            count: 2,
            pad: 0,
            args: at(&argv),
        };
        let context = [0i32; 2];
        // The command uses only argc and argv during this synchronous offline call.
        call!(base + 0x37730, (), P=>at(&context), P=>at(&args));
        ensure!(
            int(p.demo + 0x234) == tick
                && float(p.demo + 0x238) == 0.
                && p.replay_hold()? == [false; 3],
            "Engine did not schedule {tick}"
        );
        Ok(Self {
            prefix: [0; 28],
            server: Accumulator::default(),
            simulation: Accumulator::default(),
            commands: Accumulator::default(),
            gap: [0; 4],
            client: p.local,
            server_client: 0,
            interval: INTERVAL,
            command_interval: INTERVAL,
        })
    }

    pub fn step(&mut self, p: &Player, duration: f32) -> Result<Sample> {
        p.verify()?;
        ensure!(
            self.client == p.local
                && f64::from(duration) == FRAME
                && flag(p.demo + 0x1230)
                && int(p.demo + 0x208) == -1
                && int(p.demo + 0x234) > 0,
            "Demo clock unavailable"
        );
        let window = [FRAME; 3];
        let tick = p.tick();
        let local = int(p.local + 0x3a0);
        // Only this loop's clock storage is mutable. The helper uses the first duration
        // in the fixed-rate window, the demo target and the local playback counters.
        let check_stop = call!(p.rt.base+0x225c70, B, P=>out(self), f64=>FRAME, f64=>FRAME, f64=>FRAME, P=>at(&window));
        ensure!(
            self.server == self.simulation
                && self.client == p.local
                && p.tick() == tick
                && int(p.local + 0x3a0) == local
                && [self.simulation, self.commands]
                    .iter()
                    .all(|c| (0..=1).contains(&c.count)
                        && (c.remainder == 0. || c.remainder == FRAME)),
            "Unexpected fixed demo result {:?}/{:?}",
            self.simulation,
            self.commands
        );
        Ok(Sample {
            simulation: self.simulation.count,
            commands: self.commands.count,
            fraction: self.simulation.remainder as f32 / self.interval,
            command_fraction: self.commands.remainder as f32 / self.command_interval,
            remainder: self.simulation.remainder,
            check_stop,
            tick,
            local,
        })
    }
}

impl Sample {
    pub fn submit(&self, p: &Player, duration: f32) -> Result<()> {
        ensure!(
            slot(p.local, 73) == p.rt.base + 0x6a020
                && slot(p.local, 74) == p.rt.base + 0x6a030
                && slot(p.local, 11) == p.rt.base + 0x5d670,
            "Local timer changed"
        );
        method!(p.local,73,(),f32=>self.fraction);
        method!(p.local,74,(),f32=>self.command_fraction);
        method!(p.local,11,(),f32=>duration);
        unsafe {
            ((p.local + 0xa8) as *mut I).write(self.simulation);
        }
        if self.check_stop {
            call!(p.rt.base+0x34980,(),P=>p.demo);
        }
        ensure!(
            p.tick() == self.tick && int(p.local + 0x3a0) == self.local,
            "Timer advanced the demo"
        );
        Ok(())
    }
}
