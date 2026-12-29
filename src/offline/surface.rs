//! Own one hidden client render target and read only its swap chain.
use super::{
    ffi::*,
    host::{GPU, Host},
};
use anyhow::{Result, ensure};
use windows_sys::Win32::UI::WindowsAndMessaging::IsWindowVisible;

pub(super) fn protect_device(gpu: P) -> Result<P> {
    let device = ptr(gpu + 0x1f1 * 8);
    ensure!(
        device != 0 && method!(device, 39, I) == 0 && method!(device, 38, I) & 1 == 0,
        "D3D11 device is unavailable or single-threaded"
    );
    let mut context: P = 0;
    method!(device,40,(),P=>out(&mut context));
    ensure!(context != 0, "Missing graphics context");
    let iid = [
        0x00, 0x4e, 0x7e, 0x9b, 0x2c, 0x34, 0x06, 0x41, 0xa1, 0x9f, 0x4f, 0x27, 0x04, 0xf6, 0x89,
        0xf0u8,
    ];
    let mut mt: P = 0;
    let hr = method!(context,0,I,P=>at(&iid),P=>out(&mut mt));
    method!(context, 2, I);
    ensure!(hr == 0 && mt != 0, "No ID3D11Multithread support");
    if method!(mt, 6, I) == 0 {
        method!(mt,5,I,I=>1);
    }
    let enabled = method!(mt, 6, I) != 0;
    method!(mt, 2, I);
    ensure!(
        enabled && method!(device, 39, I) == 0,
        "Graphics thread protection failed"
    );
    Ok(device)
}

pub(super) fn shown(hwnd: P) -> bool {
    unsafe { IsWindowVisible(hwnd as _) != 0 }
}
pub(super) struct Surface {
    pub window: P,
    pub hwnd: P,
    pub width: usize,
    pub height: usize,
    pub chain: P,
    owner: P,
    gpu: P,
    dx: P,
    pub desc: Box<[u32; 10]>,
    registration: [u8; 40],
}

