use std::{
    collections::{HashMap, HashSet, hash_map},
    fs::File,
    io::Read,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, ensure};

const EMBEDDED: u16 = 0x7fff;

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub(crate) struct Entry {
    pub path: String,
    pub crc32: u32,
    pub archive: u16,
    pub offset: u64,
    pub size: u32,
    pub preload: u16,
    pub preload_offset: u64,
}

pub(crate) fn part(index: &Path, archive: u16) -> Result<PathBuf> {
    if archive == EMBEDDED {
        return Ok(index.to_owned());
    }
    ensure!(archive < EMBEDDED, "invalid VPK archive number {archive}");
    let name = index
        .file_name()
        .and_then(|name| name.to_str())
        .context("missing or non-UTF-8 VPK filename")?;
    let suffix = "_dir.vpk";
    ensure!(
        name.len() > suffix.len() && name.to_ascii_lowercase().ends_with(suffix),
        "numbered archives require a *_dir.vpk index"
    );
    let base = &name[..name.len() - suffix.len()];
    Ok(index.with_file_name(format!("{base}_{archive:03}.vpk")))
}

fn bytes<const N: usize>(source: &mut impl Read) -> Result<[u8; N]> {
    let mut buf = [0; N];
    source
        .read_exact(&mut buf)
        .context("truncated VPK record")?;
    Ok(buf)
}

fn token<'a>(tree: &mut &'a [u8]) -> Result<Option<&'a str>> {
    let end = tree
        .iter()
        .position(|&b| b == 0)
        .context("missing VPK tree terminator")?;
    let (name, rest) = tree.split_at(end);
    *tree = &rest[1..];
    Ok((!name.is_empty()).then_some(std::str::from_utf8(name)?))
}

fn component(name: &str) -> bool {
    !matches!(name.trim_end_matches(' '), "" | "." | "..") && !name.contains(['/', '\\', ':'])
}

