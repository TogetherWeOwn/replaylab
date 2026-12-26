use super::Blend;
use crate::animation::{Mask, Skeleton};
use std::collections::BTreeMap;

fn expand(
    mask: &Mask,
    indices: &BTreeMap<&str, usize>,
    parents: &[i32],
) -> Result<Vec<f64>, &'static str> {
    if mask.bones.len() != mask.weights.len() {
        return Err("invalid_mask_weights");
    }
    if mask.bones.is_empty() {
        return Ok(vec![1.; parents.len()]);
    }
    let mut authored = vec![None; parents.len()];
    for (name, &weight) in mask.bones.iter().zip(&mask.weights) {
        let &bone = indices.get(name.as_str()).ok_or("missing_mask_bone")?;
        if !(0.0..=1.0).contains(&weight) {
            return Err("invalid_mask_weights");
        }
        let weight = f64::from(weight);
        if authored[bone]
            .replace(weight)
            .is_some_and(|old| old != weight)
        {
            return Err("conflicting_mask_weights");
        }
    }

    let mut resolved = authored.clone();
    let mut path = Vec::new();
    for child in (1..parents.len()).rev() {
        let mut ancestor = parents[child] as usize;
        if resolved[child].is_some() && resolved[ancestor].is_some() {
            continue;
        }
        path.clear();
        while ancestor != 0 && authored[ancestor].is_none() {
            path.push(ancestor);
            ancestor = parents[ancestor] as usize;
        }
        let start = authored[ancestor].unwrap_or(0.);
        let step = match (authored[ancestor], resolved[child]) {
            (Some(from), Some(to)) => (to - from) / (path.len() + 1) as f64,
            _ => 0.,
        };
        resolved[child].get_or_insert(start);
        for (i, &bone) in path.iter().rev().enumerate() {
            resolved[bone] = Some(start + (i + 1) as f64 * step);
        }
    }
    Ok(resolved
        .into_iter()
        .map(Option::unwrap_or_default)
        .collect())
}

impl Blend {
    pub(crate) fn bone_weights(&self, rig: &Skeleton) -> Result<Option<Vec<f64>>, &'static str> {
        if self.masks.is_empty() {
            return Ok(None);
        }
        if self.masks.len() > 31 {
            return Err("invalid_mask_operation");
        }
        if rig.names.len() != rig.parents.len() || rig.parents.first() != Some(&-1) {
            return Err("invalid_mask_skeleton");
        }
        let mut indices = BTreeMap::new();
        for (i, name) in rig.names.iter().enumerate() {
            if name.is_empty()
                || indices.insert(name.as_str(), i).is_some()
                || (i != 0 && rig.parents[i] as usize >= i)
            {
                return Err("invalid_mask_skeleton");
            }
        }

        let mut outputs: Vec<Vec<f64>> = Vec::with_capacity(self.masks.len());
        let mut used = vec![false; self.masks.len()];
        for op in &self.masks {
            for &source in &op.inputs {
                let i = usize::from(source);
                if i >= outputs.len() {
                    return Err("invalid_mask_input");
                }
                used[i] = true;
            }
            let input = |&i: &u8| &outputs[usize::from(i)];
            let weight = op.weight_u8.map(|w| f64::from(w) / 255.);
            let weights = match (op.operation, op.mask, weight, op.inputs.as_slice()) {
                (0, Some(i), None, []) => {
                    let mask = rig.masks.get(i).ok_or("missing_mask")?;
                    expand(mask, &indices, &rig.parents)?
                }
                (1, None, Some(w), []) => vec![w; rig.names.len()],
                (2, None, Some(w), [a, b]) => input(a)
                    .iter()
                    .zip(input(b))
                    .map(|(x, y)| x * (1. - w) + y * w)
                    .collect(),
                (3, None, Some(w), [a]) => input(a).iter().map(|x| x * w).collect(),
                (4, None, None, [a, b]) => {
                    input(a).iter().zip(input(b)).map(|(x, y)| x * y).collect()
                }
                _ => return Err("invalid_mask_operation"),
            };
            outputs.push(weights);
        }
        if used[..used.len() - 1].contains(&false) {
            return Err("unused_mask_operation");
        }
        Ok(outputs.pop())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::playback::MaskOp;

    fn rig(bones: &[&str], weights: &[f32]) -> Skeleton {
        serde_json::from_value(serde_json::json!({
            "id": "actor", "names": ["root", "spine", "elbow", "wrist", "hand"],
            "parents": [-1, 0, 1, 2, 3], "coarse": 5, "has_secondary": false,
            "local": [], "world": [], "game_bones": [], "prop": false,
            "masks": [{"name": "arm", "skeleton": "actor", "bones": bones, "weights": weights}]
        }))
        .unwrap()
    }

