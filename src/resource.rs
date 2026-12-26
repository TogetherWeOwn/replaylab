use anyhow::{Context, Result, ensure};
use serde::Serialize;

// Source 2 uses MurmurHash64B on the lower-case resource name, without the _c suffix.
pub(crate) fn id(name: &str) -> u64 {
    const M: u32 = 0x5bd1e995;
    fn mix(hash: u32, chunk: &[u8]) -> u32 {
        let n = u32::from_le_bytes(chunk.try_into().unwrap()).wrapping_mul(M);
        hash.wrapping_mul(M) ^ (n ^ (n >> 24)).wrapping_mul(M)
    }
    let lower = name.to_ascii_lowercase();
    let mut a = 0xedabcdef ^ lower.len() as u32;
    let mut b = 0u32;
    let mut words = lower.as_bytes().chunks_exact(4);
    while let Some(first) = words.next() {
        a = mix(a, first);
        if let Some(second) = words.next() {
            b = mix(b, second);
        }
    }
    if !words.remainder().is_empty() {
        for (i, &v) in words.remainder().iter().enumerate() {
            b ^= u32::from(v) << (8 * i);
        }
        b = b.wrapping_mul(M);
    }
    a = (a ^ (b >> 18)).wrapping_mul(M);
    b = (b ^ (a >> 22)).wrapping_mul(M);
    a = (a ^ (b >> 17)).wrapping_mul(M);
    b = (b ^ (a >> 19)).wrapping_mul(M);
    u64::from(a) << 32 | u64::from(b)
}

#[derive(Debug, Serialize)]
pub(crate) struct Header<'a> {
    version: u16,
    pub blocks: Vec<&'a str>,
    pub references: Vec<&'a str>,
}

fn word(bytes: &[u8], at: usize) -> Result<usize> {
    Ok(u32::from_le_bytes(
        bytes
            .get(at..at + 4)
            .context("short resource word")?
            .try_into()?,
    ) as usize)
}

fn table(bytes: &[u8], base: usize, stride: usize) -> Result<&[u8]> {
    let start = base + word(bytes, base)?;
    let count = word(bytes, base + 4)?;
    bytes
        .get(start..start + stride * count)
        .context("resource table out of bounds")
}

fn refs<'a>(block: &'a [u8], names: &mut Vec<&'a str>) -> Result<()> {
    for (i, row) in table(block, 0, 16)?.chunks_exact(16).enumerate() {
        let stored = u64::from_le_bytes(row[..8].try_into()?);
        let relative = i32::from_le_bytes(row[8..12].try_into()?);
        let address = (word(block, 0)? + i * 16 + 8)
            .checked_add_signed(relative as isize)
            .context("invalid RERL name offset")?;
        let name = block.get(address..).context("external name outside RERL")?;
        let end = name
            .iter()
            .position(|&b| b == 0)
            .context("unterminated external name")?;
        let name = std::str::from_utf8(&name[..end])?;
        ensure!(
            !name.is_empty() && id(name) == stored,
            "unexpected resource ID for {name}"
        );
        names.push(name);
    }
    Ok(())
}

pub(crate) fn inspect(input: &[u8]) -> Result<Header<'_>> {
    ensure!(
        input.len() >= 16 && input[4..6] == [12, 0],
        "unsupported compiled resource header"
    );
    let bytes = input.get(..word(input, 0)?).context("truncated resource")?;
    let mut header = Header {
        version: u16::from_le_bytes(input[6..8].try_into()?),
        blocks: vec![],
        references: vec![],
    };
    let start = 8 + word(bytes, 8)?;
    for (i, row) in table(bytes, 8, 12)?.chunks_exact(12).enumerate() {
        let tag = std::str::from_utf8(&row[..4])?;
        let size = word(row, 8)?;
        let at = start + 12 * i + 4 + word(row, 4)?;
        let payload = bytes
            .get(at..at + size)
            .with_context(|| format!("{tag} extends past declared size"))?;
        header.blocks.push(tag);
        if tag == "RERL" && size > 0 {
            refs(payload, &mut header.references)?;
        }
    }
    ensure!(!header.blocks.is_empty(), "empty compiled resource");
    Ok(header)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn engine_names_match_stored_ids() {
        assert_eq!(
            id("models/npc_units/neutral_library_bookmoth/neutral_library_bookmoth.vmdl"),
            0xd34ecf054ffe6e7c
        );
        assert_eq!(
            id("models/heroes_wip/RatKing/ratking.vmdl"),
            0x5ac930f30af322ab
        );
        assert_eq!(
            id("animgraphs/animgraph2/npc_units/neutrals/npc_neutral.vnmgraph+bookmoth.vnmgraph"),
            0xe710c6b3de1c3f42
        );
    }
    #[test]
    fn resource_offsets_are_relative_and_streaming_bytes_can_follow() {
        let mut b = Vec::new();
        let name = "example.vmat";
        let size = (24 + name.len() + 1) as u32;
        for w in [
            28 + size,
            12,
            8,
            1,
            u32::from_le_bytes(*b"RERL"),
            8,
            size,
            8,
            1,
        ] {
            b.extend(w.to_le_bytes());
        }
        b.extend(id(name).to_le_bytes());
        b.extend(8u64.to_le_bytes());
        b.extend(name.as_bytes());
        b.extend([0, 31, 32]);
        assert_eq!(inspect(&b).unwrap().references, [name]);
        for i in 0..b.len() - 2 {
            assert!(inspect(&b[..i]).is_err());
        }
        for i in [8, 12, 20, 24, 28, 32, 36, 44, b.len() - 3] {
            let mut bad = b.clone();
            bad[i] ^= 127;
            assert!(inspect(&bad).is_err(), "accepted malformed byte {i}");
        }
    }
}
