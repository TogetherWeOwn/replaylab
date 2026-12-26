use super::super::{
    ffi::*,
    host::{GPU, Host},
};
use super::{
    actors::{REPLAY_BODY, REPLAY_OBJECT},
    atmosphere::view_constants,
    camera::{Camera, SNOW_BOTTOM, SNOW_SIZE, SNOW_TOP, SNOW_WIDTH, Viewport},
    environment::{Environment, signal},
    lighting::{self, EXCLUDE_SNOW, FORWARD_ONLY, LEGACY_BLACK, Lighting, token},
    store,
};
use anyhow::{Context, Result, ensure};
use std::ffi::CStr;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

pub(super) const MATERIAL: &str = "VMaterialSystem2_001";
const NO_TARGET: u64 = u64::MAX;

#[derive(Clone, Copy)]
struct Binding {
    handle: P,
    index: I,
}
type Slot = (u32, Binding, i32);

#[repr(C)]
struct Pass {
    table: *const PassMethods,
    host: &'static Host,
    view: P,
    layer: AtomicUsize,
    shader: P,
    viewport: Viewport,
    index: usize,
    progress: Arc<AtomicUsize>,
    settings: [u8; 0x3a0],
}

#[repr(C)]
struct PassMethods {
    run: unsafe extern "system" fn(*const Pass, P, P, P),
    dispose: extern "system" fn(P, I) -> P,
    world: extern "system" fn(P) -> B,
}
extern "system" fn dispose(obj: P, _: I) -> P {
    obj
}
extern "system" fn world(_: P) -> B {
    false
}
unsafe extern "system" fn dispatch(obj: *const Pass, view: P, ctx: P, layer: P) {
    let pass = unsafe { &*obj };
    if !matches!(
        std::panic::catch_unwind(|| pass.run(view, ctx, layer)),
        Ok(Ok(()))
    ) {
        pass.progress.store(usize::MAX, Ordering::Release);
    }
}
static CALLBACKS: PassMethods = PassMethods {
    run: dispatch,
    dispose,
    world,
};

impl Pass {
    fn run(&self, view: P, ctx: P, layer: P) -> Result<()> {
        ensure!(
            view == self.view && layer != 0 && layer == self.layer.load(Ordering::Acquire),
            "Unexpected layer"
        );
        ensure!(
            core_call!(self.host,MATERIAL,41,B,P=>self.shader,P=>at(&self.settings),P=>ctx),
            "Compute shader failed"
        );
        scene_call!(self.host,ctx,"ctx",100,(),I=>self.viewport.width,I=>self.viewport.height,I=>1);
        ensure!(
            self.progress
                .compare_exchange(
                    self.index,
                    self.index + 1,
                    Ordering::AcqRel,
                    Ordering::Acquire
                )
                .is_ok(),
            "Unexpected lighting order"
        );
        Ok(())
    }
}

#[derive(Default)]
pub(super) struct Dispatches {
    // The engine retains these object addresses through the final scene flush.
    #[allow(clippy::vec_box)]
    passes: Vec<Box<Pass>>,
}
pub(super) struct Targets {
    pub color: u64,
    pub depth: u64,
    pub snow: Option<(u64, u64)>,
    pub backdrop: Option<(u64, u64)>,
    progress: Arc<AtomicUsize>,
    expected: usize,
}
impl Targets {
    pub fn verify(&self) -> Result<()> {
        lighting::verify()?;
        ensure!(
            self.progress.load(Ordering::Acquire) == self.expected,
            "Unexpected lighting dispatch"
        );
        Ok(())
    }
}