pub(crate) fn read(index: &Path) -> Result<Vec<Entry>> {
    let mut file = File::open(index).with_context(|| format!("opening {}", index.display()))?;
    let mut header = [0u32; 7];
    for word in &mut header {
        *word = u32::from_le_bytes(bytes(&mut file)?);
    }
    let [
        magic,
        version,
        tree_size,
        data_size,
        chunks,
        hashes,
        signature,
    ] = header.map(u64::from);
    ensure!(
        magic == 0x55aa1234 && version == 2,
        "expected a VPK v2 index"
    );
    let data_start = 28 + tree_size;
    // Some packages store more bytes after the declared signature descriptor.
    ensure!(
        data_start + data_size + chunks + hashes + signature <= file.metadata()?.len(),
        "truncated VPK sections"
    );
    let mut directory = Vec::new();
    file.take(tree_size).read_to_end(&mut directory)?;
    ensure!(directory.len() as u64 == tree_size, "truncated VPK tree");

    let mut tree = directory.as_slice();
    let mut lengths = HashMap::from([(EMBEDDED, data_size)]);
    let mut names = HashSet::new();
    let mut entries = Vec::new();
    while let Some(ext) = token(&mut tree)? {
        ensure!(ext == " " || component(ext), "invalid VPK extension");
        while let Some(dir) = token(&mut tree)? {
            ensure!(
                dir == " " || dir.split('/').all(component),
                "invalid VPK directory"
            );
            while let Some(name) = token(&mut tree)? {
                ensure!(component(name), "invalid VPK filename");
                let mut path = String::with_capacity(dir.len() + name.len() + ext.len() + 2);
                if dir != " " {
                    path.push_str(dir);
                    path.push('/');
                }
                path.push_str(name);
                if ext != " " {
                    path.push('.');
                    path.push_str(ext);
                }
                ensure!(
                    names.insert(path.to_ascii_lowercase()),
                    "duplicate VPK path {path}"
                );

                let crc32 = u32::from_le_bytes(bytes(&mut tree)?);
                let preload = u16::from_le_bytes(bytes(&mut tree)?);
                let archive = u16::from_le_bytes(bytes(&mut tree)?);
                let relative = u64::from(u32::from_le_bytes(bytes(&mut tree)?));
                let size = u32::from_le_bytes(bytes(&mut tree)?);
                ensure!(
                    bytes::<2>(&mut tree)? == [0xff; 2],
                    "invalid VPK terminator for {path}"
                );
                let preload_offset = data_start - tree.len() as u64;
                tree = tree
                    .get(usize::from(preload)..)
                    .context("truncated VPK preload")?;

                if let hash_map::Entry::Vacant(slot) = lengths.entry(archive) {
                    let source = part(index, archive)?;
                    let meta = source
                        .metadata()
                        .with_context(|| format!("checking {}", source.display()))?;
                    ensure!(
                        meta.is_file(),
                        "expected a VPK file at {}",
                        source.display()
                    );
                    slot.insert(meta.len());
                }
                ensure!(
                    (size == 0 && relative == u64::from(u32::MAX) && archive == EMBEDDED)
                        || relative + u64::from(size) <= lengths[&archive],
                    "VPK entry {path} exceeds archive {archive}"
                );
                let offset = if archive == EMBEDDED {
                    data_start + relative
                } else {
                    relative
                };
                entries.push(Entry {
                    path,
                    crc32,
                    archive,
                    offset,
                    size,
                    preload,
                    preload_offset,
                });
            }
        }
    }
    ensure!(tree.is_empty(), "unexpected bytes inside VPK tree");
    Ok(entries)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn record(archive: u16, offset: u32, size: u32, preload: &[u8]) -> Vec<u8> {
        let mut bytes = 0x10203040u32.to_le_bytes().to_vec();
        bytes.extend((preload.len() as u16).to_le_bytes());
        bytes.extend(archive.to_le_bytes());
        bytes.extend(offset.to_le_bytes());
        bytes.extend(size.to_le_bytes());
        bytes.extend([0xff; 2]);
        bytes.extend(preload);
        bytes
    }

    fn package(tree: &[u8], data: &[u8]) -> Vec<u8> {
        let header = [
            0x55aa1234,
            2,
            tree.len() as u32,
            data.len() as u32,
            1,
            2,
            20,
        ];
        let mut bytes: Vec<u8> = header.into_iter().flat_map(u32::to_le_bytes).collect();
        bytes.extend(tree);
        bytes.extend(data);
        bytes.extend([0; 23]);
        bytes
    }

    #[test]
    fn locates_preload_embedded_and_numbered_data() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let index = temp.path().join("pak01_dir.vpk");
        let mut tree = b"bin\0models/props\0box\0".to_vec();
        tree.extend(record(0x7fff, 1, 3, b"p\0"));
        tree.extend(b"\0\0 \0 \0LICENSE\0");
        tree.extend(record(7, 2, 4, b""));
        tree.extend([0; 3]);
        let mut bytes = package(&tree, b"-abc");
        bytes.extend([0; 1062]);
        fs::write(&index, &bytes)?;
        let sibling = temp.path().join("pak01_007.vpk");
        fs::write(&sibling, b"--data")?;

        let entries = read(&index)?;
        assert_eq!(entries.len(), 2);
        let first = &entries[0];
        assert_eq!(first.path, "models/props/box.bin");
        assert_eq!(first.crc32, 0x10203040);
        assert_eq!(part(&index, first.archive)?, index);
        let pre = first.preload_offset as usize;
        let data = first.offset as usize;
        assert_eq!(&bytes[pre..pre + first.preload as usize], b"p\0");
        assert_eq!(&bytes[data..data + first.size as usize], b"abc");
        let second = &entries[1];
        assert_eq!(second.path, "LICENSE");
        assert_eq!(part(&index, second.archive)?, sibling);
        assert_eq!((second.offset, second.size, second.preload), (2, 4, 0));
        fs::write(&sibling, b"short")?;
        assert!(read(&index).is_err());
        fs::remove_file(sibling)?;
        assert!(read(&index).is_err());
        Ok(())
    }

    #[test]
    fn empty_shader_record_has_no_data_offset() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let index = temp.path().join("shaders_pc_dir.vpk");
        for size in [0, 1] {
            let mut tree = b"ini\0shaders/vfx\0black_unlit\0".to_vec();
            tree.extend(record(EMBEDDED, u32::MAX, size, b""));
            tree.extend([0; 3]);
            fs::write(&index, package(&tree, b""))?;
            assert_eq!(read(&index).is_ok(), size == 0);
        }
        Ok(())
    }

    #[test]
    fn rejects_bad_paths_and_duplicates() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let index = temp.path().join("map.vpk");
        let entry = record(EMBEDDED, 0, 0, b"all");
        for prefix in [
            "txt\0../a\0b\0",
            "txt\0/a\0b\0",
            "txt\0C:\\a\0b\0",
            "txt\0 \0a/b\0",
            "../t\0 \0b\0",
        ] {
            let tree = [prefix.as_bytes(), &entry, &[0; 3]].concat();
            fs::write(&index, package(&tree, &[]))?;
            assert!(read(&index).is_err(), "{prefix:?}");
        }
        let mut tree = b"txt\0 \0a\0".to_vec();
        tree.extend(&entry);
        tree.extend([0; 3]);
        fs::write(&index, package(&tree, &[]))?;
        assert_eq!(read(&index)?[0].preload, 3);
        tree.truncate(tree.len() - 3);
        tree.extend(b"a\0");
        tree.extend(entry);
        tree.extend([0; 3]);
        fs::write(&index, package(&tree, &[]))?;
        assert!(read(&index).is_err());
        Ok(())
    }

    #[test]
    fn enforces_tree_and_section_bounds() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let index = temp.path().join("map.vpk");
        let mut tree = b"txt\0 \0a\0".to_vec();
        let terminator = tree.len() + 16;
        tree.extend(record(EMBEDDED, 0, 1, b"x"));
        tree.extend([0; 3]);
        let valid = package(&tree, b"y");
        fs::write(&index, &valid)?;
        assert_eq!(read(&index)?[0].path, "a.txt");
        for field in [0, 4] {
            let mut bad = valid.clone();
            bad[field] = 0;
            fs::write(&index, bad)?;
            assert!(read(&index).is_err());
        }
        for cut in [1, 4, 7] {
            fs::write(&index, package(&tree[..tree.len() - cut], b"y"))?;
            assert!(read(&index).is_err());
        }
        fs::write(&index, &valid[..valid.len() - 1])?;
        assert!(read(&index).is_err());
        fs::write(&index, package(&tree, &[]))?;
        assert!(read(&index).is_err());
        tree[terminator] = 0;
        fs::write(&index, package(&tree, b"y"))?;
        assert!(read(&index).is_err());
        Ok(())
    }
}
