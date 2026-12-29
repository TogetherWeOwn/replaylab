//! A measured single-view history starts after the worker's seek, at the first simulation.
use super::{
    Shot,
    capture::{digest, save},
    document,
    ffi::float,
    player::{Player, WARMUP},
};
use crate::install::sha;
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{path::Path, time::Duration};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, clap::ValueEnum, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Trial {
    #[default]
    Control,
    Rate,
    Pulse,
    Both,
    Early,
    Pre,
    PreRate,
    PrePulse,
    ShortInterval,
    Twice,
    Half,
    Grouped,
    Aligned,
    Scheduled,
    Opening,
    Continuous,
    FrameDuration,
    StartOnly,
    InitialOutput,
    Numbered,
    Elapsed,
    HoldTime,
    HoldFrames,
    HoldTicks,
    HoldOutput,
    HoldRender,
    HoldInspect,
    HoldRepeat,
    HoldSingles,
    HoldReverse,
    HoldWatch,
    HoldShift,
    HoldOnly,
    HoldSteady,
    HoldFree,
    HoldInterval,
    HoldModes,
    HoldGame,
    HoldGameOpening,
    HoldGameFull,
    HoldStop,
    HoldFlow,
    HoldFlowOpening,
    HoldFlowFull,
    HoldMatch,
    HoldSwap,
    HoldMatchOpening,
    HoldMatchFull,
    DemoTimer,
    DemoTimerOpening,
    DemoTimerFull,
    HoldLocalIndex,
    HoldLocalTimes,
    HoldLocalFrame,
    HoldLocalFull,
    HoldLocalOpening,
    HoldIntervalOpening,
    HoldIntervalFull,
    HoldInspectOpening,
    HoldInspectFull,
    HoldOpening,
    HoldFull,
    Clocked,
    Longer,
    Whole,
    OpeningOutput,
    ExtendedOutput,
    FullPrep,
    ScheduledDuration,
    NonRendered,
    Prepared,
    Surface,
    Approach,
    PacketDraw,
    PauseSim,
    PausePre,
    PauseBoth,
}

