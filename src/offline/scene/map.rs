use super::super::{
    ffi::*,
    host::{GPU, Host, RS, SCENE},
};
use super::{environment::Environment, resources::wait_resident};
use anyhow::{Result, ensure};

const WORLD: &str = "WorldRendererMgr001";

#[repr(C)]
struct WorldArgs {
    map: S,
    alternate: S,
    owner: P,
    listener: P,
    group: I,
    instance: I,
    priority: u8,
    asynchronous: bool,
    options: [u8; 14],
}
const _: () = assert!(size_of::<WorldArgs>() == 56);

pub(super) struct Midtown {
    host: &'static Host,
    scene: bool,
    mounted: bool,
}
impl Midtown {
    pub fn new(host: &'static Host) -> Result<Self> {
        let sw = core_call!(host,SCENE,46,P,S=>c"ReplayLab".as_ptr());
        host.register("scenesystem", "sw", sw)?;
        let mut map = Self {
            host,
            scene: true,
            mounted: false,
        };
        ensure!(
            cstring(core_call!(host, "sw", 10, S) as P)? == "ReplayLab",
            "Scene world name mismatch"
        );
        let req = WorldArgs {
            map: c"dl_midtown".as_ptr(),
            alternate: c"".as_ptr(),
            owner: sw,
            listener: 0,
            group: 0,
            instance: 0,
            priority: 255,
            asynchronous: false,
            options: [0; 14],
        };
        let world = core_call!(host,WORLD,11,P,P=>at(&req));
        host.register("worldrenderer", "world", world)?;
        map.mounted = true;
        ensure!(
            core_call!(host, "world", 2, B)
                && !core_call!(host, "world", 3, B)
                && core_call!(host, "world", 11, P) == sw,
            "World not ready"
        );
        let mut lo = [0f32; 4];
        let mut hi = [0f32; 4];
        ensure!(
            core_call!(host,"world",6,B,P=>out(&mut lo),P=>out(&mut hi))
                && (0..3).all(|i| (lo[i] + hi[i]).is_finite() && lo[i] < hi[i]),
            "World bounds missing"
        );
        let level = core_call!(host,WORLD,17,P,P=>world);
        host.register("worldrenderer", "level", level)?;
        core_call!(host,"level",0,(),P=>sw,I=>0);
        core_call!(host,"level",5,(),I=>0,I=>1);
        ensure!(core_call!(host, "sw", 8, I) > 0, "Missing map objects");
        core_call!(host,"world",16,(),u8=>1);
        Ok(map)
    }
    pub fn update(&self, env: &Environment) -> Result<()> {
        let host = self.host;
        core_call!(host, WORLD, 32, ());
        core_call!(host, RS, 14, ());
        core_call!(host,SCENE,76,(),I=>1);
        wait_resident(
            host,
            [
                "lightprobetexture",
                "lightprobetexture_dlshd",
                "cubemaptexture",
                "BRDFLookup",
                "BlueNoise",
            ]
            .map(|key| env.bindings[key]),
        )
    }
    pub fn flush(&self) -> Result<()> {
        core_call!(self.host, SCENE, 26, B);
        Ok(())
    }
    pub fn close(&mut self) -> Result<()> {
        let host = self.host;
        if std::mem::take(&mut self.mounted) {
            core_call!(host, "world", 1, I);
        }
        if std::mem::take(&mut self.scene) {
            core_call!(host,SCENE,20,(),P=>host.get(GPU)?,I=>1);
            core_call!(host,SCENE,25,(),f32=>1./64.);
            self.flush()?;
            core_call!(host, "sw", 1, ());
        }
        Ok(())
    }
}
impl Drop for Midtown {
    fn drop(&mut self) {
        let _ = self.close();
    }
}
