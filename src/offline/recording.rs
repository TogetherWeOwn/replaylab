//! Validate the complete recording before the offline player reads its first packet.
use super::Shot;
use anyhow::{Context, Result, ensure};
use serde::Serialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::fs::File;
use std::io::{BufReader, Read};
use std::path::Path;

#[derive(Debug, Serialize, PartialEq)]
pub(super) struct Recording {
    pub level: &'static str,
    pub signon: u32,
    pub snapshots: Vec<(u32, u32)>,
    pub last_tick: u32,
}

struct Reader<R> {
    inner: R,
    position: u32,
    hash: Sha256,
}

impl<R: Read> Read for Reader<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.position = self
            .position
            .checked_add(n as u32)
            .ok_or_else(|| std::io::Error::other("Recording too large"))?;
        self.hash.update(&buf[..n]);
        Ok(n)
    }
}

fn varint(r: &mut impl Read, bits: u32) -> Result<u64> {
    let mut result = 0;
    for shift in (0..bits).step_by(7) {
        let mut b = [0];
        r.read_exact(&mut b).context("Truncated command")?;
        ensure!(
            bits - shift >= 8 || u32::from(b[0]) < (1 << (bits - shift)),
            "Integer overflow"
        );
        result |= u64::from(b[0] & 127) << shift;
        if b[0] & 128 == 0 {
            return Ok(result);
        }
    }
    anyhow::bail!("Invalid integer")
}
fn uint(r: &mut impl Read) -> Result<u32> {
    Ok(varint(r, 32)? as u32)
}

fn header(mut data: &[u8], version: u32, local_tick: Option<u32>) -> Result<&'static str> {
    let mut fields = [None; 16];
    let mut numbers = [None; 16];
    while !data.is_empty() {
        let tag = uint(&mut data)?;
        let key = (tag >> 3) as usize;
        let wire = tag & 7;
        ensure!(
            key > 0 && matches!(wire, 0 | 1 | 2 | 5),
            "Unknown recording field"
        );
        let text = matches!(key, 1 | 5 | 6) || (local_tick.is_some() && key == 11);
        let number = local_tick.is_some() && matches!(key, 2 | 9 | 15);
        ensure!(
            !text || (wire == 2 && fields[key].is_none()),
            "Invalid recording header"
        );
        ensure!(
            !number || (wire == 0 && numbers[key].is_none()),
            "Invalid practice header"
        );
        if wire == 0 {
            let value = varint(&mut data, 64)?;
            if number {
                numbers[key] = Some(value);
            }
        } else {
            let len = match wire {
                1 => 8,
                2 => uint(&mut data)? as usize,
                _ => 4,
            };
            let (field, tail) = data
                .split_at_checked(len)
                .context("Incomplete recording header")?;
            if text {
                fields[key] = Some(field);
            }
            data = tail;
        }
    }
    ensure!(fields[1] == Some(b"PBDEMS2\0"), "Bad recording type");
    let game = fields[6].context("Missing game directory")?;
    if let Some(tick) = local_tick {
        ensure!(
            fields[5] == Some(b"dl_midtown")
                && numbers[2] == Some(u64::MAX)
                && numbers[9] == Some(1)
                && fields[11] == Some(b"valve_demo_2")
                && numbers[15] == Some(u64::from(tick))
                && game.ends_with(b"\\citadel"),
            "Unexpected local recording header"
        );
        return Ok("dl_midtown");
    }
    let dir = format!("citadel_v{version}/citadel");
    ensure!(
        fields[5] == Some(b"start")
            && (game == dir.as_bytes() || game.ends_with(format!("/{dir}").as_bytes())),
        "Expected a stock Midtown recording for client {version}"
    );
    Ok("start")
}

