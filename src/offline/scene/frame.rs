use super::super::{
    ffi::*,
    host::{GPU, Host, RS, SCENE},
};
use super::{
    backdrop::{Backdrop, Snow},
    camera::{Camera, SNOW_SIZE, Viewport},
    environment::Environment,
    layers::{Dispatches, MATERIAL, texture},
    lighting::{self, Lighting},
    ownership::depth,
};
use anyhow::{Context, Result, ensure};

#[derive(Debug)]
pub(crate) struct ReadbackError;
impl std::fmt::Display for ReadbackError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Surface readback failed")
    }
}
impl std::error::Error for ReadbackError {}

fn surface(host: &Host, view: P, handle: u64, vp: Viewport, fmt: i32) -> Result<Vec<u8>> {
    let source = texture(host, view, handle)?;
    let rect = [0, 0, vp.width, vp.height];
    let pitch = vp.width * if fmt == 17 { 4 } else { 8 };
    let mut buf = vec![0x6du8; (pitch * vp.height) as usize];
    let ok = core_call!(host,GPU,74,B,P=>source,P=>at(&rect),I=>0,I=>0,P=>at(&rect),P=>buf.as_mut_ptr() as P,I=>fmt,I=>pitch);
    ensure!(ok && buf.iter().any(|&v| v != 0x6d), ReadbackError);
    Ok(buf)
}

pub(super) struct Frame<'a> {
    host: &'static Host,
    env: &'a Environment,
    light: &'a mut Lighting,
    callbacks: &'a mut Dispatches,
    vp: Viewport,
    position: [f64; 3],
    angles: [f64; 2],
    backdrop: Option<Backdrop>,
    pub snow: Snow,
}

impl<'a> Frame<'a> {
    pub fn new(
        env: &'a Environment,
        light: &'a mut Lighting,
        callbacks: &'a mut Dispatches,
        vp: Viewport,
        position: [f64; 3],
        angles: [f64; 2],
    ) -> Self {
        Self {
            host: super::super::host::instance(),
            env,
            light,
            callbacks,
            vp,
            position,
            angles,
            backdrop: None,
            snow: Snow::default(),
        }
    }
    pub fn render(&mut self) -> Result<(Vec<u8>, Vec<u32>)> {
        let host = self.host;
        let vp = self.vp;
        let (w, h) = (vp.width as usize, vp.height as usize);
        core_call!(host,SCENE,61,(),I=>vp.width,I=>vp.height);
        let camera = Camera::new(self.position, self.angles, vp, 4., 32768.)?;
        let mut key = [0u64; 2];
        core_call!(host, SCENE, 144, ());
        core_call!(host, MATERIAL, 20, ());
        core_call!(host, SCENE, 26, B);
        core_call!(host,SCENE,20,(),P=>host.get(GPU)?,I=>1);
        let request = (|| -> Result<_> {
            ensure!(
                core_call!(host,SCENE,97,P,P=>out(&mut key),I=>-1) == at(&key),
                "No view key"
            );
            let view = core_call!(host,SCENE,21,P,S=>c"ReplayLab camera".as_ptr(),P=>at(&key),P=>at(&camera),P=>0,P=>host.get("sw")?,P=>at(&vp),P=>0,u32=>0x10000);
            ensure!(view != 0, "No view");
            scene_call!(host,view,"view",24,(),I=>2);
            scene_call!(host,view,"view",65,(),f32=>0.);
            let mut exposure = 1f32;
            scene_call!(host,view,"view",27,(),P=>out(&mut exposure));
            scene_call!(host,view,"view",48,(),u8=>1);
            let targets = self.callbacks.draw(
                view,
                vp,
                self.env,
                self.light,
                self.angles,
                self.backdrop.is_none(),
            )?;
            Ok((view, targets))
        })();
        core_call!(host,SCENE,25,(),f32=>1./64.);
        let ok = core_call!(host, SCENE, 26, B);
        let (view, targets) = request?;
        ensure!(ok, "No frame");
        targets.verify()?;
        let mut hdr = surface(host, view, targets.color, vp, 15)?;
        let mut z = surface(host, view, targets.depth, vp, 48)?;
        if let Some((roof, ground)) = targets.snow {
            let top = surface(host, view, roof, Viewport::new(SNOW_SIZE, SNOW_SIZE), 48)?;
            let floor = surface(host, view, ground, vp, 48)?;
            self.snow
                .observe(&top, &floor, (SNOW_SIZE * SNOW_SIZE) as usize, w * h)?;
        }
        if let Some((distance, shade)) = targets.backdrop {
            self.backdrop = Some(Backdrop::new(
                &surface(host, view, distance, vp, 17)?,
                &surface(host, view, shade, vp, 15)?,
                w,
                h,
            )?);
        }
        if lighting::black() {
            self.backdrop
                .as_ref()
                .context("Missing backdrop")?
                .resolve(&mut hdr, &mut z)?;
        }
        core_call!(host, RS, 14, ());
        core_call!(host,SCENE,76,(),I=>1);
        Ok((hdr, depth(&z, w * h)?))
    }
}
