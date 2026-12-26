use crate::{
    animation::{Animation, Skeleton},
    recipe::{Bits, Task},
};
use serde::Serialize;

#[path = "mask.rs"]
mod mask;

// Clients 6938 and 6950 ship the same animation runtime. The recording reader
// checks the recipe format on each actor before this decoder sees its bytes.
const AG2_RUNTIME: &str = "8f7384c82cd0a12bab92a96e3c982dcfbd84c0cc54c3a0f34780db191374fa17";

pub(crate) fn supported(library: Option<&str>) -> bool {
    library == Some(AG2_RUNTIME)
}

#[derive(Serialize, Debug)]
pub(crate) struct Sample {
    pub task: usize,
    slot: usize,
    pub clip: String,
    pub phase_u16: u16,
    pub phase: f32,
    pub seconds: f32,
}

#[derive(Serialize, Debug)]
struct MaskOp {
    operation: u8,
    #[serde(skip_serializing_if = "Option::is_none")]
    mask: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    weight_u8: Option<u8>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    inputs: Vec<u8>,
}

#[derive(Serialize, Debug)]
pub(crate) struct Blend {
    pub task: usize,
    pub weight_u8: u8,
    pub weight: f32,
    masks: Vec<MaskOp>,
}

#[derive(Serialize, Debug)]
pub(crate) struct Follow {
    pub task: usize,
    pub driven: String,
    pub reference: String,
    pub mode: u8,
}

#[derive(Serialize, Debug)]
pub(crate) struct Reach {
    pub task: usize,
    pub end: String,
    pub target: Option<String>,
    pub blend_pose: bool,
    pub weight_u8: u8,
    pub twist_u8: u8,
}

impl Reach {
    fn read(task: usize, bits: &mut Bits<'_>, rig: &Skeleton) -> Option<Self> {
        let bone = |bits: &mut Bits<'_>| Some(rig.names[index(bits, rig.names.len())?].clone());
        let end = bone(bits)?;
        let target = if bits.take(1)? != 0 {
            Some(bone(bits)?)
        } else {
            bits.skip(98)?;
            None
        };
        let (blend_pose, weight_u8) = if bits.take(1)? != 0 {
            (bits.take(1)? == 0, bits.take(8)?)
        } else {
            (false, 255)
        };
        let twist_u8 = if bits.take(1)? != 0 { bits.take(8)? } else { 0 };
        Some(Self {
            task,
            end,
            target,
            blend_pose,
            weight_u8,
            twist_u8,
        })
    }
}

#[derive(Serialize, Debug)]
pub(crate) struct Look {
    pub task: usize,
    pub bones_tip_first: Vec<String>,
    pub weights_u8: Vec<u8>,
    pub forward: [f64; 3],
    pub offset: Option<[f64; 3]>,
    pub influence_u16: u16,
    pub target: [f64; 3],
}

impl Look {
    fn read(task: usize, bits: &mut Bits<'_>, rig: &Skeleton) -> Option<Self> {
        fn vector(bits: &mut Bits<'_>, range: f64) -> Option<[f64; 3]> {
            let raw = [bits.word(16)?, bits.word(16)?, bits.word(16)?];
            Some(raw.map(|v| (2. * f64::from(v) / 65535. - 1.) * range))
        }
        let mut bone = index(bits, rig.names.len())?;
        let count = usize::from(bits.take(3)?);
        let forward = vector(bits, 1.)?;
        let offset = if bits.take(1)? != 0 {
            Some(vector(bits, 64.)?)
        } else {
            None
        };
        if count == 0 || count != usize::from(bits.take(3)?) {
            return None;
        }
        let mut bones_tip_first = Vec::with_capacity(count);
        let mut weights_u8 = Vec::with_capacity(count);
        for i in 0..count {
            if i != 0 {
                let parent = usize::try_from(*rig.parents.get(bone)?).ok()?;
                if parent >= bone {
                    return None;
                }
                bone = parent;
            }
            bones_tip_first.push(rig.names[bone].clone());
            weights_u8.push(bits.take(8)?);
        }
        Some(Self {
            task,
            bones_tip_first,
            weights_u8,
            forward,
            offset,
            influence_u16: bits.word(16)?,
            target: vector(bits, 2000.)?,
        })
    }
}

