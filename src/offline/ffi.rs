//! Windows x64 bindings for the isolated replay worker's own verified libraries.
//! Host and renderer objects live until the worker quits. Never unpack pointers from files.
use super::files::{Installed, module_path};
use crate::install::sha;
use anyhow::{Context, Result, ensure};
use std::ffi::{CStr, OsStr, c_char};
use std::os::windows::ffi::OsStrExt;
use std::path::PathBuf;
use windows_sys::Win32::System::LibraryLoader::*;

pub(super) type P = usize;
pub(super) type I = i32;
pub(super) type B = bool;
pub(super) type S = *const c_char;
pub(super) type Factory = unsafe extern "system" fn(S, *mut i32) -> P;
pub(super) fn ptr(address: P) -> P {
    read(address)
}
pub(super) fn int(address: P) -> I {
    read(address)
}
pub(super) fn byte(address: P) -> u8 {
    read(address)
}
pub(super) fn flag(address: P) -> bool {
    byte(address) != 0
}
pub(super) fn float(address: P) -> f32 {
    read(address)
}
pub(super) fn read<T: Copy>(address: P) -> T {
    assert!(address >= 0x10000, "Missing local client data");
    unsafe { (address as *const T).read_unaligned() }
}
pub(super) fn at<T>(v: &T) -> P {
    std::ptr::from_ref(v) as usize
}
pub(super) fn out<T>(v: &mut T) -> P {
    std::ptr::from_mut(v) as usize
}
pub(super) fn write<T: Copy>(v: &mut [u8], offset: usize, data: T) {
    let target = &mut v[offset..offset + std::mem::size_of::<T>()];
    unsafe { (target.as_mut_ptr() as *mut T).write_unaligned(data) }
}
pub(super) fn copy<const N: usize>(address: P) -> [u8; N] {
    read(address)
}
pub(super) fn cstring(address: P) -> Result<String> {
    ensure!(address >= 0x10000, "Missing client string");
    let bytes = unsafe { CStr::from_ptr(address as S) };
    Ok(bytes.to_str()?.to_owned())
}
pub(super) fn wide(s: impl AsRef<OsStr>) -> Vec<u16> {
    s.as_ref().encode_wide().chain([0]).collect()
}
pub(super) fn slot(obj: P, method: usize) -> P {
    ptr(ptr(obj) + 8 * method)
}

macro_rules! call {
    ($f:expr,$result:ty $(,$t:ty=>$value:expr)* $(,)?)=>{
        {
            let code:usize=$f;
            assert!(code>=0x10000,"Missing offline client function");
            let invoke=unsafe{std::mem::transmute::<usize,unsafe extern "system" fn($($t),*)->$result>(code)};
            unsafe{invoke($($value),*)}
        }
    };
}
macro_rules! method {
    ($obj:expr, $id:expr, $result:ty $(,$t:ty=>$arg:expr)* $(,)?)=>{{
        let receiver:usize=$obj;
        let f=$crate::offline::ffi::slot(receiver,$id);
        call!(f,$result,usize=>receiver $(,$t=>$arg)*)
    }}
}
macro_rules! core_call {
    ($host:expr,$key:expr,$n:expr,$r:ty $(,$t:ty=>$arg:expr)* $(,)?)=>{{
        let (receiver,code)=$host.checked($key,$n)?;
        call!(code,$r,usize=>receiver $(,$t=>$arg)*)
    }}
}

#[derive(Clone, Copy)]
pub(super) struct Module {
    pub base: P,
    pub len: usize,
}
impl Module {
    pub fn from_handle(base: P) -> Result<Self> {
        ensure!(base != 0, "Missing client component");
        let header = read::<u32>(base + 60) as usize;
        ensure!(
            header < 0x100000 && read::<u32>(base + header) == 0x4550,
            "Unexpected module header"
        );
        let len = read::<u32>(base + header + 80) as usize;
        ensure!(
            len > header + 80 && base.checked_add(len).is_some(),
            "Invalid library size"
        );
        Ok(Self { base, len })
    }
    pub fn has(&self, addr: P) -> bool {
        (self.base..self.base + self.len).contains(&addr)
    }
    pub fn get(&self, export: &CStr) -> Option<P> {
        unsafe { GetProcAddress(self.base as _, export.as_ptr().cast()) }.map(|f| f as P)
    }
    pub fn symbol(&self, export: &CStr) -> Result<P> {
        self.get(export)
            .with_context(|| format!("Missing client export {}", export.to_string_lossy()))
    }
    pub fn filename(&self) -> Result<PathBuf> {
        let mut buf = vec![0u16; 32768];
        let n = unsafe { GetModuleFileNameW(self.base as _, buf.as_mut_ptr(), buf.len() as u32) }
            as usize;
        ensure!(n > 0 && n < buf.len(), "Missing module filename");
        Ok(PathBuf::from(String::from_utf16(&buf[..n])?))
    }
    pub fn registered(name: &str) -> Result<Option<Self>> {
        let base = unsafe { GetModuleHandleW(wide(format!("{name}.dll")).as_ptr()) } as P;
        if base == 0 {
            Ok(None)
        } else {
            Self::from_handle(base).map(Some)
        }
    }
    pub fn open(files: &Installed, name: &str) -> Result<Self> {
        let wanted = files
            .hashes
            .get(name)
            .context("Not a verified client component")?;
        let path = module_path(&files.game, name);
        ensure!(sha(&path)? == *wanted, "Installed component {name} changed");
        let mode = LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_DEFAULT_DIRS;
        let base = unsafe { LoadLibraryExW(wide(&path).as_ptr(), std::ptr::null_mut(), mode) } as P;
        ensure!(
            base != 0,
            "Cannot load {name}: {}",
            std::io::Error::last_os_error()
        );
        let this = Self::from_handle(base)?;
        ensure!(
            this.filename()?.canonicalize()? == path.canonicalize()?,
            "Different installed copy of {name}"
        );
        Ok(this)
    }
}

pub(super) fn prepare(files: &Installed) -> Result<()> {
    let dir = wide(files.game.join("bin/win64"));
    unsafe {
        windows_sys::Win32::System::Diagnostics::Debug::SetErrorMode(0x8003);
        ensure!(
            !AddDllDirectory(dir.as_ptr()).is_null(),
            "Cannot open verified client components"
        );
    }
    Ok(())
}
