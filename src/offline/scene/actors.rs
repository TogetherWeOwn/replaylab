use super::super::{
    ffi::*,
    host::{Host, SCENE},
};
use super::{
    geometry::{self, Actor, Asset, Objects, Rig},
    resources::Resources,
    store,
};
use anyhow::{Context, Result, ensure};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

pub(super) const REPLAY_OBJECT: u64 = 1 << 48;
pub(super) const REPLAY_BODY: u64 = 1 << 33;

pub(super) struct Cast {
    resources: Resources,
    bindings: BTreeMap<String, P>,
    models: Vec<P>,
    actors: Vec<P>,
}

impl Cast {
    pub fn spawn(
        host: &'static Host,
        snow: bool,
        verified: &BTreeSet<String>,
        cache: &Path,
        assets: &BTreeMap<String, Asset>,
        actors: &[&Actor],
        objects: &Objects<'_>,
    ) -> Result<Self> {
        let mut cast = Self {
            resources: Resources::new(host),
            bindings: BTreeMap::new(),
            models: vec![],
            actors: vec![],
        };
        for &(name, prop) in &objects.props {
            let tr = geometry::transform(prop.origin, prop.angles, prop.scale)?;
            cast.add(name, verified, &tr, &prop.mesh_mask, snow, false)?;
        }
        let mut rigs = BTreeMap::new();
        for row in actors {
            let asset = assets.get(&row.assets).context("No actor asset")?;
            ensure!(row.material_group.is_none(), "Unsupported material");
            let measure = row.measurement.as_ref().context("Missing animation")?;
            let tr = geometry::transform(
                row.origin.context("Missing origin")?,
                row.root_angles.context("Missing root rotation")?,
                row.scale.context("Missing scale")?,
            )?;
            let (obj, binding) = cast.add(
                &asset.model,
                verified,
                &tr,
                row.mesh_group_mask
                    .as_deref()
                    .context("Missing mesh mask")?,
                snow,
                true,
            )?;
            let rig = match rigs.entry(&row.assets) {
                std::collections::btree_map::Entry::Vacant(slot) => slot.insert(asset.rig(cache)?),
                std::collections::btree_map::Entry::Occupied(slot) => slot.into_mut(),
            };
            pose(obj, ptr(binding), tr, rig, measure)?;
            cast.actors.push(obj);
        }
        Ok(cast)
    }

    fn add(
        &mut self,
        name: &str,
        verified: &BTreeSet<String>,
        tr: &[f32; 12],
        mask: &str,
        snow: bool,
        body: bool,
    ) -> Result<(P, P)> {
        let host = self.resources.host;
        ensure!(
            name.ends_with(".vmdl") && verified.contains(&format!("{name}_c")),
            "Unverified model {name}"
        );
        let binding = match self.bindings.entry(name.to_string()) {
            std::collections::btree_map::Entry::Occupied(e) => *e.get(),
            std::collections::btree_map::Entry::Vacant(e) => *e.insert(self.resources.open(name)?),
        };
        let bits = geometry::mask(mask)?;
        let obj = core_call!(host,"MeshSystem001",20,P,P=>binding,P=>at(tr),S=>c"AnimatableSceneObjectDesc".as_ptr(),u64=>0,u64=>1,P=>host.get("sw")?);
        ensure!(obj != 0, "No animated scene object");
        self.models.push(obj);
        let fast = u8::try_from(bits).unwrap_or_default();
        store(obj + 0xaf, fast);
        if fast == 0 {
            let mut info = ptr(obj + 0xc0);
            if info == 0 && bits != u64::MAX {
                core_call!(host,SCENE,127,(),P=>obj);
                info = ptr(obj + 0xc0);
                ensure!(info != 0, "No mesh data");
            }
            if info != 0 {
                store(info + 0x420, bits);
            }
        }
        if snow {
            let flags = read::<u64>(obj + 0x98);
            ensure!(
                flags & (REPLAY_OBJECT | REPLAY_BODY) == 0,
                "Replay group already in use"
            );
            store(
                obj + 0x98,
                flags | REPLAY_OBJECT | if body { REPLAY_BODY } else { 0 },
            );
            core_call!(host,SCENE,141,(),P=>obj);
        }
        Ok((obj, binding))
    }

    pub fn hide(&self, exclude: impl Fn(usize) -> bool) -> Result<()> {
        for (i, &obj) in self.actors.iter().enumerate() {
            let flags = read::<u64>(obj + 0x98);
            store(
                obj + 0x98,
                (flags & !(1 << 60)) | (u64::from(exclude(i)) << 60),
            );
            core_call!(self.resources.host,SCENE,141,(),P=>obj);
        }
        Ok(())
    }

    pub fn close(&mut self) -> Result<()> {
        while let Some(obj) = self.models.pop() {
            core_call!(self.resources.host,SCENE,16,(),P=>obj);
        }
        self.resources.close()
    }
}
impl Drop for Cast {
    fn drop(&mut self) {
        let _ = self.close();
    }
}

fn pose(obj: P, model: P, root: [f32; 12], rig: &Rig, m: &geometry::Measurement) -> Result<()> {
    ensure!(model != 0, "Missing model binding");
    let n = int(obj + 0xf0);
    let block = ptr(obj + 0xf8);
    let parent = ptr(model + 0x180);
    ensure!(
        block != 0 && parent != 0 && (1..1024).contains(&n) && int(model + 0x178) == n,
        "Unsupported skeleton"
    );
    let parents = (0..n as usize)
        .map(|i| read::<i16>(parent + 2 * i))
        .collect::<Vec<_>>();
    let initial = (0..n as usize)
        .map(|i| read::<[f32; 12]>(block + 48 * i))
        .collect::<Vec<_>>();
    for (i, bone) in rig
        .solve(root, &parents, &initial, m)?
        .into_iter()
        .enumerate()
    {
        store(block + 48 * i, bone);
    }
    Ok(())
}
