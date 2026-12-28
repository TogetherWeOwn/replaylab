//! Demo runner implementations for parser execution.
//!
//! This module provides the [`DemoRunner`] trait which defines methods for
//! controlling replay parsing execution.

use crate::error::ParserError;
use crate::parser::demo::DemoMessages;
use crate::parser::Parser;
use crate::proto::*;
use crate::reader::*;
use crate::stream::reader::read_message_if;
use std::cmp::min;
use std::mem;

/// Trait for controlling replay parsing execution.
///
/// Provides methods to run the parser to completion, to a specific tick,
/// or to jump to a tick without full processing.
pub trait DemoRunner {
    /// Processes the entire replay from start to finish.
    ///
    /// This method processes all demo commands sequentially, calling registered
    /// observers for each event. The final packet is [`CDemoFileInfo`].
    ///
    /// # Errors
    ///
    /// Returns [`ParserError`] if parsing fails.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use source2_demo::prelude::*;
    ///
    /// # fn main() -> anyhow::Result<()> {
    /// let replay = std::fs::read("replay.dem")?;
    /// let mut parser = Parser::new(&replay)?;
    /// parser.register_observer::<MyObserver>();
    /// parser.run_to_end()?;
    /// # Ok(())
    /// # }
    /// # #[derive(Default)]
    /// # struct MyObserver;
    /// # impl Observer for MyObserver {}
    /// ```
    fn run_to_end(&mut self) -> Result<(), ParserError>;

    /// Processes the replay up to a specific tick.
    ///
    /// Stops parsing when the specified tick is reached. All observers are
    /// called for events up to and including the target tick.
    ///
    /// # Arguments
    ///
    /// * `target_tick` - The tick to parse up to (inclusive)
    ///
    /// # Errors
    ///
    /// Returns [`ParserError`] if parsing fails.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use source2_demo::prelude::*;
    ///
    /// # fn main() -> anyhow::Result<()> {
    /// let replay = std::fs::File::open("replay.dem")?;
    /// let mut parser = Parser::from_reader(&replay)?;
    ///
    /// // Process first 5 minutes (30 ticks per second * 60 seconds * 5 minutes)
    /// parser.run_to_tick(9000)?;
    /// # Ok(())
    /// # }
    /// ```
    fn run_to_tick(&mut self, target_tick: u32) -> Result<(), ParserError>;

    /// Jumps to a specific tick without full processing.
    ///
    /// This is an optimized method that seeks to the target tick without
    /// calling observers for intermediate events. Useful for jumping to
    /// a specific point in a replay quickly.
    ///
    /// After jumping, you can continue parsing normally with observers active.
    ///
    /// # Arguments
    ///
    /// * `target_tick` - The tick to jump to
    ///
    /// # Errors
    ///
    /// Returns [`ParserError`] if seeking fails.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use source2_demo::prelude::*;
    ///
    /// # fn main() -> anyhow::Result<()> {
    /// let replay = std::fs::File::open("replay.dem")?;
    /// let mut parser = Parser::from_reader(&replay)?;
    ///
    /// // Jump to 10 minutes in
    /// parser.jump_to_tick(18000)?;
    ///
    /// // Now register observers and continue
    /// parser.register_observer::<MyObserver>();
    /// parser.run_to_tick(20000)?;
    /// # Ok(())
    /// # }
    /// # #[derive(Default)]
    /// # struct MyObserver;
    /// # impl Observer for MyObserver {}
    /// ```
    fn jump_to_tick(&mut self, target_tick: u32) -> Result<(), ParserError>;
}