impl Trial {
    pub fn game_modes(self) -> bool {
        matches!(
            self,
            Self::HoldModes | Self::HoldGame | Self::HoldGameOpening | Self::HoldGameFull
        )
    }
    pub fn hold_demo(self) -> bool {
        self == Self::HoldStop || self.flow()
    }
    pub fn demo_timer(self) -> bool {
        matches!(
            self,
            Self::DemoTimer | Self::DemoTimerOpening | Self::DemoTimerFull
        )
    }
    pub fn match_clock(self) -> bool {
        self.demo_timer()
            || matches!(
                self,
                Self::HoldMatch | Self::HoldSwap | Self::HoldMatchOpening | Self::HoldMatchFull
            )
    }
    pub fn held_duration(self, frame: f32) -> f32 {
        if self.match_clock() { frame } else { 0. }
    }
    pub fn flow(self) -> bool {
        self.match_clock()
            || matches!(
                self,
                Self::HoldFlow | Self::HoldFlowOpening | Self::HoldFlowFull
            )
    }
    pub fn fixed_interval(self) -> bool {
        self.hold_demo()
            || matches!(
                self,
                Self::HoldLocalIndex
                    | Self::HoldLocalTimes
                    | Self::HoldLocalFrame
                    | Self::HoldLocalFull
                    | Self::HoldLocalOpening
                    | Self::HoldInterval
                    | Self::HoldIntervalOpening
                    | Self::HoldIntervalFull
                    | Self::HoldGame
                    | Self::HoldGameOpening
                    | Self::HoldGameFull
            )
    }
    pub fn keep_frame(self) -> bool {
        matches!(
            self,
            Self::HoldInspect
                | Self::HoldModes
                | Self::HoldRepeat
                | Self::HoldSingles
                | Self::HoldReverse
                | Self::HoldWatch
                | Self::HoldShift
                | Self::HoldOnly
                | Self::HoldSteady
                | Self::HoldFree
                | Self::HoldInspectOpening
                | Self::HoldInspectFull
        ) || self.fixed_interval()
    }
    pub fn inspect(self) -> bool {
        self.keep_frame() || self == Self::HoldRender
    }
    pub fn all_output(self) -> bool {
        self.inspect() || matches!(self, Self::HoldOutput | Self::HoldOpening | Self::HoldFull)
    }
    pub fn held_ticks(self) -> bool {
        self.all_output() || self == Self::HoldTicks
    }
    pub fn held_frames(self) -> bool {
        self.held_ticks() || self == Self::HoldFrames
    }
    pub fn held_clock(self) -> bool {
        self.held_frames() || self == Self::HoldTime
    }
    pub fn host_clock(self) -> bool {
        self.held_clock()
            || matches!(
                self,
                Self::Elapsed | Self::Clocked | Self::Longer | Self::Whole
            )
    }
    pub fn opening_frames(self) -> u32 {
        match self {
            Self::StartOnly
            | Self::InitialOutput
            | Self::Elapsed
            | Self::Numbered
            | Self::HoldTime
            | Self::HoldFrames
            | Self::HoldTicks
            | Self::HoldRender
            | Self::HoldInspect
            | Self::HoldRepeat
            | Self::HoldSingles
            | Self::HoldReverse
            | Self::HoldWatch
            | Self::HoldShift
            | Self::HoldOnly
            | Self::HoldSteady
            | Self::HoldFree
            | Self::HoldModes
            | Self::HoldGame
            | Self::HoldStop
            | Self::HoldFlow
            | Self::HoldMatch
            | Self::HoldSwap
            | Self::DemoTimer
            | Self::HoldLocalIndex
            | Self::HoldLocalTimes
            | Self::HoldLocalFrame
            | Self::HoldInterval
            | Self::HoldOutput => 16,
            Self::OpeningOutput
            | Self::Clocked
            | Self::HoldGameOpening
            | Self::HoldFlowOpening
            | Self::HoldMatchOpening
            | Self::DemoTimerOpening
            | Self::HoldLocalOpening
            | Self::HoldIntervalOpening
            | Self::HoldInspectOpening
            | Self::HoldOpening => 512,
            Self::ExtendedOutput | Self::Longer => 4095,
            Self::Whole
            | Self::HoldGameFull
            | Self::HoldFlowFull
            | Self::HoldMatchFull
            | Self::DemoTimerFull
            | Self::HoldLocalFull
            | Self::HoldIntervalFull
            | Self::HoldInspectFull
            | Self::HoldFull => 18405,
            _ => 0,
        }
    }
    pub fn history_frames(self) -> u32 {
        match self {
            Self::Surface | Self::Approach | Self::PacketDraw => 550,
            _ => self.opening_frames(),
        }
    }
    pub fn draw_history(self) -> bool {
        self.history_frames() != 0
    }
    pub fn continuous(self) -> bool {
        self.draw_history()
            || matches!(
                self,
                Self::Continuous
                    | Self::FrameDuration
                    | Self::FullPrep
                    | Self::NonRendered
                    | Self::Prepared
            )
    }
    pub fn simulated_stops(self) -> bool {
        matches!(
            self,
            Self::Scheduled
                | Self::ScheduledDuration
                | Self::Opening
                | Self::PauseSim
                | Self::PausePre
                | Self::PauseBoth
        )
    }
    pub fn repeat_pause(self) -> bool {
        matches!(self, Self::PauseSim | Self::PauseBoth)
    }
    pub fn pre_time(self, frame: f32, held: bool) -> f32 {
        if held && matches!(self, Self::PausePre | Self::PauseBoth) {
            0.
        } else {
            frame
        }
    }
    pub fn grouped(self) -> bool {
        self.simulated_stops() || matches!(self, Self::Grouped | Self::Aligned)
    }
    pub fn skip(self) -> u32 {
        if self.simulated_stops() || self == Self::Aligned {
            2
        } else {
            0
        }
    }
    pub fn advances(self, step: u32) -> u32 {
        if step == 0 {
            0
        } else {
            (step + self.skip()) / self.presentations()
        }
    }
    pub fn reuses_packet(self, step: u32, arrival: u32) -> bool {
        step != 0 && step < arrival && self.advances(step) == self.advances(step - 1)
    }
    pub fn arrival(self, ticks: u32) -> u32 {
        ticks * self.presentations() - self.skip()
    }
    pub fn position(self, step: u32, arrival: u32) -> f32 {
        self.fraction(step < arrival && !step.is_multiple_of(self.presentations()))
    }

    pub fn presentations(self) -> u32 {
        if self.grouped() || matches!(self, Self::Twice | Self::Half) {
            2
        } else {
            1
        }
    }

    pub fn seconds(self, tick: f32) -> f32 {
        if self.presentations() == 2 || self == Self::ShortInterval || self.continuous() {
            tick / 2.
        } else {
            tick
        }
    }

    pub fn fraction(self, intermediate: bool) -> f32 {
        if intermediate && (self == Self::Half || self.grouped()) {
            0.5
        } else {
            0.
        }
    }

    fn long_clock(self) -> bool {
        self.grouped() || matches!(self, Self::Twice | Self::Half | Self::ShortInterval)
    }

    pub fn rate(self) -> bool {
        self.long_clock()
            || self.continuous()
            || matches!(self, Self::Rate | Self::Both | Self::Early | Self::PreRate)
    }

