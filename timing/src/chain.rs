//! Replay a sequence of observed 64 Hz demo commands at a fixed 128 Hz.
//! Each move starts at the last display. Only the two input hold lengths are timed.
#![forbid(unsafe_code)]
use super::{Frame, Invalid, Jump, Recording, Request};

use std::num::NonZeroU32;

#[derive(Debug, Clone, Copy)]
pub enum Pause {
    None,
    Retained(NonZeroU32),
    Requested(NonZeroU32),
}

impl Pause {
    pub fn steps(self) -> u32 {
        match self {
            Self::None => 0,
            Self::Retained(n) | Self::Requested(n) => n.get(),
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Move {
    pub held_before: u32,
    pub target: u32,
    pub held_after: Pause,
    pub display: u32,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Halt {
    pub pause_tick: u32,
    pub resume_tick: u32,
    pub resume_half: bool,
}

pub struct Segment {
    pub previous: u32,
    pub idle: Idle,
    pub jump: Jump,
    pub halt: Option<Halt>,
    pub travel: Vec<Frame>,
}

#[derive(Clone)]
pub struct Idle {
    time: u32,
    length: std::ops::Range<u32>,
}
impl Iterator for Idle {
    type Item = Frame;
    fn next(&mut self) -> Option<Frame> {
        let n = self.length.next()?;
        let pulse = n % 2 != 0;
        Some(Frame {
            half_tick: 2 * self.time,
            server: self.time,
            advances: pulse,
            simulation_tick: false,
            command_tick: pulse,
        })
    }
}

#[derive(Clone)]
pub struct Sequence<'a> {
    index: Recording<'a>,
    displayed: u32,
}

impl<'a> Sequence<'a> {
    pub fn start(index: Recording<'a>, displayed: u32) -> Result<(Self, Vec<Frame>), Invalid> {
        let opening = index.opening(displayed)?;
        Ok((Self { index, displayed }, opening))
    }

    pub fn resume(
        &mut self,
        held_before: u32,
        destination: u32,
    ) -> Result<(Idle, Vec<Frame>), Invalid> {
        if held_before == 0 || held_before > 1_000_000 {
            return Err(Invalid::Hold);
        }
        let tick = self.displayed + self.index.offset;
        if destination <= self.displayed || destination > self.index.end {
            return Err(Invalid::Destination);
        }
        let idle = Idle {
            time: tick,
            length: 0..held_before,
        };
        let pulse = !held_before.is_multiple_of(2);
        let mut frames = vec![
            Frame::sample(tick * 2, 0, pulse, false, pulse),
            Frame::sample(tick * 2 + 1, 0, false, false, false),
        ];
        let stop = 2 * (destination + self.index.offset);
        frames.extend((tick * 2 + 2..=stop).map(Frame::running));
        frames.push(Frame::reached(stop));
        self.displayed = destination;
        Ok((idle, frames))
    }

    pub fn advance(&mut self, q: Move) -> Result<Segment, Invalid> {
        if q.held_before == 0 || q.held_before > 1_000_000 {
            return Err(Invalid::Hold);
        }
        let previous = self.displayed;
        let idle = Idle {
            time: previous + self.index.offset,
            length: 0..q.held_before,
        };
        let same_interval = previous < q.target
            && !self
                .index
                .checkpoints
                .iter()
                .any(|&v| v > previous && v <= q.target);
        let cursor = same_interval.then_some(previous + 5);
        let jump = self.index.plan(Request {
            origin: previous,
            target: q.target,
            prior_command: q.held_before.is_multiple_of(2),
            first_unread: cursor,
        })?;
        let held = q.held_after.steps();
        let travel;
        let halt = if let (Pause::Retained(wait), [block]) = (q.held_after, jump.blocks.as_slice())
            && previous < q.target
            && block.full
        {
            if wait.get() < 2 {
                return Err(Invalid::Hold);
            }
            let mut at_target = Sequence {
                index: self.index,
                displayed: q.target,
            };
            let (mut frozen, running) = at_target.resume(wait.get(), q.display)?;
            let tick = block.frame.client();
            let first = Frame::sample(tick * 2 + 1, 0, false, false, false);
            frozen.next();
            travel = std::iter::once(first)
                .chain(frozen)
                .chain(running)
                .collect();
            Some(Halt {
                pause_tick: tick,
                resume_tick: tick,
                resume_half: false,
            })
        } else if held > 0 {
            travel = jump.travel(q.display, held as usize)?;
            let last = jump.blocks.last().ok_or(Invalid::Interval)?.frame.half_tick;
            Some(Halt {
                pause_tick: last.div_ceil(2),
                resume_tick: last / 2 + 1,
                resume_half: last.is_multiple_of(2),
            })
        } else {
            travel = jump.travel(q.display, 0)?;
            None
        };
        self.displayed = q.display;
        Ok(Segment {
            previous,
            idle,
            jump,
            halt,
            travel,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn demo() -> Recording<'static> {
        Recording::new(101, 21000, &[1, 3841, 7681, 11521, 15361, 19201]).unwrap()
    }
    fn first() -> Move {
        Move {
            held_before: 5,
            target: 8927,
            held_after: Pause::None,
            display: 9202,
        }
    }
    #[test]
    fn paused_forward_and_rewind_hold_different_phases_of_the_same_tick() {
        let (mut series, _) = Sequence::start(demo(), 2047).unwrap();
        let movement = Move {
            target: 7780,
            held_after: Pause::Retained(NonZeroU32::new(7).unwrap()),
            ..first()
        };
        let forward = series.advance(movement).unwrap();
        let rewind = series.advance(movement).unwrap();
        let here = (7780 + demo().offset) * 2;
        assert_eq!(forward.halt.unwrap().resume_tick, here / 2);
        assert_eq!(rewind.halt.unwrap().resume_tick, here / 2 + 1);
        assert_eq!(forward.travel[0].half_tick, here + 1);
        assert!(forward.travel[1..8].iter().all(|f| f.half_tick == here));
        assert!(rewind.travel[..8].iter().all(|f| f.half_tick == here + 1));
        assert_eq!(forward.travel[8].half_tick, here + 1);
        assert_eq!(forward.travel.len(), rewind.travel.len() + 1);
    }
    #[test]
    fn change_direction_and_resume_from_the_actual_display() {
        let (mut c, s) = Sequence::start(demo(), 2047).unwrap();
        assert_eq!(s.last().unwrap().client(), 2148);
        let a = c.advance(first()).unwrap();
        assert_eq!(
            a.idle.map(|f| f.command_tick).collect::<Vec<_>>(),
            [false, true, false, true, false]
        );
        assert_eq!(a.jump.blocks[0].first, 7681);
        assert!(a.jump.blocks[0].frame.command_tick);
        assert_eq!(a.jump.completion.reported, 8928);
        assert!(a.halt.is_none());
        let b = c
            .advance(Move {
                held_before: 6,
                held_after: Pause::Retained(NonZeroU32::new(12).unwrap()),
                ..first()
            })
            .unwrap();
        assert_eq!(b.previous, 9202);
        assert!(b.jump.blocks[0].full);
        assert!(!b.jump.blocks[0].frame.command_tick);
        assert_eq!(
            b.halt,
            Some(Halt {
                pause_tick: 9028,
                resume_tick: 9029,
                resume_half: true
            })
        );
        assert_eq!(b.travel.last().unwrap().client(), 9303);
    }
    #[test]
    fn resume_without_seek_holds_last_display_one_frame() {
        let (mut c, _) = Sequence::start(demo(), 950).unwrap();
        let (_, frames) = c.resume(383, 951).unwrap();
        assert_eq!(frames.len(), 4);
        assert!(frames[0].command_tick);
        assert_eq!(frames[0].half_tick, 2102);
        assert_eq!(frames[1].half_tick, 2103);
        assert_eq!(frames.last().unwrap().client(), 1052);
        let (_, more) = c.resume(384, 955).unwrap();
        assert_eq!(more.len(), 10);
        assert!(!more[0].command_tick);
        assert!(c.resume(0, 956).is_err());
        assert_eq!(c.displayed, 955);
    }

    #[test]
    fn small_forward_move_consumes_one_unread_packet() {
        let (mut c, _) = Sequence::start(demo(), 1950).unwrap();
        let change = c
            .advance(Move {
                target: 1952,
                display: 1964,
                ..first()
            })
            .unwrap();
        let b = change.jump.blocks[0];
        assert!(!b.full);
        assert_eq!((b.first, b.last), (1955, 1955));
        assert_eq!(change.jump.completion.reported, 1955);
    }
    #[test]
    fn crossed_checkpoint_starts_new_state() {
        let (mut c, _) = Sequence::start(demo(), 1000).unwrap();
        let change = c
            .advance(Move {
                target: 3841,
                display: 3900,
                ..first()
            })
            .unwrap();
        let b = change.jump.blocks[0];
        assert!(b.full);
        assert_eq!((b.first, b.last), (3841, 3841));
    }
    #[test]
    fn missing_display_invalidates_move_without_replacing_prior_state() {
        let (mut c, _) = Sequence::start(demo(), 9202).unwrap();
        let failed = c.advance(Move {
            target: 9201,
            display: 9202,
            held_after: Pause::Retained(NonZeroU32::new(7).unwrap()),
            ..first()
        });
        assert!(matches!(failed, Err(Invalid::Destination)));
        assert_eq!(c.displayed, 9202);
        assert!(
            c.advance(Move {
                held_before: 0,
                ..first()
            })
            .is_err()
        );
        assert_eq!(c.displayed, 9202);
    }
}
