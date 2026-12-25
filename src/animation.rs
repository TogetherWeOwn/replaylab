use crate::{install, keyframes::Keyframes};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap as Map, BTreeSet as Set};
use std::fs::File;
use std::io::{BufRead, BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::process::{Command, Stdio};

#[derive(Serialize, Deserialize)]
pub(crate) struct Clip {
    pub skeleton: String,
    pub frames: u32,
    pub seconds: f32,
    pub additive: bool,
    pub events: bool,
    pub secondary: bool,
    pub float_channels: bool,
    pub model_space: bool,
    #[serde(default)]
    pub tracks: Option<TrackRecord>,
}

#[derive(Serialize, Deserialize)]
pub(crate) enum TrackRecord {
    Packed {
        offset: u64,
        bytes: u64,
        bones: usize,
    },
    Unavailable(String),
}

impl TrackRecord {
    pub fn read(&self, file: &mut File, frames: u32) -> Result<Keyframes> {
        let Self::Packed {
            offset,
            bytes,
            bones,
        } = *self
        else {
            anyhow::bail!("No packed keyframes")
        };
        let mut data = Vec::new();
        file.seek(SeekFrom::Start(offset))?;
        ensure!(
            file.take(bytes).read_to_end(&mut data)? as u64 == bytes,
            "Truncated track record"
        );
        let keys = Keyframes::decode(&data, frames)?;
        ensure!(keys.len() == bones, "Recorded track count changed");
        Ok(keys)
    }
}

fn assign<T>(value: &mut Option<T>, v: T) -> Result<()> {
    ensure!(value.replace(v).is_none(), "Duplicate clip field");
    Ok(())
}

#[derive(Default)]
struct Fields {
    name: String,
    raw: String,
    skeleton: Option<String>,
    frames: Option<u32>,
    seconds: Option<f32>,
    additive: Option<bool>,
    events: Option<bool>,
    secondary: Option<bool>,
    float_channels: Option<bool>,
    model_space: Option<bool>,
}
impl Fields {
    fn push(&mut self, line: &str) -> Result<()> {
        let Some((key, value)) = line.split_once(" =") else {
            return Ok(());
        };
        let value = value.trim();
        let nonempty = || -> Result<bool> {
            ensure!(value.is_empty() || value == "[  ]", "Unexpected {key}");
            Ok(value.is_empty())
        };
        match key {
            "\tm_skeleton" => assign(
                &mut self.skeleton,
                serde_json::from_str(
                    value
                        .strip_prefix("resource:")
                        .context("Missing clip skeleton")?,
                )?,
            ),
            "\tm_nNumFrames" => assign(&mut self.frames, value.parse()?),
            "\tm_flDuration" => assign(&mut self.seconds, value.parse()?),
            "\tm_bIsAdditive" => assign(&mut self.additive, value.parse()?),
            "\tm_events" => assign(&mut self.events, nonempty()?),
            "\tm_secondaryAnimations" => assign(&mut self.secondary, nonempty()?),
            "\tm_floatChannelData" => assign(&mut self.float_channels, nonempty()?),
            "\tm_modelSpaceSamplingChain" => assign(&mut self.model_space, nonempty()?),
            _ => Ok(()),
        }
    }
    fn finish(
        self,
        clips: &mut Map<String, Clip>,
        packed: &mut impl Write,
        offset: &mut u64,
    ) -> Result<()> {
        if self.name.is_empty() {
            return Ok(());
        }
        let frames = self.frames.context("Missing frame count")?;
        ensure!(frames > 0, "Invalid number of frames");
        let tracks = match Keyframes::parse(&self.raw, frames) {
            Ok(data) => {
                let packed_record = data.encode()?;
                let bytes = packed_record.len() as u64;
                let record = TrackRecord::Packed {
                    offset: *offset,
                    bytes,
                    bones: data.len(),
                };
                packed.write_all(&packed_record)?;
                *offset = offset
                    .checked_add(bytes)
                    .context("Track catalog too large")?;
                record
            }
            Err(error) => TrackRecord::Unavailable(error.to_string().chars().take(180).collect()),
        };
        let clip = Clip {
            skeleton: self.skeleton.context("Missing clip skeleton")?,
            frames,
            seconds: self.seconds.context("Missing clip duration")?,
            additive: self.additive.context("Unknown additive flag")?,
            events: self.events.context("Unknown clip events")?,
            secondary: self.secondary.context("Unknown secondary tracks")?,
            float_channels: self.float_channels.context("Unknown float channels")?,
            model_space: self.model_space.context("Unknown sampling chain")?,
            tracks: Some(tracks),
        };
        ensure!(
            clip.frames != 0 && clip.seconds.is_finite() && clip.seconds >= 0.0,
            "Invalid clip duration or frame count for {}",
            self.name
        );
        ensure!(
            clips.insert(self.name, clip).is_none(),
            "Duplicate animation clip"
        );
        Ok(())
    }
}
fn read_clips(
    mut stream: impl BufRead,
    expected: &Set<String>,
    mut packed: impl Write,
) -> Result<Map<String, Clip>> {
    let mut line = String::new();
    let mut offset = 0;
    let mut fields = Fields::default();
    let mut clips = Map::new();
    loop {
        line.clear();
        if stream.read_line(&mut line)? == 0 {
            break;
        }
        let text = line.trim_start_matches('\u{feff}').trim_end();
        if text.starts_with('[') {
            fields.finish(&mut clips, &mut packed, &mut offset)?;
            let p = format!("[{}/{}] ", clips.len() + 1, expected.len());
            let name = text
                .strip_prefix(&p)
                .and_then(|n| n.strip_suffix("_c"))
                .context("Unexpected clip header")?;
            ensure!(expected.contains(name), "Unexpected animation clip {name}");
            fields = Fields {
                name: name.into(),
                ..Default::default()
            };
        } else {
            if text.starts_with("\tm_") {
                fields.push(text)?;
            }
            fields.raw.push_str(&line);
        }
    }
    fields.finish(&mut clips, &mut packed, &mut offset)?;
    packed.flush()?;
    ensure!(
        !clips.is_empty() && clips.len() == expected.len(),
        "Incomplete animation clip inventory"
    );
    Ok(clips)
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Skeleton {
    id: String,
    pub names: Vec<String>,
    pub masks: Vec<Mask>,
    pub has_secondary: bool,
    pub parents: Vec<i32>,
    local: Vec<[f32; 8]>,
    world: Vec<[f32; 8]>,
    coarse: usize,
    prop: bool,
    game_bones: Vec<usize>,
}

impl Skeleton {
    pub fn reference(&self, name: &str) -> Option<[f32; 8]> {
        let mut hits = self
            .names
            .iter()
            .enumerate()
            .filter(|(_, s)| s.eq_ignore_ascii_case(name));
        let (i, _) = hits.next()?;
        if hits.next().is_some() {
            return None;
        }
        self.world.get(i).copied()
    }
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Mask {
    pub name: String,
    skeleton: String,
    pub(crate) bones: Vec<String>,
    pub(crate) weights: Vec<f32>,
}

fn field<'a>(body: &'a str, indent: &str, key: &str) -> Result<&'a str> {
    let prefix = format!("\n{indent}m_{key} = ");
    let (_, rest) = body
        .split_once(&prefix)
        .with_context(|| format!("Missing {key}"))?;
    let (first, tail) = rest
        .split_once('\n')
        .context("Unexpected end of skeleton")?;
    if !first.trim().is_empty() {
        return Ok(first.trim());
    }
    let end = format!("\n{indent}]");
    let (rows, _) = tail.split_once(&end).context("Truncated skeleton array")?;
    Ok(&tail[..rows.len() + end.len()])
}

fn masks(owner: &str, list: &str) -> Result<Vec<Mask>> {
    if list == "[  ]" {
        return Ok(Vec::new());
    }
    let mut result = Vec::new();
    let mut seen = Set::new();
    for record in list.split("\n\t\t{\n").skip(1) {
        let record = format!("\n{record}");
        let value = |key| field(&record, "\t\t\t\t", key);
        let mask = Mask {
            name: serde_json::from_str(field(&record, "\t\t\t", "ID")?)?,
            skeleton: serde_json::from_str(
                value("skeletonName")?
                    .strip_prefix("resource_name:")
                    .context("Missing mask skeleton")?,
            )?,
            bones: serde_json::from_str(&normalized(value("boneIDs")?))?,
            weights: serde_json::from_str(&normalized(value("weights")?))?,
        };
        ensure!(
            field(&record, "\t\t\t", "secondaryWeightLists")? == "[  ]",
            "Secondary bone mask weights in {owner}"
        );
        ensure!(
            !mask.name.is_empty()
                && seen.insert(mask.name.clone())
                && mask.skeleton == owner
                && mask.bones.len() == mask.weights.len()
                && mask.weights.iter().all(|w| (0.0..=1.0).contains(w)),
            "Invalid bone mask in {owner}"
        );
        result.push(mask);
    }
    ensure!(
        !result.is_empty() && result.len() == list.matches("\n\t\t\tm_ID = ").count(),
        "Malformed masks in {owner}"
    );
    Ok(result)
}

fn normalized(input: &str) -> String {
    let mut text = String::with_capacity(input.len());
    for line in input.lines() {
        let line = line.trim();
        if line.starts_with(']') && text.ends_with(',') {
            text.pop();
        }
        text.push_str(line);
    }
    text
}

fn skeleton(name: &str, body: &str) -> Result<Skeleton> {
    let field = |key: &str| field(body, "\t", key);
    let s = Skeleton {
        id: serde_json::from_str(field("ID")?)?,
        masks: masks(name, field("maskDefinitions")?)?,
        has_secondary: field("secondarySkeletons")? != "[  ]",
        names: serde_json::from_str(&normalized(field("boneIDs")?))?,
        parents: serde_json::from_str(&normalized(field("parentIndices")?))?,
        local: serde_json::from_str(&normalized(field("parentSpaceReferencePose")?))?,
        world: serde_json::from_str(&normalized(field("modelSpaceReferencePose")?))?,
        coarse: field("numBonesToSampleAtLowLOD")?.parse()?,
        prop: field("bIsPropSkeleton")?.parse()?,
        game_bones: serde_json::from_str(&normalized(field("gameplayRelevantBoneIndices")?))?,
    };
    let count = s.names.len();
    ensure!(
        name == s.id
            && count != 0
            && s.names.iter().collect::<Set<_>>().len() == count
            && count == s.parents.len()
            && count == s.local.len()
            && count == s.world.len()
            && s.coarse <= count
            && s.game_bones.iter().all(|i| *i < count),
        "Malformed skeleton in {name}"
    );
    ensure!(
        s.parents[0] == -1
            && s.parents
                .iter()
                .enumerate()
                .skip(1)
                .all(|(i, &p)| p >= 0 && (p as usize) < i),
        "Invalid bone parent in {name}"
    );
    ensure!(
        s.local
            .iter()
            .chain(&s.world)
            .flatten()
            .all(|n| n.is_finite()),
        "Invalid reference pose in {name}"
    );
    Ok(s)
}

fn skeletons(input: &str, expected: &Set<String>) -> Result<Map<String, Skeleton>> {
    let data = input.trim_start_matches('\u{feff}').replace("\r\n", "\n");
    let mut result = Map::new();
    for row in data
        .strip_prefix('[')
        .context("No skeleton listing")?
        .split("\n[")
    {
        let (head, body) = row.split_once('\n').context("Malformed skeleton header")?;
        let start = format!("{}/{}] ", result.len() + 1, expected.len());
        let name = head
            .strip_prefix(&start)
            .and_then(|s| s.strip_suffix("_c"))
            .context("Unexpected skeleton order")?;
        ensure!(expected.contains(name), "Unexpected skeleton {name}");
        let entry = skeleton(name, body).with_context(|| format!("Read skeleton {name}"))?;
        ensure!(
            result.insert(name.to_owned(), entry).is_none(),
            "Duplicate skeleton {name}"
        );
    }
    ensure!(
        !result.is_empty() && result.len() == expected.len(),
        "Incomplete skeleton index"
    );
    Ok(result)
}
#[derive(Serialize, Deserialize)]
pub(crate) struct Animation {
    pub clips: Map<String, Clip>,
    pub skeletons: Map<String, Skeleton>,
}
impl Animation {
    pub(crate) fn bones(&self) -> usize {
        self.skeletons.values().map(|s| s.names.len()).sum()
    }
    pub(crate) fn load(
        game: &Path,
        clips: &Set<String>,
        rigs: &Set<String>,
        packed: &Path,
    ) -> Result<Self> {
        let tool = install::vrf()?;
        let dump = |ext: &str| {
            let mut cmd = Command::new(&tool);
            cmd.arg("-i")
                .arg(game.join("pak01_dir.vpk"))
                .arg("--game")
                .arg(game)
                .args(["-e", ext, "-b", "DATA"]);
            cmd
        };
        let raw = dump("vnmskel_c").output()?;
        ensure!(
            raw.status.success(),
            "Skeleton extraction failed: {}",
            String::from_utf8_lossy(&raw.stderr)
        );
        let skeletons = skeletons(std::str::from_utf8(&raw.stdout)?, rigs)?;
        let writer = BufWriter::new(File::create_new(packed)?);
        let mut job = dump("vnmclip_c").stdout(Stdio::piped()).spawn()?;
        let source = job.stdout.take().context("Missing clip data")?;
        let result = read_clips(BufReader::new(source), clips, writer);
        let status = job.wait()?;
        let clips = result?;
        ensure!(status.success(), "Could not read clip metadata");
        for (name, clip) in &clips {
            ensure!(
                skeletons.contains_key(&clip.skeleton),
                "Unknown skeleton for {name}"
            );
        }
        Ok(Self { clips, skeletons })
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    const CLIP: &str = "[1/1] run.vnmclip_c\n\tm_skeleton = resource:\"actor.vnmskel\"\n\tm_nNumFrames = 2\n\tm_flDuration = 1.0\n\tm_bIsAdditive = true\n\tm_events = [  ]\n\tm_secondaryAnimations = [  ]\n\tm_floatChannelData = [  ]\n\tm_modelSpaceSamplingChain = [  ]\n";
    #[test]
    fn checks_flags_names_clock_and_frame_count() -> Result<()> {
        let expected = Set::from(["run.vnmclip".to_owned()]);
        let clips = read_clips(CLIP.as_bytes(), &expected, std::io::sink())?;
        assert!(matches!(
            clips["run.vnmclip"].tracks,
            Some(TrackRecord::Unavailable(_))
        ));
        assert!(clips["run.vnmclip"].additive);
        assert_eq!(clips["run.vnmclip"].frames, 2);
        for (a, b) in [
            ("run.", "bad."),
            ("Frames = 2", "Frames = 0"),
            ("1.0", "NaN"),
            ("m_bIsAdditive", "m_other"),
            ("1/1", "1/2"),
        ] {
            assert!(read_clips(CLIP.replace(a, b).as_bytes(), &expected, std::io::sink()).is_err());
        }
        Ok(())
    }
    #[test]
    fn preserves_mask_order_and_sparse_weights() -> Result<()> {
        let raw = "\t[\n\t\t{\n\t\t\tm_ID = \"hand\"\n\t\t\tm_primaryWeightList = \n\t\t\t{\n\t\t\t\tm_skeletonName = resource_name:\"a\"\n\t\t\t\tm_boneIDs = [ \"x\", \"x\" ]\n\t\t\t\tm_weights = [ 1.0, 0.1 ]\n\t\t\t}\n\t\t\tm_secondaryWeightLists = [  ]\n\t\t},\n\t]";
        let result = masks("a", raw)?;
        assert_eq!(result[0].bones, ["x", "x"]);
        assert_eq!(result[0].weights, [1.0, 0.1]);
        assert!(masks("b", raw).is_err());
        assert!(masks("a", &raw.replace(", 0.1", "")).is_err());
        assert!(masks("a", &raw.replace("0.1", "1.1")).is_err());
        assert!(masks("a", "[ truncated ]").is_err());
        Ok(())
    }
    #[test]
    fn validates_bone_hierarchy_and_pose_arrays() -> Result<()> {
        let fixture = "\n\tm_ID = \"x.vnmskel\"\n\tm_boneIDs = [ \"root\" ]\n\tm_parentIndices = [ -1 ]\n\tm_parentSpaceReferencePose = [ [ 0,0,0,1,0,0,0,1 ] ]\n\tm_modelSpaceReferencePose = [ [ 0,0,0,1,0,0,0,1 ] ]\n\tm_numBonesToSampleAtLowLOD = 1\n\tm_bIsPropSkeleton = false\n\tm_gameplayRelevantBoneIndices = [  ]\n";
        let fixture =
            &format!("{fixture}\tm_maskDefinitions = [  ]\n\tm_secondarySkeletons = [  ]\n");
        assert_eq!(skeleton("x.vnmskel", fixture)?.names, ["root"]);
        assert!(skeleton("x.vnmskel", &fixture.replace("-1", "0")).is_err());
        assert!(skeleton("wrong.vnmskel", fixture).is_err());
        assert_eq!(normalized("[\n\t[\n0,\n1,\n\t],\n]"), "[[0,1]]");
        Ok(())
    }
}