impl<'a, R> DemoRunner for Parser<'a, R>
where
    R: BitsReader + MessageReader,
{
    fn run_to_end(&mut self) -> Result<(), ParserError> {
        self.prologue()?;

        while let Some(message) = self.reader.read_next_message()? {
            self.on_tick_start(message.tick)?;
            self.on_demo_command(message.msg_type, message.buf.as_slice())?;
        }
        self.on_tick_end()?;

        Ok(())
    }

    fn run_to_tick(&mut self, target_tick: u32) -> Result<(), ParserError> {
        assert!(target_tick > self.context.tick || self.context.tick == u32::MAX);

        self.prologue()?;

        let target_tick = min(target_tick, self.last_tick);

        while let Some(message) = self.reader.read_next_message()? {
            self.on_tick_start(message.tick)?;
            self.on_demo_command(message.msg_type, message.buf.as_slice())?;
            if self.context.tick >= target_tick {
                self.on_tick_end()?;
                break;
            }
        }

        Ok(())
    }

    fn jump_to_tick(&mut self, target_tick: u32) -> Result<(), ParserError> {
        let observers = mem::take(&mut self.observers);
        let result = self.seek_without_observers(target_tick);
        #[cfg(feature = "deadlock")]
        {
            self.citadel_combat_log.clear();
            self.seek_requires_rewind = result.is_err();
        }
        self.skip_deltas = false;
        self.observers = observers;
        result
    }
}

impl<'a, R: BitsReader + MessageReader> Parser<'a, R> {
    fn seek_without_observers(&mut self, target_tick: u32) -> Result<(), ParserError> {
        let target_tick = min(target_tick, self.last_tick);

        let rewind = target_tick < self.context.tick;
        #[cfg(feature = "deadlock")]
        let rewind = rewind || self.seek_requires_rewind;
        if rewind {
            self.context.last_full_packet_tick = u32::MAX;
            self.playback_started = false;
            self.context.tick = u32::MAX;
            self.context.net_tick = u32::MAX;
            self.reader.seek(16);

            self.context.entities = Default::default();
            self.context.baselines.states.clear();
            #[cfg(feature = "deadlock")]
            self.context.baselines.baselines.clear();

            self.context.string_tables.tables.clear();
            self.context.string_tables.name_to_table.clear();
            self.context.game_events.list.clear();
        }

        self.prologue()?;

        if target_tick == 0 {
            // The header and sign-on commands can precede the first gameplay tick.
            self.context.tick = 0;
            self.context.previous_tick = 0;
            self.skip_deltas = cfg!(feature = "deadlock");
            while let Some(message) = read_message_if(&mut self.reader, |tick| tick as i32 <= 0)? {
                self.on_demo_command(message.msg_type, message.buf.as_slice())?;
            }
            return Ok(());
        }

        self.jump_to_checkpoint(target_tick)
    }

    #[cfg(not(feature = "deadlock"))]
    fn jump_to_checkpoint(&mut self, target_tick: u32) -> Result<(), ParserError> {
        let fp_delta = 1800;
        self.skip_deltas = true;

        let mut first_fp_checked = self.context.last_full_packet_tick != u32::MAX;
        let mut last_fp_checked = first_fp_checked
            && self.context.last_full_packet_tick < target_tick
            && (target_tick - self.context.last_full_packet_tick) <= fp_delta;

        while let Some(mut message) = self.reader.read_next_message()? {
            self.context.previous_tick = self.context.tick;
            self.context.tick = message.tick;

            if message.msg_type == EDemoCommands::DemFullPacket {
                self.context.last_full_packet_tick = self.context.tick;
            }

            let next_fp = self.context.last_full_packet_tick == u32::MAX
                || self.context.last_full_packet_tick < target_tick
                    && (target_tick - self.context.last_full_packet_tick) > fp_delta;

            if message.msg_type == EDemoCommands::DemFullPacket {
                if next_fp && first_fp_checked {
                    message.msg_type = EDemoCommands::DemStringTables;
                    message.buf = CDemoFullPacket::decode(message.buf.as_slice())?
                        .string_table
                        .unwrap()
                        .encode_to_vec();
                }

                self.on_demo_command(message.msg_type, message.buf.as_slice())?;
            }

            if last_fp_checked {
                self.on_demo_command(message.msg_type, message.buf.as_slice())?;
            }

            if message.msg_type == EDemoCommands::DemFullPacket && !first_fp_checked {
                first_fp_checked = true;
            }

            if message.msg_type == EDemoCommands::DemFullPacket && !next_fp {
                last_fp_checked = true;
                self.skip_deltas = false;
            }

            if self.context.tick >= target_tick && first_fp_checked {
                break;
            }
        }

        Ok(())
    }

