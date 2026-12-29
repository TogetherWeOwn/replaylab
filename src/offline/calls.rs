//! Accepted client calls in an opt-in single-view playback. Arguments are copied
//! before dispatch. The clocks and server state are sampled only on success.
use super::{ffi::*, history::Trial, player::Player};
use anyhow::{Result, ensure};
use serde::Serialize;

#[derive(Serialize)]
struct ClientClock {
    frame: I,
    real: f32,
    times: [f32; 2],
    ticks: I,
    fractions: [f32; 2],
    interval: f32,
    paused: [bool; 2],
    match_state: [bool; 3],
}
impl ClientClock {
    fn sample(p: &Player) -> Result<Self> {
        ensure!(
            ptr(p.rt.client.loop_state) == p.local + 0x90
                && slot(p.local, 73) == p.rt.base + 0x6a020
                && slot(p.local, 74) == p.rt.base + 0x6a030
                && slot(p.local, 11) == p.rt.base + 0x5d670
                && ptr(p.demo) == p.rt.base + 0x4d9ed8,
            "Unexpected local client clock"
        );
        let at = p.local;
        Ok(Self {
            frame: int(at + 0x94),
            real: float(at + 0x90),
            times: [float(at + 0x98), float(at + 0x9c)],
            ticks: int(at + 0xa8),
            fractions: [float(at + 0x2c355c), float(at + 0x2c3560)],
            interval: float(at + 0x2c3564),
            paused: [flag(p.demo + 0x1231), flag(p.local + 0x2a5)],
            match_state: p.replay_hold()?,
        })
    }
}

#[derive(Default, Serialize)]
pub(super) struct Calls {
    incoming: Vec<ClientClock>,
    simulated: Vec<ClientClock>,
    after_time: Vec<ClientClock>,
    order: String,
    application: Option<[bool; 2]>,
    targets: Vec<([I; 3], [I; 4], u32)>,
    elapsed: Vec<f64>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    demo_ticks: Vec<super::demo_timer::Sample>,
    parallel: Vec<(f64, f64, f64, f32, u8)>,
    post: Vec<(f64, f32, f32, u8)>,
    extra: Vec<(f64, f64)>,
    opening_start: Option<(usize, usize)>,
    opening_end: Option<(usize, usize)>,
    ticks: Vec<([I; 4], I, I)>,
    simulation: Vec<(f32, f32, u8, I, I, f32, f32)>,
    time: Vec<(I, f64, f64, f64, f64)>,
    preparation: Vec<(f64, f64, f64, f32, u8)>,
    output: Vec<(f32, f32, f32, u8)>,
}

pub(super) struct Monitor {
    calls: Option<std::cell::RefCell<Calls>>,
    trial: Trial,
}

impl Monitor {
    pub fn new(active: bool, trial: Trial) -> Self {
        Self {
            calls: active.then(Default::default),
            trial,
        }
    }

