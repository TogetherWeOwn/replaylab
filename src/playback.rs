use crate::{
    animation::Animation,
    recipe::{Bits, Task},
};
use serde::Serialize;

pub(crate) fn supported(client: u32, library: Option<&str>) -> bool {
    client == 6938
        && library == Some("8f7384c82cd0a12bab92a96e3c982dcfbd84c0cc54c3a0f34780db191374fa17")
}

#[derive(Serialize, Debug)]
pub(crate) struct Sample {
    pub task: usize,
    slot: usize,
    pub clip: String,
    phase_u16: u16,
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
    weight_u8: u8,
    pub weight: f32,
    masks: Vec<MaskOp>,
}
impl Blend {
    pub fn full_layer(&self) -> bool {
        self.weight_u8 == 255
            && matches!(
                self.masks.as_slice(),
                [MaskOp {
                    operation: 1,
                    weight_u8: Some(255),
                    ..
                }]
            )
    }

    pub fn masked(&self) -> bool {
        !self.masks.is_empty()
    }
}

#[derive(Serialize, Debug)]
pub(crate) struct Follow {
    pub task: usize,
    pub driven: String,
    pub reference: String,
    pub mode: u8,
}

#[derive(Serialize, Debug)]
pub(crate) struct Playback {
    pub samples: Vec<Sample>,
    pub blends: Vec<Blend>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub follows: Vec<Follow>,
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

fn skip_modifier(kind: u8, bits: &mut Bits<'_>, bones: usize) -> Option<()> {
    match kind {
        0 | 5 => bits.skip(6)?,
        3 | 12 => {}
        4 => {
            index(bits, bones)?;
            if bits.take(1)? == 0 {
                bits.skip(98)?;
            } else {
                index(bits, bones)?;
            }
            if bits.take(1)? != 0 {
                bits.skip(9)?;
            }
            if bits.take(1)? != 0 {
                bits.skip(8)?;
            }
        }
        10 => {
            index(bits, bones)?;
            bits.skip(3 + 48)?;
            if bits.take(1)? != 0 {
                bits.skip(48)?;
            }
            let n = usize::from(bits.take(3)?);
            bits.skip(8 * n + 64)?;
        }
        _ => return None,
    }
    Some(())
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
            k => skip_modifier(k, &mut bits, rig.names.len())?,
        }
    }
    // The dynamic buffer retains older bytes beyond the current task sequence.
    Some(Playback {
        samples,
        blends,
        follows,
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
        assert!(!supported(6938, None));
        assert!(!supported(6938, Some("unknown")));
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
    fn full_layer_requires_both_weights_and_a_single_constant() {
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
        assert!(task(255, 255, 1).full_layer());
        assert!(!task(254, 255, 1).full_layer());
        assert!(!task(255, 254, 1).full_layer());
        assert!(!task(255, 0, 0).full_layer());
        let mut pair = task(255, 255, 1);
        pair.masks.extend(task(255, 255, 1).masks);
        assert!(!pair.full_layer());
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