impl Recording {
    pub fn inspect(
        path: &Path,
        shot: &Shot,
        rewrite: Option<&Value>,
        local_tick: Option<u32>,
    ) -> Result<Self> {
        ensure!(
            local_tick.is_none()
                || (shot.match_id.is_none() && shot.view.is_none() && rewrite.is_none()),
            "Mixed practice and match inputs"
        );
        ensure!(
            rewrite.is_some() || shot.original == shot.recording,
            "Missing rewrite receipt"
        );
        let file = File::open(path)?;
        let size = file.metadata()?.len();
        ensure!((17..1 << 31).contains(&size), "Bad recording length");
        let mut r = Reader {
            inner: BufReader::with_capacity(256 * 1024, file),
            position: 0,
            hash: Sha256::new(),
        };
        let mut signature = [0u8; 16];
        r.read_exact(&mut signature)?;
        ensure!(&signature[..8] == b"PBDEMS2\0", "Bad Source 2 recording");
        let info = u32::from_le_bytes(signature[8..12].try_into()?);
        let groups = u32::from_le_bytes(signature[12..].try_into()?);
        let mut body = Vec::new();
        let mut packets = Sha256::new();
        let mut count = 0u32;
        let mut payload_bytes = 0usize;
        let mut signon = 0;
        let mut tick = 0;
        let mut snapshots = Vec::new();
        let mut level = None;
        let mut ended = false;
        let mut trailer = Vec::new();
        let mut sync = false;
        let mut local_groups = 0;
        while u64::from(r.position) < size {
            let offset = r.position;
            let tag = uint(&mut r)?;
            let t = uint(&mut r)?;
            let len = uint(&mut r)?;
            ensure!(
                len < (1 << 26) && u64::from(r.position) + u64::from(len) <= size,
                "Truncated or oversized record"
            );
            body.resize(len as usize, 0);
            r.read_exact(&mut body)?;
            let kind = tag & !64;
            count += 1;
            if rewrite.is_some() && matches!(kind, 7 | 8) {
                let mut payload = &body[..];
                let field = uint(&mut payload)?;
                let length = uint(&mut payload)?;
                ensure!(
                    tag == kind && field == 26 && length as usize == payload.len(),
                    "Noncanonical rewritten packet"
                );
                for v in [kind, t, length] {
                    packets.update(v.to_le_bytes());
                }
                packets.update(payload);
                payload_bytes += payload.len();
            }
            if ended {
                ensure!(trailer.len() < 2, "Extra command after trailer");
                trailer.push((kind, offset, t));
            } else if level.is_none() {
                ensure!(
                    tag == 1 && t == u32::MAX && len <= 65536,
                    "Missing demo header"
                );
                level = Some(header(&body, shot.version, local_tick)?);
            } else if !sync {
                ensure!(
                    t == u32::MAX
                        && (matches!(kind, 3..=6 | 8)
                            || (local_tick.is_some() && kind == 18 && len > 0)),
                    "Unexpected sign-on command"
                );
                local_groups += u32::from(kind == 18);
                signon += u32::from(kind == 8);
                sync = kind == 3;
            } else if kind == 7 {
                ensure!(t == tick + 1 && len > 0, "Missing or out-of-order packet");
                tick = t;
            } else if kind == 13 {
                ensure!(
                    t == tick
                        && t > 0
                        && len > 0
                        && snapshots.last().is_none_or(|&(previous, _)| previous < t),
                    "Invalid snapshot"
                );
                snapshots.push((t, offset));
            } else {
                ensure!(
                    tag == 0 && len == 0 && t == tick,
                    "Unsupported replay command"
                );
                ended = true;
            }
        }
        ensure!(
            signon > 0
                && sync
                && (local_tick.is_none() || (local_groups == 2 && signon == 10))
                && !snapshots.is_empty()
                && shot.tick <= tick
                && trailer == [(15, groups, tick), (2, info, tick)],
            "Incomplete recording, invalid trailer or unreachable tick"
        );
        ensure!(
            r.read(&mut [0])? == 0 && format!("{:x}", r.hash.finalize()) == shot.recording,
            "Recording changed"
        );
        if let Some(audit) = rewrite {
            let expected = json!({"output_sha256":shot.recording,"source_sha256":shot.original,"records":count,
                "packets":signon+tick,"payload_bytes":payload_bytes,"snapshots":snapshots,"logical_sha256":format!("{:x}",packets.finalize())});
            ensure!(
                expected
                    .as_object()
                    .unwrap()
                    .iter()
                    .all(|(k, v)| audit[k] == *v),
                "Rewrite receipt disagrees with packets"
            );
        }
        Ok(Self {
            level: level.context("Missing recording header")?,
            signon,
            snapshots,
            last_tick: tick,
        })
    }
}
#[cfg(test)]
mod tests {
    use super::super::plan::Subject;
    use super::*;
    fn integer(dst: &mut Vec<u8>, mut n: u32) {
        while n >= 128 {
            dst.push((n as u8) | 128);
            n >>= 7;
        }
        dst.push(n as u8)
    }
    fn command(dst: &mut Vec<u8>, tag: u32, tick: u32, payload: &[u8]) -> u32 {
        let at = dst.len() as u32;
        for value in [tag, tick, payload.len() as u32] {
            integer(dst, value);
        }
        dst.extend(payload);
        at
    }
    fn fixture() -> (Vec<u8>, Shot) {
        let mut bytes = b"PBDEMS2\0".to_vec();
        bytes.extend([0; 8]);
        let mut fields = vec![];
        for (f, item) in [
            (1, b"PBDEMS2\0".as_slice()),
            (5, b"start"),
            (6, b"citadel_v6965/citadel"),
        ] {
            integer(&mut fields, f * 8 + 2);
            integer(&mut fields, item.len() as u32);
            fields.extend(item);
        }
        command(&mut bytes, 1, u32::MAX, &fields);
        command(&mut bytes, 8, u32::MAX, &[5]);
        command(&mut bytes, 3, u32::MAX, &[]);
        for t in 1..=16 {
            command(&mut bytes, 7, t, &[2]);
        }
        command(&mut bytes, 13, 16, &[3]);
        command(&mut bytes, 0, 16, &[]);
        let groups = command(&mut bytes, 15, 16, &[1]);
        let info = command(&mut bytes, 2, 16, &[1]);
        bytes[8..12].copy_from_slice(&info.to_le_bytes());
        bytes[12..16].copy_from_slice(&groups.to_le_bytes());
        let hash = format!("{:x}", Sha256::digest(&bytes));
        let s = |entity| Subject {
            entity,
            serial: 1,
            origin: [0.; 3],
            event: None,
        };
        let shot = Shot {
            match_id: Some(1),
            view: Some(0),
            tick: 16,
            engine_tick: 32,
            pose: [0.; 6],
            hero: s(2),
            unit: s(3),
            original: hash.clone(),
            recording: hash,
            version: 6965,
            build: 27678042,
        };
        (bytes, shot)
    }
    #[test]
    fn replay_ends_at_its_verified_trailer() -> Result<()> {
        let (bytes, mut shot) = fixture();
        let folder = tempfile::tempdir()?;
        let path = folder.path().join("offline.dem");
        std::fs::write(&path, &bytes)?;
        let valid = Recording::inspect(&path, &shot, None, None)?;
        assert_eq!(
            (
                valid.level,
                valid.last_tick,
                valid.snapshots.len(),
                valid.signon
            ),
            ("start", 16, 1, 1)
        );
        shot.tick += 1;
        assert!(Recording::inspect(&path, &shot, None, None).is_err());
        shot.tick -= 1;
        shot.version = 6964;
        assert!(Recording::inspect(&path, &shot, None, None).is_err());
        shot.version = 6965;
        let mut shifted = bytes.clone();
        shifted[8] = shifted[8].wrapping_add(1);
        let mut extra = bytes.clone();
        command(&mut extra, 2, 16, &[2]);
        let mut missing = bytes.clone();
        missing.pop();
        let mut order = bytes.clone();
        let first = order.windows(4).position(|w| w == [7, 1, 1, 2]).unwrap();
        order[first + 1] = 2;
        for invalid in [shifted, extra, missing, order] {
            let hash = format!("{:x}", Sha256::digest(&invalid));
            shot.recording = hash.clone();
            shot.original = hash;
            std::fs::write(&path, &invalid)?;
            assert!(Recording::inspect(&path, &shot, None, None).is_err());
        }
        Ok(())
    }
    #[test]
    fn short_and_oversized_varints_are_rejected() {
        assert_eq!(uint(&mut &[255, 255, 255, 255, 15][..]).unwrap(), u32::MAX);
        assert!(uint(&mut &[128][..]).is_err());
        assert!(uint(&mut &[255, 255, 255, 255, 16][..]).is_err());
        assert!(varint(&mut &[255; 10][..], 64).is_err());
    }
}
