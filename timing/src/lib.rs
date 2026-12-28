//! Offline timing proof for a continuous sequence of recorded demo commands.
//! A successful readout attests only to the supplied events, never to rendering.
#![forbid(unsafe_code)]
mod playback;
use playback::{
    Frame,
    sequence::{Move, Pause, Sequence},
};
pub use playback::{Invalid, Recording};

use std::num::NonZeroU32;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Action {
    Play,
    PlayAndSeek(u32),
    SeekAndHold { target: u32, wait: NonZeroU32 },
    PlaySeekAndHold { target: u32, wait: NonZeroU32 },
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Command {
    pub idle: NonZeroU32,
    pub action: Action,
    pub display: u32,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Event {
    Reset,
    State(u32),
    Step {
        half_tick: u32,
        server: u32,
        client: u32,
        advance: bool,
        simulation: bool,
        command: bool,
    },
    Services(NonZeroU32),
    Pause(u32),
    Reached(u32),
    Display {
        demo: u32,
        engine_half: u32,
    },
    Release {
        engine: u32,
        half: bool,
    },
    Jump {
        from: u32,
        target: u32,
        checkpoint: Option<u32>,
    },
    Begin(u32),
    Packets {
        before: u32,
        count: u32,
        last: u32,
        requested: u32,
        flush: bool,
    },
    Done(u32),
    Finish(u32),
}

impl From<Frame> for Event {
    fn from(f: Frame) -> Self {
        Self::Step {
            half_tick: f.half_tick,
            server: f.server,
            client: f.client(),
            advance: f.advances,
            simulation: f.simulation_tick,
            command: f.command_tick,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Failure {
    Invalid(Invalid),
    Diverged {
        position: usize,
        expected: Option<Event>,
        observed: Option<Event>,
    },
}
impl From<Invalid> for Failure {
    fn from(value: Invalid) -> Self {
        Self::Invalid(value)
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct Verified {
    position: usize,
    steps: usize,
    batches: usize,
    displays: usize,
}

impl Verified {
    pub fn counts(&self) -> (usize, usize, usize, usize) {
        (self.position, self.steps, self.batches, self.displays)
    }
}

struct Readout<I> {
    input: I,
    checked: Verified,
}
impl<I: Iterator<Item = Event>> Consumer for Readout<I> {
    fn expect(&mut self, expected: Event) -> Result<(), Failure> {
        let observed = self.input.next();
        if observed != Some(expected) {
            return Err(Failure::Diverged {
                position: self.checked.position,
                expected: Some(expected),
                observed,
            });
        }
        self.checked.position += 1;
        match expected {
            Event::Step { .. } => self.checked.steps += 1,
            Event::Packets { .. } => self.checked.batches += 1,
            Event::Display { .. } => self.checked.displays += 1,
            _ => {}
        }
        Ok(())
    }
}

trait Consumer {
    fn expect(&mut self, event: Event) -> Result<(), Failure>;
    fn display(&mut self, demo: u32, engine: u32) -> Result<(), Failure> {
        self.expect(Event::Pause(engine))?;
        self.expect(Event::Reached(demo))?;
        self.expect(Event::Display {
            demo,
            engine_half: engine * 2,
        })
    }

    fn advance(&mut self, frames: impl IntoIterator<Item = Frame>) -> Result<(), Failure> {
        frames.into_iter().try_for_each(|f| self.expect(f.into()))
    }
}
impl<I: Iterator<Item = Event>> Readout<I> {
    fn close(mut self) -> Result<Verified, Failure> {
        if let Some(extra) = self.input.next() {
            return Err(Failure::Diverged {
                position: self.checked.position,
                expected: None,
                observed: Some(extra),
            });
        }
        Ok(self.checked)
    }
}

/// Validate the complete recording prefix and every requested transition together.
/// No partially verified state escapes if a move or the final readout fails.
pub fn verify(
    index: Recording<'_>,
    opening: u32,
    commands: &[Command],
    events: impl IntoIterator<Item = Event>,
) -> Result<Verified, Failure> {
    let mut r = Readout {
        input: events.into_iter(),
        checked: Verified {
            position: 0,
            steps: 0,
            batches: 0,
            displays: 0,
        },
    };
    walk(index, opening, commands, &mut r)?;
    r.close()
}

/// A timing prediction contains no observed events or image verdict.
#[derive(Debug, PartialEq, Eq)]
pub struct Prediction(Vec<Event>);

impl Prediction {
    pub fn events(&self) -> &[Event] {
        &self.0
    }
}

impl Consumer for Prediction {
    fn expect(&mut self, event: Event) -> Result<(), Failure> {
        if self.0.len() >= 4_000_000 {
            return Err(Invalid::PredictionTooLong.into());
        }
        self.0
            .try_reserve(1)
            .map_err(|_| Invalid::PredictionTooLong)?;
        self.0.push(event);
        Ok(())
    }
}

/// Generate time points for all requested moves. A rejected request yields no prefix.
pub fn predict(
    index: Recording<'_>,
    opening: u32,
    commands: &[Command],
) -> Result<Prediction, Failure> {
    let mut prediction = Prediction(Vec::new());
    walk(index, opening, commands, &mut prediction)?;
    Ok(prediction)
}

fn walk(
    index: Recording<'_>,
    opening: u32,
    commands: &[Command],
    r: &mut impl Consumer,
) -> Result<(), Failure> {
    let one = Event::Services(NonZeroU32::MIN);
    let (mut series, frames) = Sequence::start(index, opening)?;
    let offset = frames.last().ok_or(Invalid::Opening)?.client() - opening;
    r.expect(Event::Reset)?;
    r.expect(Event::State(6))?;
    for (i, f) in frames.into_iter().enumerate() {
        r.expect(f.into())?;
        if i < 4 {
            r.expect(one)?;
        }
        if i == 3 {
            r.expect(Event::State(7))?;
        }
    }
    r.display(opening, opening + offset)?;
    let mut current = opening;
    for &Command {
        idle,
        action,
        display,
    } in commands
    {
        let start = Event::Release {
            engine: current + offset,
            half: false,
        };
        let (target, pause) = match action {
            Action::Play => {
                let (hold, travel) = series.resume(idle.get(), display)?;
                r.advance(hold)?;
                r.expect(start)?;
                r.advance(travel)?;
                r.display(display, display + offset)?;
                current = display;
                continue;
            }
            Action::PlayAndSeek(t) => (t, Pause::None),
            Action::SeekAndHold { target, wait } => (target, Pause::Retained(wait)),
            Action::PlaySeekAndHold { target, wait } => (target, Pause::Requested(wait)),
        };
        let segment = series.advance(Move {
            held_before: idle.get(),
            target,
            held_after: pause,
            display,
        })?;
        r.advance(segment.idle)?;
        if !matches!(action, Action::SeekAndHold { .. }) {
            r.expect(start)?;
        }
        let jump = &segment.jump;
        let first = jump.blocks.first().ok_or(Invalid::Interval)?;
        r.expect(Event::Jump {
            from: segment.previous,
            target,
            checkpoint: first.full.then_some(first.first),
        })?;
        r.expect(Event::Begin(target))?;
        if matches!(action, Action::PlaySeekAndHold { .. }) {
            r.expect(Event::Pause(current + offset))?;
        }
        let retained_forward = matches!(pause, Pause::Retained(_)) && current < target;
        for (i, block) in jump.blocks.iter().enumerate() {
            r.expect(Event::Packets {
                before: block.before,
                count: block.last - block.first + 1,
                last: block.last,
                requested: target,
                flush: block.flush,
            })?;
            if retained_forward && (i > 0 || !block.full) {
                return Err(Invalid::UnverifiedPausedSeek.into());
            }
            if block.full {
                r.expect(Event::Reset)?;
                r.expect(Event::State(7))?;
            }
            r.expect(block.frame.into())?;
            r.expect(one)?;
        }
        r.expect(Event::Done(jump.completion.reported))?;
        r.expect(Event::Finish(target))?;
        let mut travel = segment.travel.into_iter();
        if let Some(h) = segment.halt {
            r.expect(Event::Pause(h.pause_tick))?;
            r.advance(travel.by_ref().take(pause.steps() as usize))?;
            r.expect(Event::Release {
                engine: h.resume_tick,
                half: h.resume_half,
            })?;
        }
        r.advance(travel)?;
        r.display(display, display + offset)?;
        current = display;
    }
    Ok(())
}
