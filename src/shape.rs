use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::collections::BTreeMap as Map;
use std::{path::Path, process::Command};

#[derive(Serialize, Deserialize, Debug)]
pub(crate) struct Layout {
    groups: Vec<String>,
    default_mask: String,
    meshes: Vec<Part>,
}

#[derive(Serialize, Deserialize, Debug)]
struct Part {
    name: String,
    group_mask: String,
    lod_mask: u32,
    hitboxes: Vec<Hitbox>,
}

#[derive(Serialize, Deserialize, Debug)]
struct Hitbox {
    set: String,
    index: i32,
    name: String,
    bone: String,
    group: i32,
    shape: i32,
    min: [f32; 3],
    max: [f32; 3],
    radius: f32,
    translation_only: bool,
}

fn value<T: DeserializeOwned>(pairs: &Map<&str, &str>, key: &str) -> Result<T> {
    serde_json::from_str(pairs.get(key).with_context(|| format!("Missing {key}"))?)
        .with_context(|| format!("Unreadable {key}"))
}

fn hitboxes(block: &str) -> Result<Vec<Hitbox>> {
    let mut hits = Vec::new();
    let mut name = None;
    let mut data = Map::new();
    let mut active = false;
    for line in block.lines() {
        if line.starts_with("\tm_hitboxsets =") {
            active = true;
            continue;
        }
        if !active {
            continue;
        }
        if line == "\t]" {
            break;
        }
        if let Some(key) = line.strip_prefix("\t\t\tkey = ") {
            name = Some(serde_json::from_str::<String>(key)?);
        }
        if let Some((key, val)) = line
            .strip_prefix("\t\t\t\t\t\t")
            .and_then(|l| l.split_once(" = "))
        {
            ensure!(
                data.insert(key, val).is_none(),
                "Duplicate hitbox key {key}"
            );
        }
        if line == "\t\t\t\t\t}," {
            hits.push(Hitbox {
                set: name.as_ref().context("Missing hitbox set")?.clone(),
                index: value(&data, "m_nHitBoxIndex")?,
                name: value(&data, "m_name")?,
                bone: value(&data, "m_sBoneName")?,
                group: value(&data, "m_nGroupId")?,
                shape: value(&data, "m_nShapeType")?,
                min: value(&data, "m_vMinBounds")?,
                max: value(&data, "m_vMaxBounds")?,
                radius: value(&data, "m_flShapeRadius")?,
                translation_only: value(&data, "m_bTranslationOnly")?,
            });
            data.clear();
        }
    }
    ensure!(
        active && data.is_empty() && hits.len() == block.matches("m_nHitBoxIndex = ").count(),
        "Incomplete hitbox records"
    );
    Ok(hits)
}
fn array<T: DeserializeOwned>(body: &str, key: &str) -> Result<Vec<T>> {
    let prefix = format!("\n\t{key} = ");
    let text = body
        .split_once(&prefix)
        .with_context(|| format!("Missing {key}"))?
        .1
        .trim_start();
    let values = text
        .strip_prefix('[')
        .and_then(|t| t.split_once(']'))
        .context("Incomplete model array")?
        .0
        .trim()
        .trim_end_matches(',');
    serde_json::from_str(&format!("[{values}]")).with_context(|| format!("Read {key}"))
}