#[derive(Serialize, Debug)]
pub(crate) struct Playback {
    pub samples: Vec<Sample>,
    pub blends: Vec<Blend>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub follows: Vec<Follow>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub looks: Vec<Look>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub reaches: Vec<Reach>,
    task_bit_offsets: Vec<usize>,
    bits_consumed: usize,
}

fn width(count: usize) -> u8 {
    (usize::BITS - count.leading_zeros()) as u8
}

fn index(bits: &mut Bits<'_>, count: usize) -> Option<usize> {
    let v = usize::from(bits.word(width(count))?);
    (v < count).then_some(v)
}

fn masks(bits: &mut Bits<'_>, count: usize) -> Option<Vec<MaskOp>> {
    if bits.take(1)? == 0 {
        return Some(Vec::new());
    }
    let n = bits.take(5)?;
    if n == 0 {
        return None;
    }
    let w = width(n.into());
    let mut ops = Vec::with_capacity(n.into());
    for i in 0..n {
        let operation = bits.take(3)?;
        let mut op = MaskOp {
            operation,
            mask: None,
            weight_u8: None,
            inputs: Vec::new(),
        };
        match operation {
            0 => op.mask = Some(index(bits, count)?),
            1..=4 => {
                let inputs = match operation {
                    1 => 0,
                    3 => 1,
                    _ => 2,
                };
                for _ in 0..inputs {
                    let source = bits.take(w)?;
                    if source >= i {
                        return None;
                    }
                    op.inputs.push(source);
                }
                if operation != 4 {
                    op.weight_u8 = Some(bits.take(8)?)
                }
            }
            _ => return None,
        }
        ops.push(op);
    }
    Some(ops)
}

