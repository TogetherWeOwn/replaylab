//! Pure replay clock for an indexed 64 Hz recording played at a fixed 128 Hz.
//! The client and server tick fields describe the last observed advance event.
#![forbid(unsafe_code)]

const LIMIT: u32 = 100;
const MAX_SPAN: u32 = 1_000_000;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Recording<'a> {
    offset: u32,
    end: u32,
    checkpoints: &'a [u32],
}

impl<'a> Recording<'a> {
    pub fn new(offset: u32, end: u32, checkpoints: &'a [u32]) -> Result<Self, Invalid> {
        if !(3..=MAX_SPAN).contains(&end)
            || offset > (u32::MAX / 2).saturating_sub(end + 1)
            || checkpoints.first() != Some(&1)
            || !checkpoints.windows(2).all(|p| p[0] < p[1])
            || checkpoints.last().is_none_or(|&t| t > end)
        {
            return Err(Invalid::Index);
        }
        Ok(Self {
            offset,
            end,
            checkpoints,
        })
    }

    pub fn plan(self, request: Request) -> Result<Jump, Invalid> {
        let Request {
            origin,
            target,
            prior_command,
            first_unread,
        } = request;
        if origin == 0 || origin > self.end || origin == target || target == 0 || target > self.end
        {
            return Err(Invalid::Destination);
        }
        let n = self.checkpoints.partition_point(|&x| x <= target);
        let seed = self.checkpoints[n - 1];
        let source = if origin > target || seed > origin {
            if first_unread.is_some() {
                return Err(Invalid::Interval);
            }
            Source::Checkpoint(seed)
        } else {
            let cursor = first_unread.ok_or(Invalid::Interval)?;
            Source::Continuing {
                previous: origin,
                first_unread: cursor,
            }
        };
        jump(self, source, target, prior_command)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Request {
    pub origin: u32,
    pub target: u32,
    pub prior_command: bool,
    pub first_unread: Option<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Frame {
    pub half_tick: u32,
    pub server: u32,
    pub advances: bool,
    pub simulation_tick: bool,
    pub command_tick: bool,
}

impl Frame {
    pub fn client(self) -> u32 {
        self.half_tick / 2
    }

    fn sample(
        half_tick: u32,
        lead: u32,
        advances: bool,
        simulation_tick: bool,
        command_tick: bool,
    ) -> Self {
        Self {
            half_tick,
            server: half_tick / 2 - lead,
            advances,
            simulation_tick,
            command_tick,
        }
    }

    fn running(half_tick: u32) -> Self {
        let whole = half_tick.is_multiple_of(2);
        Self::sample(half_tick, u32::from(whole), true, whole, whole)
    }

    fn reached(half_tick: u32) -> Self {
        Self::sample(half_tick, 0, true, false, false)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Source {
    Checkpoint(u32),
    Continuing { previous: u32, first_unread: u32 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Block {
    pub before: u32,
    pub first: u32,
    pub last: u32,
    pub full: bool,
    pub flush: bool,
    pub frame: Frame,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Completion {
    pub requested: u32,
    pub reported: u32,
    pub after_frames: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Jump {
    offset: u32,
    end: u32,
    pub blocks: Vec<Block>,
    pub completion: Completion,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Invalid {
    Opening,
    Interval,
    Hold,
    UnverifiedPausedSeek,
    PredictionTooLong,
    Destination,
    Index,
}

impl Recording<'_> {
    pub fn opening(self, stop: u32) -> Result<Vec<Frame>, Invalid> {
        if !(3..=self.end).contains(&stop) {
            return Err(Invalid::Opening);
        }
        let start = 2 * (self.offset + 1);
        let last = 2 * (self.offset + stop);
        let mut frames = vec![
            Frame::running(start + 1),
            Frame::running(start + 2),
            Frame::sample(start + 3, 1, false, false, false),
            Frame::sample(start + 4, 2, true, true, true),
        ];
        frames.extend((start + 3..=last).map(Frame::running));
        frames.push(Frame::reached(last));
        Ok(frames)
    }
}
fn jump(
    record: Recording<'_>,
    source: Source,
    target: u32,
    prior_command: bool,
) -> Result<Jump, Invalid> {
    if target == 0 || target > record.end {
        return Err(Invalid::Destination);
    }
    let (mut first, mut before, mut full) = match source {
        Source::Checkpoint(t) if t > 0 && t <= target => (t, t, true),
        Source::Continuing {
            previous,
            first_unread,
        } if previous > 0
            && previous < target
            && previous < first_unread
            && first_unread <= record.end =>
        {
            (first_unread, previous, false)
        }
        _ => return Err(Invalid::Interval),
    };
    let mut blocks = Vec::new();
    loop {
        let i = blocks.len();
        let last = target.clamp(first, first + LIMIT - 1);
        let half = (i % 2) as u32;
        let increment = i != 0 && half == 0;
        let command = if i == 0 { !prior_command } else { increment };
        let frame = Frame::sample(
            2 * (last + record.offset) + half,
            0,
            true,
            increment,
            command,
        );
        blocks.push(Block {
            first,
            last,
            before,
            full,
            flush: last >= target,
            frame,
        });
        let cursor = last + u32::from(increment);
        if cursor >= target {
            let completion = Completion {
                requested: target,
                reported: cursor,
                after_frames: blocks.len(),
            };
            return Ok(Jump {
                offset: record.offset,
                end: record.end,
                blocks,
                completion,
            });
        }
        full = false;
        before = last;
        first = last + 1;
    }
}

impl Jump {
    pub fn travel(&self, destination: u32, held_frames: usize) -> Result<Vec<Frame>, Invalid> {
        let last = self.blocks.last().ok_or(Invalid::Interval)?;
        if destination <= last.last || destination > self.end {
            return Err(Invalid::Destination);
        }
        if held_frames > MAX_SPAN as usize {
            return Err(Invalid::Hold);
        }
        let end = 2 * (self.offset + destination);
        let mut out = Vec::new();
        let begin = if held_frames == 0 {
            let delta = match self.blocks.len() {
                1 => 1,
                n if n.is_multiple_of(2) => 2,
                _ => 3,
            };
            let first = 2 * (self.offset + last.last) + delta;
            if first > end {
                return Err(Invalid::Destination);
            }
            if delta == 1 {
                out.push(Frame::sample(first, 0, false, false, false));
                first + 1
            } else {
                first
            }
        } else {
            let held = last.frame.half_tick + 1;
            if held + 2 >= end {
                return Err(Invalid::Destination);
            }
            let whole = held.is_multiple_of(2);
            let lead = u32::from(whole);
            // The first sample on release is still the held value.
            for j in 0..=held_frames {
                let command = (j % 2 == 0) == whole;
                out.push(Frame::sample(held, lead, command, j == 0 && whole, command));
            }
            if whole {
                out.push(Frame::sample(held + 1, 1, false, false, false));
                out.push(Frame::sample(held + 2, 2, true, true, true));
            }
            held + 1
        };
        out.extend((begin..=end).map(Frame::running));
        out.push(Frame::reached(end));
        Ok(out)
    }
}

#[path = "chain.rs"]
pub mod sequence;
