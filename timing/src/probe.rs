#![forbid(unsafe_code)]
use replay_timing::{Action, Command, Event, Failure, Recording, verify};
use std::io::{self, BufRead};
use std::num::NonZeroU32;
use std::process::ExitCode;

type Input<T> = Result<T, &'static str>;

fn nz(value: u32) -> Input<NonZeroU32> {
    NonZeroU32::new(value).ok_or("zero count")
}

fn numbers(line: &str) -> Input<Vec<u32>> {
    line.split_ascii_whitespace()
        .map(|t| t.parse().map_err(|_| "invalid value"))
        .collect()
}

fn bit(n: u32) -> Input<bool> {
    match n {
        0 => Ok(false),
        1 => Ok(true),
        _ => Err("invalid bit"),
    }
}

fn event(line: &str) -> Input<Event> {
    let (label, rest) = line.split_once(' ').unwrap_or((line, ""));
    let fields = numbers(rest)?;
    use Event::*;
    Ok(match (label, fields.as_slice()) {
        ("F", []) => Reset,
        ("G", &[s]) => State(s),
        ("S", &[half_tick, server, client, n, s, c]) => Step {
            half_tick,
            server,
            client,
            advance: bit(n)?,
            simulation: bit(s)?,
            command: bit(c)?,
        },
        ("U", &[n]) => Services(nz(n)?),
        ("P", &[t]) => Pause(t),
        ("A", &[t]) => Reached(t),
        ("D", &[demo, engine_half]) => Display { demo, engine_half },
        ("R", &[engine, h]) => Release {
            engine,
            half: bit(h)?,
        },
        ("J", &[from, target, cp]) => Jump {
            from,
            target,
            checkpoint: (cp > 0).then_some(cp),
        },
        ("T", &[t]) => Begin(t),
        ("B", &[before, count, last, requested, f]) => Packets {
            before,
            count,
            last,
            requested,
            flush: bit(f)?,
        },
        ("O", &[t]) => Done(t),
        ("C", &[t]) => Finish(t),
        _ => return Err("unknown observation"),
    })
}

fn command(fields: &[u32]) -> Input<Command> {
    let &[idle, target, wait, display, resume] = fields else {
        return Err("bad request");
    };
    let action = match (target, wait, bit(resume)?) {
        (0, 0, true) => Action::Play,
        (0, _, _) | (_, 0, false) => return Err("invalid transition"),
        (_, 0, true) => Action::PlayAndSeek(target),
        (_, _, true) => Action::PlaySeekAndHold {
            target,
            wait: nz(wait)?,
        },
        (_, _, false) => Action::SeekAndHold {
            target,
            wait: nz(wait)?,
        },
    };
    Ok(Command {
        idle: nz(idle)?,
        display,
        action,
    })
}

fn write_prediction(mut out: impl io::Write, event: Event) -> io::Result<()> {
    use Event::*;
    match event {
        Reset => writeln!(out, "? F"),
        State(s) => writeln!(out, "? G {s}"),
        Step {
            half_tick,
            server,
            client,
            advance,
            simulation,
            command,
        } => writeln!(
            out,
            "? S {half_tick} {server} {client} {} {} {}",
            u8::from(advance),
            u8::from(simulation),
            u8::from(command)
        ),
        Services(n) => writeln!(out, "? U {n}"),
        Pause(t) => writeln!(out, "? P {t}"),
        Reached(t) => writeln!(out, "? A {t}"),
        Display { demo, engine_half } => writeln!(out, "? D {demo} {engine_half}"),
        Release { engine, half } => writeln!(out, "? R {engine} {}", u8::from(half)),
        Jump {
            from,
            target,
            checkpoint,
        } => writeln!(out, "? J {from} {target} {}", checkpoint.unwrap_or(0)),
        Begin(t) => writeln!(out, "? T {t}"),
        Packets {
            before,
            count,
            last,
            requested,
            flush,
        } => writeln!(
            out,
            "? B {before} {count} {last} {requested} {}",
            u8::from(flush)
        ),
        Done(t) => writeln!(out, "? O {t}"),
        Finish(t) => writeln!(out, "? C {t}"),
    }
}

fn send(prediction: &replay_timing::Prediction) -> io::Result<()> {
    use io::Write;
    let mut out = io::BufWriter::new(io::stdout().lock());
    writeln!(out, "PREDICTION 1 {}", prediction.events().len())?;
    for &e in prediction.events() {
        write_prediction(&mut out, e)?;
    }
    writeln!(out, "END {}", prediction.events().len())?;
    out.flush()
}

fn run() -> Input<ExitCode> {
    let mut args = std::env::args_os().skip(1);
    let plan = match (args.next(), args.next()) {
        (None, None) => false,
        (Some(a), None) if a == "--plan" => true,
        (Some(a), None) if a == "--help" => {
            println!(
                "timing-proof [--plan] < data\nBy default verify a header and measured events. --plan accepts only a header and prints predicted events. Neither mode certifies rendered images."
            );
            return Ok(ExitCode::SUCCESS);
        }
        _ => return Err("unexpected option"),
    };
    let mut lines = io::stdin().lock().lines();
    let first = lines
        .next()
        .ok_or("missing input")?
        .map_err(|_| "unreadable index")?;
    let header = numbers(&first)?;
    let &[offset, end, len, ref rest @ ..] = header.as_slice() else {
        return Err("missing index");
    };
    let (ticks, input) = rest.split_at_checked(len as usize).ok_or("short index")?;
    let index = Recording::new(offset, end, ticks).map_err(|_| "invalid recording")?;
    let (&opening, moves) = input.split_first().ok_or("missing first display")?;
    let commands = moves.chunks(5).map(command).collect::<Input<Vec<_>>>()?;
    if plan {
        if lines.next().is_some() {
            return Err("prediction accepts a header only");
        }
        return match replay_timing::predict(index, opening, &commands) {
            Ok(p) => {
                send(&p).map_err(|_| "incomplete prediction output")?;
                Ok(ExitCode::SUCCESS)
            }
            Err(Failure::Invalid(cause)) => {
                println!("UNCONFIRMED {cause:?}");
                Ok(ExitCode::from(2))
            }
            Err(Failure::Diverged { .. }) => Err("unexpected observations"),
        };
    }
    let mut bad = false;
    let stream = lines.map_while(|line| match line.ok().and_then(|s| event(&s).ok()) {
        Some(value) => Some(value),
        None => {
            bad = true;
            None
        }
    });
    let outcome = verify(index, opening, &commands, stream);
    if bad {
        return Err("malformed evidence");
    }
    Ok(match outcome {
        Ok(v) => {
            let (n, s, b, d) = v.counts();
            println!("MATCH {n} {s} {b} {d}");
            ExitCode::SUCCESS
        }
        Err(Failure::Invalid(cause)) => {
            println!("UNCONFIRMED {cause:?}");
            ExitCode::from(2)
        }
        Err(Failure::Diverged {
            position,
            expected,
            observed,
        }) => {
            if observed.is_none() {
                println!("INCOMPLETE {position} {expected:?}");
                ExitCode::from(2)
            } else {
                println!("DIFFERENT {position} {expected:?} {observed:?}");
                ExitCode::from(1)
            }
        }
    })
}

fn main() -> ExitCode {
    match run() {
        Ok(exit) => exit,
        Err(e) => {
            eprintln!("{e}");
            ExitCode::from(2)
        }
    }
}