pub(crate) fn decode(
    tasks: &[Task],
    body: &[u8],
    slots: &[&str],
    skeleton: &str,
    library: &Animation,
) -> Option<Playback> {
    let rig = library.skeletons.get(skeleton)?;
    if rig.has_secondary || tasks.is_empty() {
        return None;
    }
    let mut bits = Bits {
        bytes: body,
        offset: 0,
    };
    let mut samples = Vec::new();
    let mut blends = Vec::new();
    let mut follows = Vec::new();
    let mut looks = Vec::new();
    let mut reaches = Vec::new();
    let mut task_bit_offsets = Vec::with_capacity(tasks.len());
    for (task, entry) in tasks.iter().enumerate() {
        task_bit_offsets.push(bits.offset);
        match entry.kind {
            1 => {
                let slot = index(&mut bits, slots.len())?;
                let clip = slots[slot];
                let info = library.clips.get(clip)?;
                if info.skeleton != skeleton {
                    return None;
                }
                let phase_u16 = bits.word(16)?;
                let phase = f32::from(phase_u16) / f32::from(u16::MAX);
                samples.push(Sample {
                    task,
                    slot,
                    clip: clip.to_owned(),
                    phase_u16,
                    phase,
                    seconds: phase * info.seconds,
                });
            }
            6..=9 => {
                let weight_u8 = bits.take(8)?;
                let masks = masks(&mut bits, rig.masks.len())?;
                blends.push(Blend {
                    task,
                    weight_u8,
                    weight: f32::from(weight_u8) / 255.,
                    masks,
                });
            }
            10 => looks.push(Look::read(task, &mut bits, rig)?),
            11 => {
                let driven = index(&mut bits, rig.names.len())?;
                let reference = index(&mut bits, rig.names.len())?;
                follows.push(Follow {
                    task,
                    driven: rig.names[driven].clone(),
                    reference: rig.names[reference].clone(),
                    mode: bits.take(2)?,
                });
            }
            4 => reaches.push(Reach::read(task, &mut bits, rig)?),
            0 | 5 => bits.skip(6)?,
            3 | 12 => {}
            _ => return None,
        }
    }
    // The dynamic buffer retains older bytes beyond the current task sequence.
    Some(Playback {
        samples,
        blends,
        follows,
        looks,
        reaches,
        task_bit_offsets,
        bits_consumed: bits.offset,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::recipe::topology;
    fn animations() -> Animation {
        serde_json::from_value(serde_json::json!({
            "skeletons":{"actor":{"id":"actor","names":["root"],"parents":[-1],"coarse":1,
                "masks":[],"has_secondary":false,"prop":false,"game_bones":[],"local":[],"world":[]}},
            "clips":{"a":{"skeleton":"actor","seconds":2.0,"frames":3,"additive":false,
                "events":false,"secondary":false,"model_space":false,"float_channels":false}}
        })).unwrap()
    }

    #[test]
    fn phase_crosses_bytes_and_old_trailing_bytes_are_ignored() {
        let anim = animations();
        let tasks = topology(&[0x31, 0]).unwrap();
        let slots = ["a", "unknown"];
        let result = decode(&tasks, &[252, 255, 255, 33], &slots, "actor", &anim).unwrap();
        assert_eq!(result.bits_consumed, 18);
        assert_eq!(result.samples[0].seconds, 2.);
        for body in [&[1, 0, 0][..], &[2, 0, 0], &[0, 0]] {
            assert!(decode(&tasks, body, &slots, "actor", &anim).is_none());
        }
        assert!(decode(&tasks, &[0, 0, 0], &slots, "other", &anim).is_none());
    }

    #[test]
    fn requires_the_verified_runtime_across_client_updates() {
        assert!(supported(Some(AG2_RUNTIME)));
        assert!(!supported(None));
        assert!(!supported(Some(&AG2_RUNTIME[..63])));
        let changed = format!("{}0", &AG2_RUNTIME[..63]);
        assert!(!supported(Some(&changed)));
    }
    #[test]
    fn reach_preserves_bone_targets_and_optional_weights() {
        let mut library = animations();
        let rig = library.skeletons.get_mut("actor").unwrap();
        rig.names.extend(["hand".into(), "handle".into()]);
        let parse = |bytes: &[u8]| {
            let mut reader = Bits { bytes, offset: 0 };
            let reach = Reach::read(3, &mut reader, rig)?;
            Some((reader.offset, reach))
        };
        let named = 1u32 | 1 << 2 | 2 << 3;
        let (len, r) = parse(&[named as u8]).unwrap();
        assert_eq!(
            (len, r.end.as_str(), r.target.as_deref()),
            (7, "hand", Some("handle"))
        );
        assert_eq!((r.weight_u8, r.twist_u8), (255, 0));
        let full = named | 1 << 5 | 100 << 7 | 1 << 15 | 210 << 16;
        let (len, r) = parse(&full.to_le_bytes()).unwrap();
        assert_eq!(
            (len, r.blend_pose, r.weight_u8, r.twist_u8),
            (24, true, 100, 210)
        );
        assert!(parse(&full.to_le_bytes()[..2]).is_none());
        assert!(parse(&[3]).is_none());
        assert!(parse(&[1 | 1 << 2 | 3 << 3]).is_none());
        let (len, r) = parse(&[0; 13]).unwrap();
        assert_eq!(len, 103);
        assert!(r.target.is_none());
        assert!(parse(&[0; 12]).is_none());
    }

    #[test]
    fn reads_look_bones_and_raw_weights_across_byte_boundaries() {
        let mut library = animations();
        let rig = library.skeletons.get_mut("actor").unwrap();
        rig.names.extend(["neck".into(), "eye".into()]);
        rig.parents.extend([0, 1]);
        let mut packet = vec![];
        let mut write = |v: u16, n: u8| {
            packet.extend((0..n).map(|i| (v >> i & 1) as u8));
        };
        write(2, 2);
        write(2, 3);
        for x in [65535, 0, 32768] {
            write(x, 16);
        }
        write(1, 1);
        for x in [0, 65535, 32767] {
            write(x, 16);
        }
        write(2, 3);
        write(64, 8);
        write(191, 8);
        write(34567, 16);
        for x in [65535, 0, 32768] {
            write(x, 16);
        }
        let mut bytes = vec![0u8; packet.len().div_ceil(8)];
        for (i, b) in packet.iter().enumerate() {
            bytes[i / 8] |= b << (i % 8);
        }
        let parse = |bytes: &[u8]| {
            let mut reader = Bits { bytes, offset: 0 };
            let look = Look::read(3, &mut reader, rig)?;
            assert_eq!(reader.offset, packet.len());
            Some(look)
        };
        let look = parse(&bytes).unwrap();
        assert_eq!(look.bones_tip_first, ["eye", "neck"]);
        assert_eq!(look.weights_u8, [64, 191]);
        assert_eq!(look.influence_u16, 34567);
        assert_eq!(look.forward[..2], [1., -1.]);
        assert_eq!(look.offset.unwrap()[..2], [-64., 64.]);
        assert_eq!(look.target[..2], [2000., -2000.]);
        for n in 0..bytes.len() {
            assert!(parse(&bytes[..n]).is_none());
        }
        for first in [3 | 2 << 2, 2 << 2, 2 | 3 << 2, 2] {
            let mut bad = bytes.clone();
            bad[0] = (bad[0] & !31) | first;
            assert!(parse(&bad).is_none());
        }
    }

    #[test]
    fn reads_follow_endpoints_in_order_and_checks_both_indices() {
        let mut anim = animations();
        anim.skeletons
            .get_mut("actor")
            .unwrap()
            .names
            .extend(["hand".into(), "gear".into()]);
        let tasks = [
            Task {
                kind: 1,
                inputs: vec![],
            },
            Task {
                kind: 11,
                inputs: vec![0],
            },
        ];
        let packet = |a: u32, b: u32, m: u32| ((a | b << 2 | m << 4) << 17).to_le_bytes();
        let d = decode(&tasks, &packet(2, 1, 2), &["a"], "actor", &anim).unwrap();
        let f = &d.follows[0];
        assert_eq!(
            (
                f.task,
                f.driven.as_str(),
                f.reference.as_str(),
                f.mode,
                d.bits_consumed
            ),
            (1, "gear", "hand", 2, 23)
        );
        for bytes in [packet(3, 0, 0), packet(1, 3, 0)] {
            assert!(decode(&tasks, &bytes, &["a"], "actor", &anim).is_none());
        }
        assert!(decode(&tasks, &packet(2, 1, 0)[..2], &["a"], "actor", &anim).is_none());
    }

    #[test]
    fn resolves_two_samples_and_an_unmasked_weight() {
        let anim = animations();
        let tasks = topology(&[0x72, 0x84, 0x11]).unwrap();
        let body = ((1u64 << 16) | (128u64 << 34)).to_le_bytes();
        let result = decode(&tasks, &body, &["a"], "actor", &anim).unwrap();
        assert_eq!(result.bits_consumed, 43);
        assert_eq!(result.samples[0].phase_u16, 32768);
        assert_eq!(result.blends[0].weight_u8, 128);
        assert!(result.blends[0].masks.is_empty());
        assert!(decode(&tasks, &body[..5], &["a"], "actor", &anim).is_none());
    }
    #[test]
    fn encoded_layer_weight_is_independent_of_mask_strength() {
        let task = |weight: u8, mask: u8, code: u8| {
            let packet = 3u32 | (u32::from(code) << 6) | (u32::from(mask) << 9);
            Blend {
                task: 2,
                weight_u8: weight,
                weight: f32::from(weight) / 255.,
                masks: masks(
                    &mut Bits {
                        bytes: &packet.to_le_bytes(),
                        offset: 0,
                    },
                    1,
                )
                .unwrap(),
            }
        };
        let anim = animations();
        let rig = &anim.skeletons["actor"];
        for (outer, mask) in [(255, 255), (254, 255), (255, 254), (0, 128)] {
            let item = task(outer, mask, 1);
            assert_eq!(
                item.bone_weights(rig).unwrap(),
                Some(vec![f64::from(mask) / 255.])
            );
        }
        let mut pair = task(255, 255, 1);
        pair.masks.extend(task(255, 255, 1).masks);
        assert!(pair.bone_weights(rig).is_err());
    }

    #[test]
    fn mask_list_checks_references_and_rejects_truncation() {
        let parse = |data: &[u8]| {
            masks(
                &mut Bits {
                    bytes: data,
                    offset: 0,
                },
                2,
            )
        };
        assert!(parse(&[0]).unwrap().is_empty());
        assert_eq!(parse(&[3, 2]).unwrap()[0].mask, Some(1));
        for bytes in [&[1u8][..], &[3], &[3, 4], &[0x83, 0], &[0xc3, 1]] {
            assert!(parse(bytes).is_none());
        }
    }
}
