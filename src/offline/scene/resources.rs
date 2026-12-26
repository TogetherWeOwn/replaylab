use super::super::{
    ffi::*,
    host::{GPU, Host, RS, SCENE},
};
use anyhow::{Context, Result, ensure};
use std::collections::BTreeSet;
use std::ffi::CString;
use std::time::{Duration, Instant};

pub(super) struct Resources {
    pub host: &'static Host,
    groups: Vec<P>,
}
impl Resources {
    pub fn new(host: &'static Host) -> Self {
        Self {
            host,
            groups: Vec::new(),
        }
    }

    fn ready(&mut self, h: P) -> Result<()> {
        ensure!(h != 0, "No resource group");
        self.groups.push(h);
        core_call!(self.host,RS,27,(),P=>h);
        ensure!(core_call!(self.host,RS,24,B,P=>h), "Resource group pending");
        Ok(())
    }

    pub fn startup(&mut self) -> Result<()> {
        for group in [c"GameStartup", c"GpuLightBinnerManifest"] {
            let h = core_call!(self.host,RS,20,P,S=>group.as_ptr(),u8=>1,S=>c"ReplayLab startup".as_ptr(),u8=>255);
            self.ready(h)?;
        }
        let bind = ptr(self.host.get(SCENE)? + 0x2f08);
        ensure!(bind != 0 && ptr(bind) != 0, "Skin material absent");
        Ok(())
    }

    fn check(&self, binding: P, kind: &str, resident: bool) -> Result<String> {
        let kind_id = u64::from(u32::from_le_bytes(kind.as_bytes().try_into()?));
        ensure!(
            binding != 0 && core_call!(self.host,RS,36,u64,P=>binding) == kind_id,
            "Unexpected resource type"
        );
        let status = core_call!(self.host,RS,49,I,P=>binding);
        ensure!(
            ptr(binding) != 0 && (status == 3 || (!resident && status == 2)),
            "Resource not ready"
        );
        cstring(ptr(ptr(binding + 8)))
    }

    pub fn open(&mut self, file: &str) -> Result<P> {
        let (_, kind) = file.rsplit_once('.').context("Missing resource suffix")?;
        ensure!(
            matches!(kind, "vtex" | "vmat" | "vmdl")
                && !file.contains("..")
                && !file.contains([':', '\\'])
                && ["models/", "materials/", "textures/", "maps/"]
                    .iter()
                    .any(|prefix| file.starts_with(prefix)),
            "Invalid resource path"
        );
        let name = CString::new(file)?;
        let h = core_call!(self.host,RS,19,P,S=>name.as_ptr(),u8=>0,S=>c"ReplayLab".as_ptr(),u8=>0);
        self.ready(h)?;
        ensure!(int(h + 0x10) == 1, "Manifest has no root");
        let b = ptr(ptr(h + 0x18));
        ensure!(
            self.check(b, kind, false)? == file,
            "Missing resource {file}"
        );
        if kind == "vtex" {
            ensure!(core_call!(self.host,GPU,90,P,P=>b) != 0, "No texture info");
        }
        Ok(b)
    }

    pub fn textures(&mut self, files: &BTreeSet<String>) -> Result<()> {
        ensure!(
            !files.is_empty() && files.iter().all(|p| p.is_ascii() && p.ends_with(".vtex_c")),
            "Invalid texture list"
        );
        let names = files
            .iter()
            .map(|n| CString::new(&n[..n.len() - 2]))
            .collect::<Result<Vec<_>, _>>()?;
        let entries = names.iter().map(|n| n.as_ptr()).collect::<Vec<_>>();
        let mut desc = [0u8; 0x38];
        write(&mut desc, 0, I::try_from(entries.len())?);
        write(&mut desc, 8, entries.as_ptr() as P);
        write(&mut desc, 24, c"ReplayLab textures".as_ptr());
        let h = core_call!(self.host,RS,22,P,P=>at(&desc));
        self.ready(h)?;
        let root = ptr(h + 0x18);
        ensure!(
            root != 0 && int(h + 0x10) as usize == entries.len(),
            "Texture count"
        );
        let mut handles = Vec::with_capacity(entries.len());
        let mut expected = files.clone();
        for i in 0..entries.len() {
            let b = ptr(root + i * 8);
            let name = self.check(b, "vtex", true)?;
            ensure!(
                expected.remove(&format!("{name}_c")),
                "Unexpected resource {name}"
            );
            handles.push(b);
        }
        wait_resident(self.host, handles)
    }

    pub fn close(&mut self) -> Result<()> {
        while let Some(h) = self.groups.pop() {
            core_call!(self.host,RS,25,(),P=>h);
        }
        Ok(())
    }
}
impl Drop for Resources {
    fn drop(&mut self) {
        let _ = self.close();
    }
}

pub(super) fn wait_resident(host: &Host, items: impl IntoIterator<Item = P>) -> Result<()> {
    let mut pending = Vec::new();
    for h in items {
        ensure!(h != 0, "Missing texture binding");
        if core_call!(host,GPU,88,u16,P=>h) & 1 == 0 {
            core_call!(host,GPU,85,(),P=>h,I=>2048);
        }
        pending.push(h);
    }
    let deadline = Instant::now() + Duration::from_secs(25);
    while !pending.is_empty() {
        ensure!(
            Instant::now() < deadline,
            "GPU texture streaming incomplete"
        );
        for _ in 0..10 {
            core_call!(host, RS, 14, ());
        }
        core_call!(host, GPU, 17, ());
        let mut i = 0;
        while i < pending.len() {
            if core_call!(host,GPU,88,u16,P=>pending[i]) & 1 != 0 {
                pending.swap_remove(i);
            } else {
                i += 1;
            }
        }
    }
    Ok(())
}
