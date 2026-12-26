use anyhow::{Context, Result, bail, ensure};
use clap::Parser;
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::fs::File;
use std::io::{BufRead, BufReader, BufWriter, Read, Seek, Write};
use std::path::{Path, PathBuf};
use tempfile::NamedTempFile;

#[derive(Parser)]
#[command(about = "Rewrite Deadlock packet records uncompressed and verify the resulting replay")]
struct Args {
    #[arg(long, help = "Existing Source 2 .dem recording")]
    source: PathBuf,
    #[arg(long, help = "New .dem file in an existing directory")]
    output: PathBuf,
    #[arg(
        long,
        help = "Check an existing rewritten file instead of publishing a copy"
    )]
    verify_only: bool,
}

#[derive(Serialize, Default, PartialEq)]
struct Gameplay {
    logical_sha256: String,
    records: u32,
    packets: u32,
    messages: u64,
    snapshots: Vec<(u32, u32)>,
    payload_bytes: u64,
}

#[derive(Serialize)]
struct Audit {
    source_sha256: String,
    output_sha256: String,
    compressed_packets: u32,
    #[serde(flatten)]
    gameplay: Gameplay,
}

struct Scan {
    file_sha256: String,
    canonical_body: [u8; 32],
    original_body: [u8; 32],
    compressed_packets: u32,
    gameplay: Gameplay,
}

fn varint(mut next: impl FnMut() -> Result<u8>) -> Result<u32> {
    let mut value = 0;
    for shift in (0..35).step_by(7) {
        let v = next()?;
        ensure!(shift < 28 || v < 16, "varint exceeds 32 bits");
        value |= u32::from(v & 127) << shift;
        if v < 128 {
            return Ok(value);
        }
    }
    bail!("unterminated varint")
}

fn push(mut n: u32, bytes: &mut Vec<u8>) {
    while n >= 128 {
        bytes.push((n as u8) | 128);
        n >>= 7;
    }
    bytes.push(n as u8);
}

struct Bits<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl Bits<'_> {
    fn left(&self) -> usize {
        self.bytes.len() * 8 - self.at
    }

    fn take(&mut self, n: usize) -> Result<u32> {
        ensure!(n <= 32 && n <= self.left(), "truncated message header");
        let mut result = 0;
        let mut done = 0;
        while done < n {
            let from = self.at % 8;
            let count = (8 - from).min(n - done);
            let bits = u32::from(self.bytes[self.at / 8] >> from) & ((1 << count) - 1);
            result |= bits << done;
            self.at += count;
            done += count;
        }
        Ok(result)
    }

    fn message(&mut self) -> Result<u32> {
        let v = self.take(6)?;
        let more = [0, 4, 8, 28][(v >> 4) as usize];
        Ok(v & 15 | self.take(more)? << 4)
    }
}

fn count_messages(bytes: &[u8]) -> Result<u64> {
    let mut bits = Bits { bytes, at: 0 };
    let mut messages = 0;
    while bits.left() >= 14 {
        let tag = bits.message()?;
        let size = varint(|| Ok(bits.take(8)? as u8))? as usize;
        ensure!(
            size <= bits.left() / 8,
            "truncated message {tag} of size {size}"
        );
        bits.at += size * 8;
        messages += 1;
    }
    ensure!(bits.left() < 8, "unexpected trailing packet bytes");
    Ok(messages)
}

struct Command<'a> {
    kind: u32,
    tick: u32,
    compressed: bool,
    raw: &'a [u8],
    body: &'a [u8],
}

fn command<'a>(
    input: &mut impl Read,
    remaining: u32,
    bytes: &'a mut Vec<u8>,
) -> Result<Command<'a>> {
    bytes.clear();
    let mut next = || {
        let mut byte = [0];
        input.read_exact(&mut byte)?;
        bytes.push(byte[0]);
        Ok(byte[0])
    };
    let tag = varint(&mut next)?;
    let tick = varint(&mut next)?;
    let size = varint(next)? as usize;
    let start = bytes.len();
    ensure!(size <= 64 * 1024 * 1024, "command exceeds 64 MiB");
    ensure!(start + size <= remaining as usize, "truncated command body");
    bytes.resize(start + size, 0);
    input.read_exact(&mut bytes[start..])?;
    Ok(Command {
        kind: tag & !64,
        compressed: tag & 64 != 0,
        tick,
        raw: bytes,
        body: &bytes[start..],
    })
}