impl Surface {
    pub fn new(host: &Host, width: usize) -> Result<Self> {
        ensure!(matches!(width, 640 | 1280), "Unsupported width");
        let height = width * 9 / 16;
        let sdl = host.module("SDL3")?;
        let tier = host.module("tier0")?;
        let base = host.module("engine2")?.base;
        let mgr = host.get("EngineServiceMgr001")?;
        let gpu = host.get(GPU)?;
        let dx = host.module("rendersystemdx11")?.base;
        ensure!(ptr(gpu) == dx + 0x3f6278, "Unsupported render device");
        let mask = 0x80000008u64;
        ensure!(
            call!(sdl.symbol(c"SDL_InitSubSystem")?,B,u32=>0x20),
            "SDL video initialization failed"
        );
        let window = call!(sdl.symbol(c"SDL_CreateWindow")?,P,S=>c"ReplayLab offscreen".as_ptr(),I=>width as I,I=>height as I,u64=>mask);
        ensure!(
            window != 0 && call!(sdl.symbol(c"SDL_GetWindowFlags")?,u64,P=>window) & mask == mask,
            "Missing offscreen context"
        );
        let hwnd = call!(tier.symbol(c"Plat_WindowToOsSpecificHandle")?,P,P=>window);
        ensure!(hwnd != 0 && !shown(hwnd), "Expected a hidden target");
        let mut desc = Box::new([1, 1, width as u32, height as u32, 0, 0, 1, 0, 2, 0]);
        let chain = method!(gpu,1,P,P=>window,P=>0,P=>out(&mut *desc),S=>c"ReplayLab".as_ptr());
        ensure!(
            chain != 0 && method!(gpu,6,P,P=>chain) == window && method!(gpu,5,P,P=>chain) == hwnd,
            "Unexpected swap chain"
        );
        let (mut w, mut h) = (0i32, 0i32);
        method!(gpu,8,(),P=>chain,P=>out(&mut w),P=>out(&mut h));
        ensure!(
            w == width as I && h == height as I && !shown(hwnd),
            "Offscreen size changed"
        );
        let owner = base + 0x8b8350;
        ensure!(
            copy::<40>(owner) == [0; 40] && method!(mgr, 18, P) == 0 && method!(mgr, 19, P) == 0,
            "Existing output in the worker"
        );
        unsafe {
            (owner as *mut P).write(window);
            ((owner + 8) as *mut P).write(chain);
        }
        call!(tier.symbol(c"Plat_GetWindowClientSize")?,(),P=>window,P=>owner+24,P=>owner+28);
        method!(mgr,24,(),P=>owner+32,P=>owner+36);
        let registration = copy(owner);
        ensure!(
            method!(mgr, 18, P) == window
                && method!(mgr, 19, P) == chain
                && read::<[I; 4]>(owner + 24) == [w, h, w, h],
            "Unexpected output registration"
        );
        Ok(Self {
            window,
            hwnd,
            width,
            height,
            chain,
            owner,
            gpu,
            dx,
            desc,
            registration,
        })
    }
    pub fn finish(&self, host: &Host) -> Result<()> {
        let sdl = host.module("SDL3")?;
        ensure!(
            copy::<40>(self.owner) == self.registration,
            "Engine output changed ownership"
        );
        unsafe {
            (self.owner as *mut u8).write_bytes(0, 40);
        }
        method!(self.gpu,2,(),P=>self.chain);
        ensure!(
            method!(self.gpu,6,P,P=>self.chain) == 0 && !shown(self.hwnd),
            "Unexpected live surface"
        );
        call!(sdl.symbol(c"SDL_DestroyWindow")?,(),P=>self.window);
        call!(sdl.symbol(c"SDL_QuitSubSystem")?,(),u32=>0x20);
        Ok(())
    }
    fn swap(&self) -> Result<P> {
        ensure!(
            self.chain != 0
                && self.chain <= int(self.gpu + 0x6d0).max(0) as usize
                && !shown(self.hwnd),
            "Missing offscreen swap chain"
        );
        let swap = ptr(ptr(self.gpu + 0x6d8) + (self.chain - 1) * 16);
        ensure!(
            ptr(swap) == self.dx + 0x3f5fa8
                && ptr(swap + 8) == self.window
                && ptr(swap + 16) == self.hwnd,
            "Unexpected swap chain owner"
        );
        Ok(swap)
    }
    pub fn rgba(&self) -> Result<Vec<u8>> {
        let tex = ptr(self.swap()? + 0x40);
        ensure!(tex != 0 && ptr(tex) != 0, "Missing render texture");
        let rect = [0, 0, self.width as I, self.height as I];
        let pitch = 4 * self.width;
        let mut rgba = vec![0x6d; pitch * self.height];
        ensure!(
            method!(self.gpu,74,B,P=>tex,P=>at(&rect),I=>0,I=>0,P=>at(&rect),P=>rgba.as_mut_ptr() as P,I=>0,I=>pitch as I),
            "Backbuffer read failed"
        );
        let tex2d = ptr(self.swap()? + 0x188);
        let mut desc = [0i32; 16];
        method!(tex2d,10,(),P=>out(&mut desc));
        ensure!(desc[..2] == rect[2..], "Render size changed");
        Ok(rgba)
    }
}
const DEPTH_FORMAT: I = 42;
impl Surface {
    fn scratch(&self, scene: P) -> Result<(P, usize)> {
        ensure!(
            read::<u32>(scene + 0x2b88)
                == unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() },
            "Depth read without the scene lock"
        );
        let count = int(scene + 0xb48);
        let base = ptr(scene + 0xb50);
        ensure!(
            (1..=256).contains(&count) && base != 0,
            "No active scratch targets"
        );
        Ok((base, count as usize))
    }
    pub fn target_descriptions(&self, scene: P) -> Result<Vec<([I; 3], [I; 4], u32)>> {
        let (base, count) = self.scratch(scene)?;
        Ok((0..count)
            .map(|i| {
                let target = base + i * 0x48;
                (
                    read::<[I; 3]>(target + 0x18),
                    read::<[I; 4]>(target + 0x28),
                    read::<u32>(target + 0x40),
                )
            })
            .collect())
    }
    fn scene_attachment(&self, scene: P) -> Result<P> {
        let (base, count) = self.scratch(scene)?;
        let mut matched = None;
        for i in 0..count {
            let target = base + i * 0x48;
            if read::<[I; 3]>(target + 0x18) == [DEPTH_FORMAT, 0, 13]
                && read::<[I; 4]>(target + 0x28) == [self.width as I, self.height as I, 3, 4]
                && int(target + 0x40) == 0x42a7ed89
            {
                ensure!(
                    matched.replace(ptr(target + 0x38)).is_none(),
                    "Multiple scene depth attachments"
                );
            }
        }
        let binding = matched.unwrap_or(0);
        ensure!(binding != 0, "Missing scene depth attachment");
        Ok(binding)
    }
    fn scene_texture(&self, binding: P) -> Result<P> {
        let manager = ptr(self.dx + 0x4993d8);
        let obj = ptr(binding);
        ensure!(
            obj != 0 && manager != 0 && int(binding + 0x20) > 0,
            "Unbound scene depth"
        );
        let key = read::<u32>(obj + 8);
        let (group, index) = ((key / 256) as usize, (key % 256) as usize);
        let count = int(manager + 0x598);
        ensure!(
            (1..=128).contains(&count) && group < count as usize,
            "Unknown depth handle"
        );
        let page = ptr(manager + 0x198 + group * 8);
        ensure!(
            page != 0
                && ptr(page + index * 8) == obj
                && ptr(page + 0x10e00 + index * 8) == binding
                && int(page + 0x10a00 + index * 4) == int(self.dx + 0x494dd8),
            "Changed depth handle"
        );
        let spec = page + 0x800 + index * 0x78;
        ensure!(
            read::<[u16; 4]>(spec) == [self.width as u16, self.height as u16, 1, 1]
                && read::<[I; 3]>(spec + 8) == [0, DEPTH_FORMAT, 13],
            "Depth surface mismatch"
        );
        let tex = ptr(page + 0xf800 + index * 8);
        ensure!(tex != 0 && ptr(tex) != 0, "Absent depth texture");
        Ok(tex)
    }
    pub(super) fn depth_handle(&self, host: &Host) -> Result<P> {
        self.scene_texture(self.scene_attachment(host.get("SceneSystem_002")?)?)
    }
    pub fn depth(&self, host: &Host) -> Result<Vec<u8>> {
        let scene = host.get("SceneSystem_002")?;
        let (w, h) = (self.width as I, self.height as I);
        ensure!(
            slot(self.gpu, 74) == self.dx + 0x3fa20 && matches!(w, 640 | 1280) && h * 16 == w * 9,
            "Invalid depth readback context"
        );
        let binding = self.scene_attachment(scene)?;
        let texture = self.scene_texture(binding)?;
        let color = ptr(self.swap()? + 0x188);
        ensure!(
            color != 0
                && ptr(color) != 0
                && [7, 10]
                    .into_iter()
                    .all(|i| slot(texture, i) == slot(color, i)),
            "Texture interface mismatch"
        );
        let mut kind = 0i32;
        method!(texture,7,(),P=>out(&mut kind));
        ensure!(kind == 3, "Expected a 2D texture");
        let mut desc = [0i32; 16];
        method!(texture,10,(),P=>out(&mut desc));
        ensure!(
            desc[..11] == [w, h, 1, 1, 44, 1, 0, 0, 72, 0, 0],
            "Unexpected depth texture"
        );
        let rect = [0, 0, w, h];
        let pitch = w * 4;
        let size = pitch as usize * self.height;
        let mut data = vec![0xd3u8; size + 32];
        let ok = method!(self.gpu,74,B,P=>binding,P=>at(&rect),I=>0,I=>0,P=>at(&rect),P=>data.as_mut_ptr() as P,I=>DEPTH_FORMAT,I=>pitch);
        ensure!(
            ok && data[size..] == [0xd3; 32]
                && self.scene_attachment(scene)? == binding
                && self.scene_texture(binding)? == texture,
            "Depth readback failed"
        );
        data.truncate(size);
        ensure!(
            data.iter().any(|&v| v != 0xd3) && data.iter().step_by(4).any(|&v| v != 0),
            "Empty scene depth"
        );
        Ok(data)
    }
}