    fn op(operation: u8, mask: Option<usize>, weight_u8: Option<u8>, inputs: &[u8]) -> MaskOp {
        MaskOp {
            operation,
            mask,
            weight_u8,
            inputs: inputs.to_vec(),
        }
    }

    fn blend(masks: Vec<MaskOp>) -> Blend {
        Blend {
            task: 2,
            weight_u8: 51,
            weight: 0.2,
            masks,
        }
    }

    fn selected() -> Blend {
        blend(vec![op(0, Some(0), None, &[])])
    }

    #[test]
    fn feathers_between_authored_bones_and_extends_to_unlisted_descendants() {
        let rig = rig(&["wrist", "root", "wrist"], &[0.875, 0.125, 0.875]);
        assert_eq!(
            selected().bone_weights(&rig),
            Ok(Some(vec![0.125, 0.375, 0.625, 0.875, 0.875]))
        );
    }

    #[test]
    fn unauthored_root_does_not_create_a_ramp() {
        let rig = rig(&["wrist"], &[0.75]);
        assert_eq!(
            selected().bone_weights(&rig),
            Ok(Some(vec![0., 0., 0., 0.75, 0.75]))
        );
    }

    #[test]
    fn unlisted_branch_walks_past_previously_interpolated_bones() {
        let mut rig = rig(&["root", "hand"], &[0.25, 1.]);
        rig.parents[3] = 1;
        assert_eq!(
            selected().bone_weights(&rig),
            Ok(Some(vec![0.25, 0.25, 0.25, 0.75, 1.]))
        );
    }

    #[test]
    fn empty_mask_is_full_weight_and_no_mask_has_no_weights() {
        let rig = rig(&[], &[]);
        assert_eq!(selected().bone_weights(&rig), Ok(Some(vec![1.; 5])));
        assert_eq!(blend(vec![]).bone_weights(&rig), Ok(None));
    }

    #[test]
    fn evaluates_ordered_operations_without_applying_the_layer_weight() {
        let rig = rig(&["root", "spine"], &[0.25, 0.75]);
        let layer = blend(vec![
            op(0, Some(0), None, &[]),
            op(1, None, Some(85), &[]),
            op(2, None, Some(85), &[0, 1]),
            op(3, None, Some(170), &[2]),
            op(4, None, None, &[3, 0]),
        ]);
        let report = serde_json::to_value(&layer).unwrap();
        let actual = layer.bone_weights(&rig).unwrap().unwrap();
        let mut expected = [11. / 36.; 5];
        expected[0] = 5. / 108.;
        assert_eq!(actual.len(), expected.len());
        for (x, y) in actual.iter().zip(expected) {
            assert!((x - y).abs() < 1e-14);
        }
        assert_eq!(serde_json::to_value(&layer).unwrap(), report);
    }

    #[test]
    fn rejects_missing_or_conflicting_entries_and_invalid_weights() {
        for bad in [
            rig(&["Root"], &[1.]),
            rig(&["root", "root"], &[0., 1.]),
            rig(&["root"], &[]),
            rig(&[], &[1.]),
        ] {
            assert!(selected().bone_weights(&bad).is_err());
        }
        let mut bad = rig(&["elbow"], &[1.]);
        for weight in [-0.1, 1.1, f32::NAN, f32::INFINITY] {
            bad.masks[0].weights[0] = weight;
            assert!(selected().bone_weights(&bad).is_err());
        }
    }

    #[test]
    fn rejects_ambiguous_names_and_broken_hierarchies() {
        let mut bad = rig(&[], &[]);
        for parents in [
            vec![],
            vec![-1, 0],
            vec![0, 0, 1, 2, 3],
            vec![-1, 0, -1, 2, 3],
            vec![-1, 0, 3, 2, 3],
        ] {
            bad.parents = parents;
            assert!(selected().bone_weights(&bad).is_err());
        }
        bad.parents = vec![-1, 0, 1, 2, 3];
        for name in ["root", ""] {
            bad.names[1] = name.into();
            assert!(selected().bone_weights(&bad).is_err());
        }
    }

    #[test]
    fn rejects_invalid_operations_references_and_unused_results() {
        let rig = rig(&[], &[]);
        let constant = || op(1, None, Some(128), &[]);
        for ops in [
            vec![op(0, Some(1), None, &[])],
            vec![op(0, Some(0), Some(1), &[])],
            vec![op(1, Some(0), Some(1), &[])],
            vec![op(1, None, None, &[])],
            vec![constant(), op(2, None, Some(1), &[0])],
            vec![constant(), op(3, None, Some(1), &[1])],
            vec![constant(), op(3, None, None, &[0])],
            vec![constant(), op(4, None, Some(1), &[0, 0])],
            vec![op(5, None, None, &[])],
            vec![constant(), constant()],
        ] {
            assert!(blend(ops).bone_weights(&rig).is_err());
        }
    }
}