fn payload(packet: &[u8]) -> Result<&[u8]> {
    let mut bytes = packet.iter();
    let mut next = || bytes.next().copied().context("missing packet field");
    ensure!(varint(&mut next)? == 26, "expected packet data field 3");
    let len = varint(next)?;
    ensure!(len as usize == bytes.len(), "packet length mismatch");
    Ok(bytes.as_slice())
}

enum Phase {
    Header,
    Signon,
    Gameplay,
    SpawnGroups(u32),
    FileInfo(u32),
    Done,
}

fn scan(source: &mut File, output: Option<&mut File>) -> Result<Scan> {
    let size =
        u32::try_from(source.metadata()?.len()).context("file exceeds 32-bit demo offsets")?;
    let mut input = BufReader::new(source);
    let mut writer = output.map(BufWriter::new);
    let mut header = [0; 16];
    input.read_exact(&mut header).context("short .dem header")?;
    ensure!(&header[..8] == b"PBDEMS2\0", "expected a Source 2 replay");
    let mut file_hash = Sha256::new();
    file_hash.update(header);
    if let Some(w) = &mut writer {
        w.write_all(&header)?;
    }

    let mut phase = Phase::Header;
    let mut position = 16;
    let mut out_pos = 16u32;
    let mut raw = Vec::new();
    let mut scratch = Vec::new();
    let mut prefix = Vec::with_capacity(15);
    let mut decoder = snap::raw::Decoder::new();
    let mut logical = Sha256::new();
    let mut body_hash = Sha256::new();
    let mut original_body = Sha256::new();
    let mut compressed_packets = 0;
    let mut gameplay = Gameplay::default();
    while position < size {
        let cmd = command(&mut input, size - position, &mut raw)
            .with_context(|| format!("bad command at byte {position}"))?;
        let (kind, tick) = (cmd.kind, cmd.tick);
        phase = match (phase, kind) {
            (Phase::Header, 1) if tick == u32::MAX => Phase::Signon,
            (Phase::Signon, 8) if tick == u32::MAX => Phase::Gameplay,
            (Phase::Gameplay, 3..=14) => Phase::Gameplay,
            (Phase::Gameplay, 0) if cmd.body.is_empty() && !cmd.compressed => {
                Phase::SpawnGroups(tick)
            }
            (Phase::SpawnGroups(t), 15) if t == tick => Phase::FileInfo(tick),
            (Phase::FileInfo(t), 2) if t == tick => Phase::Done,
            _ => bail!("unexpected command {kind} at byte {position}, tick {tick}"),
        };
        if kind == 2 || kind == 15 {
            let at = if kind == 2 { 8 } else { 12 };
            let offset = &mut header[at..at + 4];
            ensure!(
                offset == position.to_le_bytes(),
                "invalid offset for command {kind}"
            );
            offset.copy_from_slice(&out_pos.to_le_bytes());
        }
        if kind == 13 {
            ensure!(gameplay.snapshots.len() < 65536, "too many snapshots");
            gameplay.snapshots.push((tick, out_pos));
        }
        prefix.clear();
        let data = if kind == 7 || kind == 8 {
            let len = if cmd.compressed {
                snap::raw::decompress_len(cmd.body)
                    .with_context(|| format!("bad Snappy header at tick {tick}"))?
            } else {
                cmd.body.len()
            };
            ensure!(
                len < 16 * 1024 * 1024,
                "packet at tick {tick} exceeds supported limit"
            );
            let packet = if cmd.compressed {
                compressed_packets += 1;
                scratch.resize(len, 0);
                let actual = decoder
                    .decompress(cmd.body, &mut scratch)
                    .with_context(|| format!("bad Snappy packet at tick {tick}"))?;
                ensure!(actual == len, "decoded length mismatch at tick {tick}");
                scratch.as_slice()
            } else {
                cmd.body
            };
            let bytes = payload(packet).with_context(|| format!("bad packet at tick {tick}"))?;
            gameplay.messages +=
                count_messages(bytes).with_context(|| format!("bad messages at tick {tick}"))?;
            gameplay.packets += 1;
            gameplay.payload_bytes += bytes.len() as u64;
            for value in [kind, tick, bytes.len() as u32] {
                logical.update(value.to_le_bytes());
            }
            logical.update(bytes);
            for value in [kind, tick, len as u32] {
                push(value, &mut prefix);
            }
            packet
        } else {
            cmd.raw
        };

        file_hash.update(cmd.raw);
        original_body.update(cmd.raw);
        for part in [prefix.as_slice(), data] {
            body_hash.update(part);
            if let Some(w) = &mut writer {
                w.write_all(part)?;
            }
        }
        gameplay.records += 1;
        position += cmd.raw.len() as u32;
        out_pos = out_pos
            .checked_add((prefix.len() + data.len()) as u32)
            .context("output exceeds 32-bit demo offsets")?;
    }
    ensure!(
        matches!(phase, Phase::Done),
        "incomplete replay or missing trailer"
    );
    ensure!(input.fill_buf()?.is_empty(), "replay grew during read");
    if let Some(mut w) = writer {
        w.rewind()?;
        w.write_all(&header)?;
        w.flush()?;
    }
    gameplay.logical_sha256 = format!("{:x}", logical.finalize());
    Ok(Scan {
        file_sha256: format!("{:x}", file_hash.finalize()),
        canonical_body: body_hash.finalize().into(),
        original_body: original_body.finalize().into(),
        gameplay,
        compressed_packets,
    })
}