impl Layout {
    pub(crate) fn read(game: &Path, tool: &Path, name: &str, model: &gltf::Gltf) -> Result<Self> {
        let file = format!("{name}_c");
        let output = Command::new(tool)
            .arg("-i")
            .arg(game.join("pak01_dir.vpk"))
            .arg("--game")
            .arg(game)
            .arg("-f")
            .arg(&file)
            .args(["-b", "CTRL,DATA,MDAT"])
            .output()?;
        ensure!(
            output.status.success(),
            "Model metadata unavailable for {name}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let input = std::str::from_utf8(&output.stdout)?.replace("\r\n", "\n");
        ensure!(
            input.trim_start_matches('\u{feff}').lines().next() == Some(&format!("[1/1] {file}")),
            "Unexpected model metadata for {name}"
        );
        let layout = Self::parse(&input)?;
        let stem = Path::new(name)
            .file_stem()
            .and_then(|x| x.to_str())
            .context("Invalid source model")?;
        let expected = layout.high_detail().map(|m| format!("{stem}.{}", m.name));
        let exported = model.meshes().map(|m| m.name().unwrap_or(""));
        ensure!(
            expected.eq(exported),
            "Full detail mesh names or order disagree in {name}"
        );
        Ok(layout)
    }

    fn parse(text: &str) -> Result<Self> {
        let mut parts = Vec::new();
        let mut control = None;
        let mut model = None;
        for section in text.split("--- Data for block \"").skip(1) {
            let (block, data) = section
                .split_once("\" ---")
                .context("Malformed model block")?;
            match block {
                "MDAT" => parts.push(hitboxes(data)?),
                "DATA" if model.is_none() => model = Some(data),
                "CTRL" if control.is_none() => control = Some(data),
                _ => bail!("Unexpected model block {block}"),
            }
        }
        let data = model.context("Missing model DATA")?;
        let ctrl = control.context("Missing model CTRL")?;
        let groups = array::<String>(data, "m_meshGroups")?;
        let default_mask = data
            .lines()
            .find_map(|s| s.strip_prefix("\tm_nDefaultMeshGroupMask = "))
            .context("Missing default mesh groups")?
            .parse::<u64>()?;
        let masks = array::<u64>(data, "m_refMeshGroupMasks")?;
        let lod = array::<u32>(data, "m_refLODGroupMasks")?;
        let mut lines = ctrl.lines();
        let mut meshes = Vec::new();
        let mut blocks = Vec::new();
        let len = parts.len();
        ensure!(
            len > 0 && len == masks.len() && len == lod.len() && groups.len() <= 64,
            "Incomplete model group or detail masks"
        );
        for (i, hits) in parts.into_iter().enumerate() {
            let name = lines
                .by_ref()
                .find_map(|s| s.strip_prefix("\t\t\tm_Name = "))
                .context("Missing embedded mesh")?;
            let index = lines
                .next()
                .and_then(|s| s.strip_prefix("\t\t\tm_nMeshIndex = "))
                .context("Missing mesh index")?
                .parse::<usize>()?;
            let number = lines
                .next()
                .and_then(|s| s.strip_prefix("\t\t\tm_nDataBlock = "))
                .context("Missing mesh block")?
                .parse::<usize>()?;
            ensure!(
                i == index && blocks.last().is_none_or(|last| *last < number),
                "Mismatch between mesh and data order"
            );
            blocks.push(number);
            meshes.push(Part {
                name: serde_json::from_str(name)?,
                group_mask: format!("{:016x}", masks[i]),
                lod_mask: lod[i],
                hitboxes: hits,
            });
        }
        ensure!(
            ctrl.matches("\t\t\tm_nMeshIndex = ").count() == len,
            "Mesh count mismatch"
        );
        Ok(Self {
            groups,
            default_mask: format!("{default_mask:016x}"),
            meshes,
        })
    }
    fn high_detail(&self) -> impl Iterator<Item = &Part> {
        self.meshes.iter().filter(|m| m.lod_mask & 1 != 0)
    }
    pub(crate) fn select(&self, mask: &str) -> Result<Vec<usize>> {
        ensure!(
            mask.len() == 16 && mask.bytes().all(|b| b.is_ascii_hexdigit()),
            "Expected a 16 digit mesh mask"
        );
        let bits = u64::from_str_radix(mask, 16)?;
        let mut selected = Vec::new();
        for (index, part) in self.high_detail().enumerate() {
            if self.groups.is_empty() || u64::from_str_radix(&part.group_mask, 16)? & bits != 0 {
                selected.push(index);
            }
        }
        Ok(selected)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn applies_groups_only_at_exported_lod() -> Result<()> {
        let part = |bits: u64, lod| Part {
            name: String::new(),
            group_mask: format!("{bits:016x}"),
            lod_mask: lod,
            hitboxes: Vec::new(),
        };
        let mut layout = Layout {
            groups: vec!["base".into(), "covered".into()],
            default_mask: "0000000000000001".into(),
            meshes: vec![part(1, 1), part(2, 1), part(3, 1), part(2, 2)],
        };
        assert_eq!(layout.select("0000000000000001")?, [0, 2]);
        assert_eq!(layout.select("0000000000000002")?, [1, 2]);
        assert_eq!(layout.select("0000000000000003")?, [0, 1, 2]);
        assert!(layout.select("00").is_err());
        assert!(layout.select("0x00000000000000").is_err());
        assert!(layout.select("0000000000000000")?.is_empty());
        layout.groups.clear();
        assert_eq!(layout.select("0000000000000000")?, [0, 1, 2]);
        Ok(())
    }
    #[test]
    fn preserves_64_bit_masks_and_rejects_truncation() -> Result<()> {
        let raw = "--- Data for block \"MDAT\" ---\n\tm_hitboxsets = [  ]\n--- Data for block \"CTRL\" ---\n\t\t\tm_Name = \"body\"\n\t\t\tm_nMeshIndex = 0\n\t\t\tm_nDataBlock = 2\n--- Data for block \"DATA\" ---\n\tm_refMeshGroupMasks = [ 18446744073709551615 ]\n\tm_refLODGroupMasks = [ 7 ]\n\tm_meshGroups = [  ]\n\tm_nDefaultMeshGroupMask = 18446744073709551615\n";
        let layout = Layout::parse(raw)?;
        assert_eq!(layout.meshes[0].group_mask, "ffffffffffffffff");
        assert!(Layout::parse(&raw.replace("m_nMeshIndex = 0", "m_nMeshIndex = 4")).is_err());
        assert!(Layout::parse(&raw.replace("[ 7 ]", "[ ]")).is_err());
        assert!(Layout::parse(&raw.replace("m_hitboxsets", "m_missing")).is_err());
        Ok(())
    }
}