    pub fn pulse(self) -> bool {
        self.long_clock()
            || matches!(
                self,
                Self::Pulse | Self::Both | Self::Early | Self::PrePulse
            )
    }

    pub fn long(self) -> bool {
        self.long_clock()
            || matches!(
                self,
                Self::Pre | Self::PreRate | Self::PrePulse | Self::Early
            )
    }

    pub(super) fn lead(self, shot: &Shot) -> u32 {
        if self.long() {
            crate::sequence::SEEK_LEAD
        } else {
            shot.lead()
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Advance {
    Tick,
    Replay,
    Intermediate,
    Pause,
    PausedFrame,
    PausedCommand,
    Inspect,
    Held,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Step {
    tick: u32,
    engine: u32,
    client_ticks: f64,
    effect_seconds: f32,
    pre_output_seconds: Option<f32>,
    advance: Advance,
    drawn: bool,
    elapsed_us: u64,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Playback {
    interval: f32,
    steps: Vec<Step>,
    image_step: u32,
    rgba_sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effects: Option<super::effect_report::EffectReport>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    schema: u32,
    launch: String,
    worker: u32,
    program_sha256: String,
    frame_sha256: String,
    playback: Playback,
}

fn launch(folder: &Path) -> Result<String> {
    std::path::absolute(folder)?
        .parent()
        .and_then(Path::file_name)
        .and_then(|s| s.to_str())
        .map(str::to_owned)
        .context("Missing playback launch")
}

impl Playback {
    pub fn presented(
        &mut self,
        player: &Player,
        interval: f32,
        advance: Advance,
        drawn: bool,
        pre_output_seconds: Option<f32>,
        elapsed: Duration,
    ) -> Result<()> {
        self.interval = interval;
        self.steps.push(Step {
            tick: player.relative(),
            engine: player.tick(),
            client_ticks: f64::from(float(player.local + 0xc0)) / f64::from(interval),
            effect_seconds: float(player.local + 0xc4),
            advance,
            drawn,
            pre_output_seconds,
            elapsed_us: elapsed.as_micros().try_into()?,
        });
        Ok(())
    }

    pub fn image(&mut self, step: u32, rgba: &[u8]) {
        self.image_step = step;
        self.rgba_sha256 = digest(rgba);
    }

    pub fn save_held_image(&self, folder: &Path, pixels: &[u8]) -> Result<()> {
        use std::{fs::File, io::Write};
        ensure!(
            digest(pixels) == self.rgba_sha256,
            "Held image differs from playback"
        );
        File::create_new(folder.join("held.rgba"))?.write_all(pixels)?;
        Ok(())
    }

    pub fn save(self, folder: &Path) -> Result<()> {
        let record = Record {
            schema: 1,
            launch: launch(folder)?,
            worker: std::process::id(),
            program_sha256: sha(&std::env::current_exe()?)?,
            frame_sha256: sha(&folder.join("frame.json"))?,
            playback: self,
        };
        save(&folder.join("playback.json"), &record)
    }

    pub fn check_file(folder: &Path, shot: &Shot, row: &Value, measured: bool) -> Result<()> {
        let record: Record = serde_json::from_value(document(&folder.join("playback.json"))?)?;
        ensure!(
            record.schema == 1
                && record.launch == launch(folder)?
                && record.worker != 0
                && record.program_sha256 == sha(&std::env::current_exe()?)?
                && record.frame_sha256 == sha(&folder.join("frame.json"))?,
            "Playback record belongs to another launch or image"
        );
        let first = if measured {
            let proof = document(&folder.join("visibility.json"))?;
            serde_json::from_value(proof["passes"][0]["step"].clone())?
        } else {
            WARMUP
        };
        let trial: Trial = row
            .get("effect_trial")
            .cloned()
            .map(serde_json::from_value)
            .transpose()?
            .unwrap_or_default();
        let requested = trial.match_clock()
            && measured
            && std::env::var_os("REPLAYLAB_DIAGNOSTICS").is_some()
            && std::env::var_os("REPLAYLAB_EFFECT_REPORT").is_some();
        ensure!(
            matches!((requested, &record.playback.effects), (false, None))
                || requested && record.playback.effects.as_ref().is_some_and(|r| r.valid()),
            "Unexpected or incomplete effect report"
        );
        record.playback.check(shot, row, first, trial)
    }

    fn check(&self, shot: &Shot, row: &Value, first: u32, trial: Trial) -> Result<()> {
        let ticks = trial.lead(shot);
        let lead = trial.arrival(ticks);
        let history = lead - WARMUP;
        ensure!(
            self.interval > 0.
                && self.interval < 0.1
                && (1..=4097).contains(&self.steps.len())
                && row["endpoint_checks"] == 4 + 2 * self.steps.len()
                && self.rgba_sha256 == row["rgba_sha256"]
                && first.checked_add(history) == Some(self.image_step)
                && self.image_step >= lead
                && self.image_step < self.steps.len() as u32,
            "Wrong playback length, interval or image step"
        );
        let mut last_us = 0;
        for (i, step) in self.steps.iter().enumerate() {
            let index = i as u32;
            let remaining = if trial.continuous() {
                0
            } else {
                ticks.saturating_sub(trial.advances(index))
            };
            let intermediate = trial.reuses_packet(index, lead);
            let action = match (index <= lead, shot.lead() > WARMUP || trial.pulse()) {
                (_, _) if trial.inspect() && index > self.image_step => Advance::Inspect,
                (_, _) if trial.held_ticks() && index % 2 == 1 => Advance::PausedCommand,
                (_, _) if trial.held_frames() => Advance::PausedFrame,
                (_, _) if trial.continuous() => Advance::Held,
                (true, _) if intermediate => Advance::Intermediate,
                (true, false) => Advance::Tick,
                (true, true) => Advance::Replay,
                (false, true) if index == lead + 1 || trial.repeat_pause() => Advance::Pause,
                _ => Advance::Held,
            };
            ensure!(
                step.tick.checked_add(remaining) == Some(shot.tick)
                    && step.engine.checked_add(remaining) == Some(shot.engine_tick)
                    && step.advance == action
                    && step.drawn == (trial.all_output() || index >= trial.arrival(WARMUP - 2))
                    && step.elapsed_us >= last_us
                    && step.pre_output_seconds
                        == (trial.all_output() || index >= 3)
                            .then_some(trial.pre_time(trial.seconds(self.interval), index > lead))
                    && step.client_ticks
                        == f64::from(step.engine) + f64::from(trial.position(index, lead))
                    && step.effect_seconds.is_finite()
                    && (!trial.continuous()
                        || step.effect_seconds
                            == trial.held_duration(trial.seconds(self.interval)))
                    && (!matches!(action, Advance::Replay | Advance::Intermediate)
                        || step.effect_seconds == trial.seconds(self.interval))
                    && (action != Advance::Pause || step.effect_seconds == 0.),
                "Playback step {i} expected {}/{} {action:?}, got {}/{} {:?} (client {}, effect {}s, drawn {})",
                shot.tick.saturating_sub(remaining),
                shot.engine_tick.saturating_sub(remaining),
                step.tick,
                step.engine,
                step.advance,
                step.client_ticks,
                step.effect_seconds,
                step.drawn
            );
            last_us = step.elapsed_us;
        }
        Ok(())
    }
}

#[test]
fn presentation_variants_keep_integer_arrival() {
    for (mode, count, seconds, mid) in [
        (Trial::Early, 1, 1. / 64., 0.),
        (Trial::ShortInterval, 1, 1. / 128., 0.),
        (Trial::Twice, 2, 1. / 128., 0.),
        (Trial::Half, 2, 1. / 128., 0.5),
    ] {
        assert_eq!(mode.presentations(), count);
        assert_eq!(mode.seconds(1. / 64.), seconds);
        assert_eq!(mode.fraction(true), mid);
        assert_eq!(mode.fraction(false), 0.);
    }
}

#[test]
fn travel_after_an_odd_series_of_blocks() {
    let v = Trial::Scheduled;
    let lead = v.arrival(275);
    assert_eq!(lead, 548);
    for (step, tick, half, same) in [
        (0, 0, 0., false),
        (1, 1, 0.5, false),
        (2, 2, 0., false),
        (3, 2, 0.5, true),
        (547, 274, 0.5, true),
        (548, 275, 0., false),
        (549, 275, 0., false),
    ] {
        assert_eq!(
            (
                v.advances(step).min(275),
                v.position(step, lead),
                v.reuses_packet(step, lead)
            ),
            (tick, half, same)
        );
    }
    assert_eq!(
        (1..=lead).filter(|&i| !v.reuses_packet(i, lead)).count(),
        275
    );
}

#[test]
fn held_image_is_only_the_recorded_draw() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut trace = Playback::default();
    let source = [10, 20, 30, 255];
    trace.image(72, &source);
    assert!(
        trace
            .save_held_image(dir.path(), &[10, 20, 31, 255])
            .is_err()
    );
    assert!(dir.path().read_dir()?.next().is_none());
    trace.save_held_image(dir.path(), &source)?;
    assert_eq!(std::fs::read(dir.path().join("held.rgba"))?, source);
    assert!(trace.save_held_image(dir.path(), &source).is_err());
    Ok(())
}