fn rewrite(source: &Path, output: &Path) -> Result<Audit> {
    for path in [source, output] {
        ensure!(
            path.extension()
                .is_some_and(|s| s.eq_ignore_ascii_case("dem")),
            "expected .dem path {}",
            path.display()
        );
    }
    let mut input =
        File::open(source).with_context(|| format!("cannot open {}", source.display()))?;
    ensure!(input.metadata()?.is_file(), "source must be a regular file");
    ensure!(
        !output.try_exists()?,
        "destination exists: {}",
        output.display()
    );
    let parent = output
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut staged =
        NamedTempFile::new_in(parent).context("cannot stage replay in output directory")?;
    let before = scan(&mut input, Some(staged.as_file_mut())).context("rewriting source replay")?;
    staged.as_file().sync_all()?;
    staged.as_file_mut().rewind()?;
    let after = scan(staged.as_file_mut(), None).context("verifying staged replay")?;
    let audit = check(before, after)?;
    staged
        .persist_noclobber(output)
        .map_err(|e| e.error)
        .with_context(|| format!("cannot publish {}", output.display()))?;
    Ok(audit)
}

fn check(before: Scan, after: Scan) -> Result<Audit> {
    ensure!(
        after.compressed_packets == 0
            && before.gameplay == after.gameplay
            && before.canonical_body == after.original_body,
        "rewritten replay differs from expected output"
    );
    Ok(Audit {
        source_sha256: before.file_sha256,
        output_sha256: after.file_sha256,
        compressed_packets: before.compressed_packets,
        gameplay: after.gameplay,
    })
}

fn verify(source: &Path, output: &Path) -> Result<Audit> {
    let before = scan(&mut File::open(source)?, None)?;
    let after = scan(&mut File::open(output)?, None)?;
    check(before, after)
}