#[derive(Clone, Copy)]
struct Layer(P);
impl Layer {
    fn new(addr: P) -> Result<Self> {
        ensure!(addr != 0, "Missing scene layer");
        Ok(Self(addr))
    }
    fn flags(self, mask: u64) {
        self.bits(0x48, mask);
    }
    fn bits(self, k: usize, mask: u64) {
        store(self.0 + k, read::<u64>(self.0 + k) | mask);
    }
    fn include(self, mask: u64) {
        self.bits(0x480, mask);
    }
    fn exclude(self, mask: u64) {
        self.bits(0x488, mask);
    }
    fn require(self, mask: u32) {
        store(self.0 + 0x4a0, read::<u32>(self.0 + 0x4a0) | mask);
    }
    fn omit(self, mask: u32) {
        store(self.0 + 0x4a8, read::<u32>(self.0 + 0x4a8) | mask);
    }
    fn depth(self, t: u64) {
        store(self.0 + 0xa8, t);
    }
    fn clear(self, m: u32) {
        store(self.0 + 0x50, m);
    }
    fn settings(self, m: u64) {
        store(self.0 + 0xa0, m);
    }
    fn colors(self, handles: &[u64]) {
        assert!(handles.len() <= 8);
        store(self.0 + 0x58, handles.len() as u32);
        for (i, &h) in handles.iter().enumerate() {
            store(self.0 + 0x60 + 8 * i, h);
        }
    }
    fn alpha(self, value: f32) {
        store(self.0 + 0x5d0, 1u32);
        store(self.0 + 0x5d4, [0., 0., 0., value]);
    }
    fn slot(self, i: usize, (tag, texture, access): Slot) {
        assert!(i < 8);
        store(self.0 + 0x260 + 4 * i, tag);
        store(self.0 + 0x280 + 16 * i, texture.handle);
        store(self.0 + 0x288 + 16 * i, -1i32);
        store(self.0 + 0x500 + 4 * i, tag);
        store(self.0 + 0x540 + 8 * i, texture.index);
        store(self.0 + 0x544 + 8 * i, access);
    }
}

#[repr(C)]
struct Mode {
    tag: u32,
    reserved: u32,
    len: u32,
    capacity: u32,
    text: [u8; 128],
}

struct Draw<'a> {
    host: &'static Host,
    view: P,
    vp: Viewport,
    env: &'a Environment,
    light: &'a mut Lighting,
    callbacks: &'a mut Dispatches,
    progress: Arc<AtomicUsize>,
}

pub(super) fn texture(host: &Host, view: P, handle: u64) -> Result<P> {
    let mut p = 0usize;
    let addr = out(&mut p);
    ensure!(
        scene_call!(host,view,"view",45,P,P=>addr,u64=>handle) == addr && p != 0,
        "Missing texture"
    );
    Ok(p)
}

fn available(base: P, n: usize) -> Result<usize> {
    (0..n)
        .find(|j| read::<u32>(base + 4 * j) == 0)
        .context("No free shader attribute")
}
fn columns(cam: &Camera, offset: usize) -> [f32; 16] {
    std::array::from_fn(|i| {
        let start = offset + 4 * ((i % 4) * 4 + i / 4);
        f32::from_le_bytes(cam.0[start..start + 4].try_into().unwrap())
    })
}

macro_rules! view {
    ($me:expr,$n:expr,$r:ty $(,$t:ty=>$a:expr)* $(,)?)=>{
        scene_call!($me.host,$me.view,"view",$n,$r $(,$t=>$a)*)
    }
}

