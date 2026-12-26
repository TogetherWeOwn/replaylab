//! Resolve the rest pose for each scene instance. A skinned mesh node can
//! be at the origin while its joints are placed elsewhere in the scene.
use super::*;

pub(super) fn globals(scene: &gltf::Scene<'_>, count: usize) -> Result<Vec<Option<DMat4>>> {
    globals_with(scene, count, Overrides::Local(&[]))
}

#[derive(Clone, Copy)]
pub(super) enum Overrides<'a> {
    Local(&'a [Option<DMat4>]),
    World(&'a [Option<DMat4>]),
}

pub(super) fn globals_with(
    scene: &gltf::Scene<'_>,
    count: usize,
    values: Overrides<'_>,
) -> Result<Vec<Option<DMat4>>> {
    fn visit(
        n: gltf::Node<'_>,
        parent: DMat4,
        depth: usize,
        values: Overrides<'_>,
        out: &mut [Option<DMat4>],
    ) -> Result<()> {
        ensure!(depth < 128, "Invalid joint hierarchy");
        let rest = || DMat4::from_cols_array_2d(&n.transform().matrix().map(|r| r.map(f64::from)));
        let transform = match values {
            Overrides::Local(locals) => {
                parent
                    * locals
                        .get(n.index())
                        .copied()
                        .flatten()
                        .unwrap_or_else(rest)
            }
            Overrides::World(world) => world
                .get(n.index())
                .copied()
                .flatten()
                .unwrap_or_else(|| parent * rest()),
        };
        ensure!(transform.is_finite(), "Invalid scene transform");
        let entry = out.get_mut(n.index()).context("Unknown scene node")?;
        ensure!(
            entry.replace(transform).is_none(),
            "Repeated node in scene hierarchy"
        );
        for child in n.children() {
            visit(child, transform, depth + 1, values, out)?;
        }
        Ok(())
    }
    let mut result = vec![None; count];
    for n in scene.nodes() {
        visit(n, DMat4::IDENTITY, 0, values, &mut result)?;
    }
    Ok(result)
}

pub(super) fn palette(
    skin: gltf::Skin<'_>,
    world: &[Option<DMat4>],
    buffers: &[Vec<u8>],
) -> Result<Vec<DMat4>> {
    let joints = skin
        .joints()
        .map(|n| {
            world
                .get(n.index())
                .copied()
                .flatten()
                .context("Unplaced joint")
        })
        .collect::<Result<Vec<_>>>()?;
    ensure!(!joints.is_empty(), "Missing skin joints");
    if skin.inverse_bind_matrices().is_none() {
        return Ok(joints);
    }
    let reader = skin.reader(|b| buffers.get(b.index()).map(Vec::as_slice));
    let inverse = reader
        .read_inverse_bind_matrices()
        .context("Invalid inverse bind matrices")?;
    ensure!(
        inverse.len() == joints.len(),
        "Matrix count does not match joint count"
    );
    joints
        .into_iter()
        .zip(inverse)
        .map(|(joint, m)| {
            let product = joint * DMat4::from_cols_array_2d(&m.map(|r| r.map(f64::from)));
            ensure!(product.is_finite(), "Nonfinite joint matrix");
            Ok(product)
        })
        .collect()
}

// The palette already includes each joint's complete path to world space.
// Applying the mesh node transform again would displace the vertices twice.
fn point<const N: usize>(
    p: [f32; 3],
    ids: [u16; N],
    weights: [f32; N],
    bones: &[DMat4],
) -> Result<DVec3> {
    let point = DVec3::from(p.map(f64::from));
    let mut total = 0.;
    let mut sum = DVec3::ZERO;
    for (j, w) in ids.into_iter().zip(weights) {
        ensure!(w.is_finite() && w >= 0., "Invalid skin weight");
        if w == 0. {
            continue;
        }
        let m = bones.get(j as usize).context("Unknown joint")?;
        sum += m.transform_point3(point) * f64::from(w);
        total += f64::from(w);
    }
    ensure!(
        total > 0. && sum.is_finite(),
        "Unweighted or invalid joint position"
    );
    Ok(sum / total)
}

pub(super) fn positions(
    pr: &gltf::Primitive<'_>,
    buffers: &[Vec<u8>],
    positions: &[[f32; 3]],
    bones: &[DMat4],
) -> Result<Vec<DVec3>> {
    ensure!(
        !pr.attributes()
            .any(|(s, _)| matches!(s,gltf::Semantic::Joints(n)|gltf::Semantic::Weights(n) if n>1)),
        "More than eight influences per vertex"
    );
    let r = pr.reader(|b| buffers.get(b.index()).map(Vec::as_slice));
    let ids = r
        .read_joints(0)
        .context("Missing vertex joints")?
        .into_u16();
    let weights = r
        .read_weights(0)
        .context("Missing vertex weights")?
        .into_f32();
    ensure!(
        ids.len() == positions.len() && weights.len() == positions.len(),
        "Mismatched vertex data"
    );
    let rows = positions.iter().zip(ids).zip(weights);
    if pr.get(&gltf::Semantic::Joints(1)).is_none() && pr.get(&gltf::Semantic::Weights(1)).is_none()
    {
        return rows.map(|((&p, i), w)| point(p, i, w, bones)).collect();
    }
    let joints = r
        .read_joints(1)
        .context("Missing second joint set")?
        .into_u16();
    let extra = r
        .read_weights(1)
        .context("Missing second weight set")?
        .into_f32();
    ensure!(
        joints.len() == positions.len() && extra.len() == positions.len(),
        "Mismatched second joint set"
    );
    rows.zip(joints.zip(extra))
        .map(|(((&p, i), w), (j, x))| point(p, join(i, j), join(w, x), bones))
        .collect()
}

fn join<T>([a, b, c, d]: [T; 4], [e, f, g, h]: [T; 4]) -> [T; 8] {
    [a, b, c, d, e, f, g, h]
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn joint_hierarchy_places_two_copies_of_one_mesh() -> Result<()> {
        let b = br#"{"asset":{"version":"2.0"},"scenes":[{"nodes":[0,2]}],"nodes":[
        {"translation":[-14,4,0],"children":[1]},
        {"translation":[1,2,3]},
        {"translation":[16,0,0],"children":[3]},
        {"translation":[1,2,3]}],
        "skins":[{"joints":[1]},{"joints":[3]}]}"#;
        let doc = gltf::Gltf::from_slice(b)?;
        let global = globals(&doc.scenes().next().unwrap(), 4)?;
        let mut skins = doc.skins();
        for x in [[-13., 6., 3.], [17., 2., 3.]] {
            let bones = palette(skins.next().unwrap(), &global, &[])?;
            assert_eq!(
                point([0.; 3], [0; 4], [1., 0., 0., 0.], &bones)?,
                DVec3::from(x)
            );
        }
        assert!(palette(doc.skins().next().unwrap(), &[None; 4], &[]).is_err());
        Ok(())
    }
    #[test]
    fn mixed_weights_and_unavailable_joints() -> Result<()> {
        let a = DMat4::from_translation(DVec3::X * 4.);
        let b = DMat4::from_translation(DVec3::Y * 4.);
        let p = [0., 0., 1.];
        let joints = [0, 1, 0, 0];
        assert_eq!(
            point(p, join([0; 4], [1; 4]), join([1.; 4], [3.; 4]), &[a, b])?,
            DVec3::new(1., 3., 1.)
        );
        assert!(point(p, join([0; 4], [9; 4]), join([1.; 4], [1.; 4]), &[a, b]).is_err());
        assert_eq!(
            point(p, joints, [0.25, 0.75, 0., 0.], &[a, b])?,
            DVec3::new(1., 3., 1.)
        );
        assert_eq!(
            point(p, joints, [0.125, 0.375, 0., 0.], &[a, b])?,
            DVec3::new(1., 3., 1.)
        );
        assert!(point(p, joints, [0.5, 0.5, 0., 0.], &[a]).is_err());
        for weights in [[0.; 4], [-1., 2., 0., 0.], [f32::NAN, 0., 0., 0.]] {
            assert!(point(p, joints, weights, &[a, b]).is_err());
        }
        Ok(())
    }
}