fn main() -> Result<()> {
    let args = Args::parse();
    let audit = if args.verify_only {
        verify(&args.source, &args.output)?
    } else {
        rewrite(&args.source, &args.output)?
    };
    println!("{}", serde_json::to_string(&audit)?);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    const PACKET: &[u8] = &[26, 4, 1, 128, 0, 0];

    fn demo(packet: &[u8], compressed: bool) -> Vec<u8> {
        let mut bytes = b"PBDEMS2\0\0\0\0\0\0\0\0\0".to_vec();
        bytes.extend([1, 255, 255, 255, 255, 15, 0]);
        if compressed {
            bytes.extend([72, 255, 255, 255, 255, 15, 6, 4, 12, 26, 2, 0, 0]);
        } else {
            bytes.extend([8, 255, 255, 255, 255, 15, 4, 26, 2, 0, 0]);
        }
        bytes.extend([if compressed { 71 } else { 7 }, 1, packet.len() as u8]);
        bytes.extend(packet);
        bytes.extend([77, 1, 1, 0, 0, 1, 0]);
        let spawn = bytes.len() as u32;
        bytes[8..12].copy_from_slice(&(spawn + 3).to_le_bytes());
        bytes[12..16].copy_from_slice(&spawn.to_le_bytes());
        bytes.extend([15, 1, 0, 2, 1, 2, 8, 1]);
        bytes
    }

    #[test]
    fn normalizes_packets_and_shifts_snapshot_and_trailer_offsets() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let source = dir.path().join("source.dem");
        let output = dir.path().join("copy.dem");
        let again = dir.path().join("again.dem");
        let original = demo(&snap::raw::Encoder::new().compress_vec(PACKET)?, true);
        fs::write(&source, &original)?;
        let audit = serde_json::to_value(rewrite(&source, &output)?)?;
        assert_eq!(fs::read(&source)?, original);
        let expected = demo(PACKET, false);
        assert_eq!(fs::read(&output)?, expected);
        assert_eq!(
            audit,
            serde_json::json!({
                "source_sha256":format!("{:x}", Sha256::digest(&original)),
                "output_sha256":format!("{:x}", Sha256::digest(&expected)),
                "logical_sha256":"b6b319981087d3ca1947fcd53452810f05a1a90ea4551ba0d20f648862d0afd6",
                "records":7,"packets":2,"compressed_packets":2,"messages":3,
                "snapshots":[[1,43]],"payload_bytes":6
            })
        );
        let copy = rewrite(&output, &again)?;
        assert_eq!(copy.compressed_packets, 0);
        assert_eq!(fs::read(again)?, expected);
        Ok(())
    }

    #[test]
    fn preserves_payloads_with_all_four_message_id_widths() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let source = dir.path().join("source.dem");
        let output = dir.path().join("copy.dem");
        let packet = [
            26, 16, 173, 133, 0, 196, 128, 255, 255, 255, 255, 2, 4, 6, 223, 3, 0, 0,
        ];
        let original = demo(&snap::raw::Encoder::new().compress_vec(&packet)?, true);
        fs::write(&source, &original)?;
        let audit = rewrite(&source, &output)?;
        assert_eq!(audit.gameplay.messages, 5);
        assert_eq!(audit.gameplay.payload_bytes, 18);
        assert_eq!(fs::read(output)?, demo(&packet, false));
        Ok(())
    }

    #[test]
    fn verify_only_checks_the_entire_recording_without_writing() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let source = dir.path().join("source.dem");
        let output = dir.path().join("copy.dem");
        let original = demo(&snap::raw::Encoder::new().compress_vec(PACKET)?, true);
        fs::write(&source, &original)?;
        let written = rewrite(&source, &output)?;
        let audit = verify(&source, &output)?;
        assert_eq!(written.output_sha256, audit.output_sha256);
        let mut copy = fs::read(&output)?;
        *copy.last_mut().unwrap() ^= 1;
        fs::write(&output, &copy)?;
        assert!(verify(&source, &output).is_err());
        assert_eq!(fs::read(output)?, copy);
        assert_eq!(fs::read(source)?, original);
        Ok(())
    }

    #[test]
    fn existing_files_survive() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let source = dir.path().join("source.dem");
        let output = dir.path().join("taken.dem");
        let original = demo(PACKET, false);
        fs::write(&source, &original)?;
        fs::write(&output, b"existing")?;
        assert!(rewrite(&source, &source).is_err());
        assert!(rewrite(&source, &output).is_err());
        assert_eq!(fs::read(source)?, original);
        assert_eq!(fs::read(output)?, b"existing");
        Ok(())
    }

    #[test]
    fn malformed_demos_publish_nothing() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let source = dir.path().join("source.dem");
        let output = dir.path().join("copy.dem");
        let reject = |bytes: &[u8]| -> Result<()> {
            fs::write(&source, bytes)?;
            assert!(rewrite(&source, &output).is_err(), "accepted {bytes:?}");
            assert!(!output.exists());
            assert_eq!(fs::read_dir(dir.path())?.count(), 1);
            Ok(())
        };
        let good = demo(PACKET, false);
        for n in 0..good.len() {
            reject(&good[..n])?;
        }
        for offset in [0, 8, 12, 16, 21, 23, 47, 48, 50, 51, 53, 54] {
            let mut bad = good.clone();
            bad[offset] ^= 0x10;
            reject(&bad)?;
        }
        reject(&demo(&[26, 2, 65, 0], false))?;
        reject(&demo(&[26, 2, 0], false))?;
        reject(&demo(&[26, 1, 0], false))?;
        reject(&demo(&[26, 128, 128, 128, 128, 16], false))?;
        reject(&demo(&[27, 0], false))?;
        reject(&demo(&[1, 0], true))?;
        reject(&demo(&[128, 128, 128, 8], true))?;
        reject(&[good, vec![7, 2, 0]].concat())?;
        Ok(())
    }
}