    #[cfg(feature = "deadlock")]
    fn jump_to_checkpoint(&mut self, target: u32) -> Result<(), ParserError> {
        use crate::parser::demo::DemoCommands;
        use SvcMessages::{SvcCreateStringTable, SvcUpdateStringTable};

        enum TableChange {
            Message(SvcMessages, Vec<u8>),
            Rows(CDemoStringTables),
        }

        let mut payload = Vec::new();
        let mut collect =
            |packet: &CDemoPacket, changes: &mut Vec<TableChange>| -> Result<(), ParserError> {
                let mut frames = SliceReader::new(packet.data());
                while let Some(id) = frames.read_packet_message_into(&mut payload)? {
                    if let Ok(kind @ (SvcCreateStringTable | SvcUpdateStringTable)) =
                        SvcMessages::try_from(id as i32)
                    {
                        changes.push(TableChange::Message(kind, mem::take(&mut payload)));
                    }
                }
                Ok(())
            };
        let mut pending = Vec::new();
        let mut next = self.reader.position();
        let mut end = next;
        let mut checkpoint: Option<(u32, CDemoFullPacket)> = None;
        while let Some(message) = read_message_if(&mut self.reader, |tick| tick <= target)? {
            if message.msg_type == EDemoCommands::DemStop {
                break;
            }
            end = self.reader.position();
            match message.msg_type {
                EDemoCommands::DemPacket | EDemoCommands::DemSignonPacket => {
                    let packet = CDemoPacket::decode(message.buf.as_slice())?;
                    collect(&packet, &mut pending)?;
                    continue;
                }
                EDemoCommands::DemStringTables => {
                    pending.push(TableChange::Rows(CDemoStringTables::decode(
                        message.buf.as_slice(),
                    )?));
                    continue;
                }
                EDemoCommands::DemFullPacket => {}
                _ => continue,
            }

            let mut embedded = Vec::new();
            if let Some((_, previous)) = checkpoint.take() {
                if let Some(tables) = previous.string_table {
                    self.dem_string_tables(tables)?;
                }
                if let Some(packet) = previous.packet {
                    collect(&packet, &mut embedded)?;
                }
            }
            for change in embedded.into_iter().chain(pending.drain(..)) {
                match change {
                    TableChange::Message(kind, data) => self.on_svc_message(kind, &data)?,
                    TableChange::Rows(tables) => self.dem_string_tables(tables)?,
                }
            }
            let full = CDemoFullPacket::decode(message.buf.as_slice())?;
            Self::validate_checkpoint(&full)?;
            checkpoint = Some((message.tick, full));
            next = end;
        }

        if let Some((tick, full)) = checkpoint {
            self.context.previous_tick = self.context.tick;
            self.context.tick = tick;
            self.skip_deltas = true;
            self.dem_full_packet(full)?;
            self.skip_deltas = false;
        }

        self.reader.seek(next);
        while self.reader.position() < end {
            let message = self
                .reader
                .read_next_message()?
                .ok_or(ParserError::InvalidFrame(
                    "truncated replay after checkpoint",
                ))?;
            self.context.previous_tick = self.context.tick;
            self.context.tick = message.tick;
            self.on_demo_command(message.msg_type, &message.buf)?;
        }
        if self.context.tick != target {
            return Err(ParserError::InvalidFrame("unrecorded jump target"));
        }
        Ok(())
    }
}