impl Draw<'_> {
    fn attrs(&self) -> Result<P> {
        let target = view!(self, 53, P);
        ensure!(target != 0, "Missing view attributes");
        Ok(target)
    }
    fn layer(&self, vp: Viewport, title: &CStr, name: &str) -> Result<Layer> {
        ensure!(name.len() < 128, "Mode name too long");
        let mut mode = Mode {
            tag: if name.is_empty() { 0 } else { token(name) },
            reserved: 0,
            len: name.len() as u32,
            capacity: 0xc0000080,
            text: [0; 128],
        };
        mode.text[..name.len()].copy_from_slice(name.as_bytes());
        Layer::new(view!(self,1,P,S=>title.as_ptr(),P=>at(&vp),P=>at(&mode)))
    }
    fn target(&self, vp: Viewport, name: &CStr, fmt: I) -> Result<u64> {
        let desc = [vp.width, vp.height, fmt, 0, 13];
        let h = view!(self,88,u64,S=>name.as_ptr(),P=>at(&desc),I=>0);
        ensure!(h != NO_TARGET, "No render target");
        let mut info = [0i32; 5];
        view!(self,42,(),u64=>h,P=>out(&mut info));
        ensure!(info[..4] == desc[..4], "Unexpected target settings");
        Ok(h)
    }
    fn release(&self, handle: u64) -> Result<()> {
        view!(self,44,(),u64=>handle);
        Ok(())
    }
    fn binding(&self, h: u64) -> Result<Binding> {
        let handle = texture(self.host, self.view, h)?;
        let mut index = -1i32;
        ensure!(
            view!(self,94,B,P=>handle,P=>out(&mut index),P=>0) && index >= 0,
            "No texture slot"
        );
        Ok(Binding { handle, index })
    }
    fn controls(&mut self, depth: u64) -> Result<()> {
        let buf = view_constants(self.env.fog.as_ref(), self.env.levels)?;
        let cb = self.light.constant(&buf)?;
        let p = self.attrs()? + 0x230;
        let i = available(p, 4)?;
        store(p + 16 + 16 * i, cb);
        store(p + 24 + 16 * i, 0u64);
        store(p + 4 * i, token("PerViewConstantBufferCitadel_t"));
        let p = self.attrs()? + 0x180;
        for (name, k) in [
            ("SSAO", 0),
            ("g_tDecalShadows", 0),
            ("g_tDamageFlashGradients", 2),
            ("BlueNoise", 21),
            ("FogVolume", 3),
            ("CubeMapFogTexture", 7),
            ("BRDFLookup", 0),
            ("SceneDepth", 0),
        ] {
            let item = if name == "SceneDepth" {
                texture(self.host, self.view, depth)?
            } else if let Some(&v) = self.env.bindings.get(name) {
                v
            } else {
                signal(self.host, k)?
            };
            let i = available(p, 8)?;
            store(p + 32 + 16 * i, item);
            store(p + 40 + 16 * i, [-1i32, 0]);
            store(p + i * 4, token(name));
        }
        Ok(())
    }
    fn depth(&self, depth: u64, name: &CStr, exclude: u64) -> Result<()> {
        let pre = self.layer(self.vp, name, "Depth")?;
        ensure!(
            matches!(read::<u64>(pre.0 + 0xa8), 0 | NO_TARGET) && int(pre.0 + 0x58) == 0,
            "Unexpected depth layer"
        );
        pre.flags(0x80004);
        pre.clear(0x300);
        pre.depth(depth);
        pre.include(1);
        pre.exclude(exclude);
        pre.omit(LEGACY_BLACK);
        Ok(())
    }
    fn surface(&self, depth: u64, name: &CStr, handles: &[u64], exclude: u64) -> Result<()> {
        let deferred = |title: &CStr| -> Result<Layer> {
            let result = self.layer(self.vp, title, "Deferred")?;
            result.depth(depth);
            result.colors(handles);
            result.settings(0x100);
            Ok(result)
        };
        let render = deferred(name)?;
        render.flags(0x401000);
        render.clear((1 << handles.len()) - 1);
        render.include(1);
        render.omit(LEGACY_BLACK);
        render.exclude(0x100 | exclude);
        let overlay = deferred(c"Static World Overlays")?;
        overlay.flags(0x400001);
        overlay.include(8);
        overlay.require(0x10);
        overlay.omit(4);
        scene_call!(self.host,overlay.0,"light",6,(),P=>overlay.0);
        Ok(())
    }
    fn snow(&self, mat: P, attachments: [u64; 4]) -> Result<(u64, u64)> {
        let ground = self.target(self.vp, c"SnowSceneDepth", 48)?;
        self.depth(ground, c"Ground depth", REPLAY_BODY)?;
        self.release(ground)?;
        let top = Viewport::new(SNOW_SIZE, SNOW_SIZE);
        let roof = self.target(top, c"SnowOcclusionDepth", 48)?;
        let occlusion = self.layer(top, c"Snow Occlusion Depth", "Depth")?;
        let overhead = Camera::snow()?;
        scene_call!(self.host,occlusion.0,"light",4,(),P=>at(&overhead));
        occlusion.include(0xd000000000);
        occlusion.require(0x20);
        occlusion.exclude(0x100 | REPLAY_OBJECT);
        occlusion.omit(LEGACY_BLACK | EXCLUDE_SNOW);
        occlusion.flags(0x4001000004);
        occlusion.bits(0xa0, 1);
        occlusion.depth(roof);
        occlusion.colors(&[]);
        store(occlusion.0 + 0x60, NO_TARGET);
        occlusion.clear(0x300);
        self.release(roof)?;
        let normals = self.target(self.vp, c"NormalsForSnow", 37)?;
        self.surface(ground, c"Normals for snow", &[normals], REPLAY_BODY)?;
        let mut desc = [0u8; 0x80];
        write(&mut desc, 0, 3u32);
        write(
            &mut desc,
            8,
            [attachments[0], attachments[1], attachments[2]],
        );
        write(&mut desc, 0x48, [0x100, NO_TARGET]);
        let s = Layer::new(
            view!(self,11,P,S=>c"Snow".as_ptr(),P=>at(&self.vp),P=>mat,P=>at(&desc),B=>true),
        )?;
        ensure!(
            int(s.0 + 0x58) == 3
                && read::<u64>(s.0 + 0xa8) == NO_TARGET
                && read::<[u64; 3]>(s.0 + 0x60) == attachments[..3],
            "Unexpected snow targets"
        );
        s.flags(0x804);
        s.slot(0, (token("SceneDepth"), self.binding(ground)?, 1));
        s.slot(1, (token("SnowOcclusionDepth"), self.binding(roof)?, 1));
        s.slot(
            3,
            (
                token("g_tGBufferFlagsAndNormals"),
                self.binding(normals)?,
                1,
            ),
        );
        store(s.0 + 0x268, token("SnowTrails"));
        store(s.0 + 0x2a0, signal(self.host, 2)?);
        store(s.0 + 0x2a8, -1i32);
        store(s.0 + 0x190, token("g_mWorldToSnowOcclusion"));
        store(s.0 + 0x1a0, columns(&overhead, 0x388));
        for (i, (name, v)) in [
            (
                "g_vSnowOcclusionParams",
                [8. / (SNOW_TOP - SNOW_BOTTOM), 24. / SNOW_WIDTH, 16., 0.],
            ),
            ("g_vSnowTrailParams", [2. / 9., 1. / 256., 1. / 2048., 6.]),
            ("g_vSnowTrailWindow", [0.; 4]),
            ("g_vSnowTrailTimeParams", [0., 0., 1., 6.]),
        ]
        .into_iter()
        .enumerate()
        {
            store(s.0 + 0xe0 + i * 4, token(name));
            store(s.0 + 0x100 + i * 16, v.map(|x| x as f32));
        }
        Ok((roof, ground))
    }

    fn projection(&self, angles: [f64; 2]) -> Result<()> {
        let base = self.attrs()?;
        let i = available(base, 8)?;
        ensure!(int(base + 0xb0) == 0, "Existing view matrix");
        let (w, h) = (self.vp.width as f64, self.vp.height as f64);
        let center = Camera::new([0.; 3], angles, self.vp, 4., 32768.)?;
        store(base + i * 4, token("PixelToProj"));
        store(
            base + 0x20 + i * 16,
            [2. / w, -2. / h, -1. + 1. / w, 1. - 1. / h].map(|x| x as f32),
        );
        store(base + 0xb0, token("HighPrecisionWorldFromProj"));
        store(base + 0xc0, columns(&center, 0x3c8));
        self.light.project(base, angles[1])
    }
    fn sky(&self, angles: [f64; 2], result: u64, depth: u64) -> Result<()> {
        let sky = self.layer(self.vp, c"Sky", "")?;
        let mut view = Camera::new([0.; 3], angles, self.vp, 1., 1000.)?;
        write(&mut view.0, 40, [-1f32; 2]);
        scene_call!(self.host,sky.0,"light",4,(),P=>at(&view));
        sky.flags(0x1804);
        sky.depth(depth);
        sky.colors(&[result]);
        sky.settings(1);
        store(sky.0 + 0x6dc, 0xe5fd3c88u32);
        store(sky.0 + 0x1f0, 0x7761a96eu32);
        store(sky.0 + 0x220, 0i32);
        sky.include(0x2000000000000000);
        Ok(())
    }
    fn compute(
        &mut self,
        depth: u64,
        fog: bool,
        settings: [u8; 0x3a0],
        slots: &[Slot],
    ) -> Result<()> {
        let (name, shader, option) = if fog {
            (c"Deferred Fogging", self.light.fog, token("D_CUBEMAP_FOG"))
        } else {
            (c"Deferred Lighting", self.light.shader, 0xce93a602)
        };
        let pass = Box::new(Pass {
            table: &CALLBACKS,
            host: self.host,
            view: self.view,
            layer: AtomicUsize::new(0),
            shader,
            viewport: self.vp,
            index: usize::from(fog),
            progress: Arc::clone(&self.progress),
            settings,
        });
        let ptr = at(&*pass);
        self.callbacks.passes.push(pass);
        let addr = view!(self,2,P,S=>name.as_ptr(),P=>at(&self.vp),P=>ptr,B=>false);
        let layer = Layer::new(addr)?;
        self.callbacks
            .passes
            .last()
            .unwrap()
            .layer
            .store(addr, Ordering::Release);
        layer.depth(depth);
        layer.flags(0x407804);
        layer.settings(1);
        layer.colors(&[]);
        for (i, &slot) in slots.iter().enumerate() {
            layer.slot(i, slot);
        }
        store(addr + 0x1f0, option);
        store(addr + 0x220, 1i32);
        Ok(())
    }
    fn mount(&mut self, depth: u64, channels: [u64; 4], angles: [f64; 2]) -> Result<u64> {
        let desc = [self.vp.width, self.vp.height, 15, 0, 0x40d];
        let h = view!(self,88,u64,S=>c"HDRColor".as_ptr(),P=>at(&desc),I=>0);
        ensure!(h != NO_TARGET, "No HDR surface");
        let clear = self.layer(self.vp, c"Clear color", "")?;
        clear.flags(0x400000);
        clear.colors(&[h]);
        clear.clear(0xff);
        clear.settings(1);
        clear.alpha(1.);
        self.projection(angles)?;
        let mut slots = vec![];
        for (tag, t) in [0x239415ff, 0xaca19749, 0x2ab0f340, 0x1b2ba732]
            .into_iter()
            .zip(channels)
        {
            slots.push((tag, self.binding(t)?, 1));
        }
        let color = self.binding(h)?;
        let source_depth = self.binding(depth)?;
        slots.push((token("GBufferLight"), color, 3));
        slots.push((token("SceneDepth"), source_depth, 1));
        let settings = lighting::settings(
            "D_BAKED_LIGHTING_FROM_LIGHTMAP",
            color.handle,
            &self.light.channels,
            Some(self.light.baked),
        );
        self.compute(depth, false, settings, &slots)?;
        self.sky(angles, h, depth)?;
        if self.env.fog.is_some() {
            let settings = lighting::settings(
                "D_CUBEMAP_FOG",
                color.handle,
                &[("CubeMapFogTexture", self.env.bindings["CubeMapFogTexture"])],
                None,
            );
            self.compute(depth, true, settings, &slots[4..])?;
        }
        let front = self.layer(self.vp, c"ActorDepth", "Forward")?;
        front.depth(depth);
        front.flags(0x401000);
        front.colors(&[]);
        store(front.0 + 0x60, 0u64);
        let render = self.layer(self.vp, c"Actors", "Forward")?;
        render.depth(depth);
        render.flags(0x404000);
        render.colors(&[h]);
        render.slot(0, (0xbb095f48, source_depth, 1));
        let direct = signal(self.host, 0)?;
        for layer in [front, render] {
            store(layer.0 + 0x480, 1u64 << 43);
            layer.exclude(0x100);
            layer.require(FORWARD_ONLY);
            store(layer.0 + 0x264, token("RefractFrontDepth"));
            store(layer.0 + 0x290, direct);
            store(layer.0 + 0x298, [-1i32, 0]);
        }
        render.settings(0x100);
        self.release(h)?;
        Ok(h)
    }

    fn backdrop(&self, name: &CStr, mode: &str, fmt: i32) -> Result<u64> {
        let t = self.target(self.vp, name, fmt)?;
        let layer = self.layer(self.vp, name, mode)?;
        layer.include(1);
        layer.exclude(0x100);
        store(layer.0 + 0x4a0, LEGACY_BLACK);
        layer.colors(&[t]);
        layer.flags(0x400000);
        layer.settings(1);
        layer.clear(1);
        layer.alpha(0.);
        self.release(t)?;
        Ok(t)
    }
    fn draw(&mut self, angles: [f64; 2], backdrop: bool) -> Result<Targets> {
        ensure!(
            core_call!(self.host, GPU, 169, B),
            "Requires 32-bit depth with stencil"
        );
        let base = self.target(self.vp, c"replayColor", 37)?;
        let depth = self.target(self.vp, c"replayDepth", 48)?;
        let channels = [
            base,
            self.target(self.vp, c"Surface1", 0)?,
            self.target(self.vp, c"Surface2", 0)?,
            self.target(self.vp, c"Surface3", 49)?,
        ];
        view!(self,21,(),S=>c"ReplayLab".as_ptr());
        let res = (|| {
            self.controls(depth)?;
            let light = self.layer(self.vp, c"ForwardLightSetup", "")?;
            light.flags(0x100004);
            light.bits(0x490, 0x1000);
            light.exclude(0x800000);
            scene_call!(self.host,light.0,"light",6,(),P=>light.0);
            self.depth(depth, c"DepthPrepass", 0)?;
            self.surface(depth, c"WorldSurface", &channels, 0)?;
            let snow = self
                .env
                .snow
                .map(|mat| self.snow(mat, channels))
                .transpose()?;
            let color = self.mount(depth, channels, angles)?;
            let backdrop = if lighting::black() && backdrop {
                Some((
                    self.backdrop(c"BackdropDepth", "Depth", 17)?,
                    self.backdrop(c"BackdropForward", "Forward", 15)?,
                ))
            } else {
                None
            };
            for t in channels {
                self.release(t)?;
            }
            Ok(Targets {
                color,
                depth,
                snow,
                backdrop,
                progress: Arc::clone(&self.progress),
                expected: 1 + usize::from(self.env.fog.is_some()),
            })
        })();
        view!(self, 22, ());
        res
    }
}
impl Dispatches {
    pub fn draw(
        &mut self,
        view: P,
        vp: Viewport,
        env: &Environment,
        light: &mut Lighting,
        angles: [f64; 2],
        backdrop: bool,
    ) -> Result<Targets> {
        Draw {
            host: super::super::host::instance(),
            view,
            vp,
            env,
            light,
            callbacks: self,
            progress: Arc::default(),
        }
        .draw(angles, backdrop)
    }
}