    pub fn targets(&self, p: &Player) -> Result<()> {
        if self.trial.inspect() {
            let mut d = self
                .calls
                .as_ref()
                .ok_or_else(|| anyhow::anyhow!("Missing client log"))?
                .borrow_mut();
            ensure!(
                d.application.is_none() && d.targets.is_empty(),
                "Source frame already observed"
            );
            let host = p.rt.host;
            let fields = host.application_modes();
            ensure!(
                fields == [!self.trial.game_modes(), false],
                "Unexpected mode responses"
            );
            d.application = Some(fields);
            d.targets =
                p.rt.target()?
                    .target_descriptions(host.get("SceneSystem_002")?)?;
        }
        Ok(())
    }
    pub fn value(&self) -> Result<serde_json::Value> {
        let data = self
            .calls
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("No dispatch trace"))?
            .borrow();
        ensure!(
            !data.simulation.is_empty() && !data.output.is_empty(),
            "No calls to verify"
        );
        Ok(serde_json::to_value(&*data)?)
    }

    pub fn enabled(&self) -> bool {
        self.calls.is_some()
    }

    pub fn opening_boundary(&self, start: bool) -> Result<()> {
        let Some(calls) = &self.calls else {
            return Ok(());
        };
        let mut calls = calls.borrow_mut();
        let cursor = (calls.order.len(), calls.simulation.len());
        ensure!(
            calls.opening_start.is_none() == start && calls.opening_end.is_none(),
            "Unbalanced opening"
        );
        if start {
            calls.opening_start = Some(cursor)
        } else {
            calls.opening_end = Some(cursor)
        }
        Ok(())
    }

    pub fn sample_time(&self, number: I, elapsed: f64) -> Result<()> {
        let mut d = self
            .calls
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("Missing playback measurement"))?
            .borrow_mut();
        ensure!(
            number as usize == d.elapsed.len() + 1,
            "Missing timer sample"
        );
        d.elapsed.push(elapsed);
        Ok(())
    }

    pub fn timer_step(&self, frame: I, value: super::demo_timer::Sample) -> Result<()> {
        let mut calls = self
            .calls
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("No local clock measurement"))?
            .borrow_mut();
        ensure!(
            calls.demo_ticks.len() + 1 == frame as usize,
            "Unpaired timer sample"
        );
        calls.demo_ticks.push(value);
        Ok(())
    }
    pub fn incoming(&self, p: &Player) -> Result<()> {
        if self.trial.inspect()
            && let Some(c) = &self.calls
        {
            c.borrow_mut().incoming.push(ClientClock::sample(p)?);
        }
        Ok(())
    }

    pub fn fixed_interval(&self, interval: f64) -> f64 {
        if self.trial.fixed_interval() {
            interval
        } else {
            0.
        }
    }

    pub fn duration(&self, interval: f32) -> f32 {
        if self.trial == Trial::ScheduledDuration {
            return interval;
        }
        let fixed = self.trial.opening_frames() != 0
            || matches!(self.trial, Trial::FrameDuration | Trial::FullPrep);
        if fixed
            && self.calls.as_ref().is_some_and(|c| {
                let c = c.borrow();
                c.opening_start.is_some() && c.opening_end.is_none()
            })
        {
            1. / 128.
        } else {
            0.
        }
    }

    pub fn accepted(&self, name: &str, data: Option<[u8; 144]>, p: &Player) -> Result<()> {
        let Some(calls) = self.calls.as_ref() else {
            return Ok(());
        };
        let mut calls = calls.borrow_mut();
        let symbol = match name {
            "EventClientAdvanceTick_t" => {
                let d = Fields(data.ok_or_else(|| anyhow::anyhow!("Missing tick payload"))?);
                calls.ticks.push((
                    [d.i(48), d.i(52), d.i(56), d.i(60)],
                    int(p.local + 0x3a4),
                    int(p.local + 0x3a0),
                ));
                'A'
            }
            "EventClientPreSimulate_t" => 'b',
            "EventClientSimulate_t" => 'T',
            "EventClientPostSimulate_t" => 'e',
            "EventClientPostAdvanceTick_t" => 'a',
            "EventClientFrameSimulate_t" => {
                let d = Fields(data.ok_or_else(|| anyhow::anyhow!("Missing frame payload"))?);
                calls.simulation.push((
                    d.f(40),
                    d.f(44),
                    d.0[48],
                    int(p.local + 0x3a4),
                    int(p.local + 0x3a0),
                    float(p.local + 0xc0) * 64.,
                    float(p.local + 0xc4),
                ));
                'M'
            }
            "EventSetTime_t" => {
                let d = Fields(data.ok_or_else(|| anyhow::anyhow!("Missing time payload"))?);
                calls.extra.push((d.double(80), d.double(88)));
                calls.time.push((
                    d.i(40),
                    d.double(48),
                    d.double(56),
                    d.double(64),
                    d.double(72),
                ));
                'S'
            }
            "EventClientPreOutput_t" => {
                let d = Fields(data.ok_or_else(|| anyhow::anyhow!("Missing preparation payload"))?);
                calls.preparation.push((
                    d.double(40),
                    d.double(48),
                    d.double(56),
                    d.f(64),
                    d.0[68],
                ));
                'V'
            }
            "EventClientPreOutputParallelWithServer_t" => {
                let d = Fields(data.ok_or_else(|| anyhow::anyhow!("Missing parallel payload"))?);
                calls
                    .parallel
                    .push((d.double(40), d.double(48), d.double(56), d.f(64), d.0[68]));
                'O'
            }
            "EventClientOutput_t" => {
                let d = Fields(data.ok_or_else(|| anyhow::anyhow!("Missing output payload"))?);
                calls.output.push((d.f(40), d.f(44), d.f(48), d.0[52]));
                'U'
            }
            "EventClientPostOutput_t" => {
                let d = Fields(data.ok_or_else(|| anyhow::anyhow!("Missing post-output payload"))?);
                calls.post.push((d.double(40), d.f(48), d.f(52), d.0[56]));
                'u'
            }
            "EventClientAdvanceNonRenderedFrame_t" => 'N',
            "EventClientSceneSystemThreadStateChange_t" => 'r',
            other => anyhow::bail!("Unmapped dispatch {other}"),
        };
        if self.trial.inspect() {
            match symbol {
                'M' => calls.simulated.push(ClientClock::sample(p)?),
                'S' => calls.after_time.push(ClientClock::sample(p)?),
                _ => (),
            }
        }
        calls.order.push(symbol);
        Ok(())
    }
}

struct Fields([u8; 144]);

impl Fields {
    fn i(&self, start: usize) -> I {
        I::from_le_bytes(self.0[start..start + 4].try_into().unwrap())
    }
    fn f(&self, start: usize) -> f32 {
        f32::from_bits(self.i(start) as u32)
    }
    fn double(&self, start: usize) -> f64 {
        f64::from_le_bytes(self.0[start..start + 8].try_into().unwrap())
    }
}
