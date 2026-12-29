//! Collect a bounded list of resource errors without exporting the client's log.
use super::{effect_report::EffectReport, ffi::*, start::Runtime};
use anyhow::{Context, Result, ensure};
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::CStr;
use std::sync::Mutex;

const CRITICAL: [&str; 21] = [
    "createtexture2d failed",
    "failed to allocate scratch",
    "failed to create texture",
    "failed to create rendertarget",
    "texture missing",
    "0 resolution",
    "zero sized",
    "invalid texture",
    "create texture failed",
    "invalid size",
    "device removed",
    "device hung",
    "device lost",
    "d3d error",
    "e_invalidarg",
    "invalid dimensions",
    "dxgi_error",
    "failed to create shader",
    "zero width",
    "on-demand compile shader",
    "draw failed",
];

#[derive(Default, Clone)]
pub(super) struct Messages {
    critical: BTreeSet<&'static str>,
    pub warnings: BTreeMap<String, usize>,
    pub missing: BTreeSet<String>,
    report: Option<EffectReport>,
}
fn component(s: &str) -> bool {
    s.bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}
fn extension<'a>(s: &'a str, suffix: &str) -> Option<&'a str> {
    s.split('.')
        .skip(1)
        .filter_map(|piece| piece.rsplit_once(suffix).map(|p| p.0))
        .find(|e| (2..=18).contains(&e.len()) && component(e))
}
impl Messages {
    fn record(&mut self, s: &str) {
        if let Some(report) = &mut self.report {
            report.record(s);
        }
        for code in CRITICAL {
            if s.contains(code) {
                self.critical.insert(code);
            }
        }
        if let Some(ext) = extension(s, "' is an unrecognized resource type") {
            *self
                .warnings
                .entry(format!("unrecognized_{ext}"))
                .or_default() += 1;
        }
        if s.contains("failed loading resource") {
            let ext = extension(s, "_c").unwrap_or("resource");
            *self.warnings.entry(format!("missing_{ext}")).or_default() += 1;
            if let Some((_, tail)) = s.split_once("failed loading resource \"")
                && let Some((name, _)) = tail.split_once('"')
                && let Some((path, kind)) = name.rsplit_once('.')
                && (1..=212).contains(&path.len())
                && !path.starts_with('/')
                && !path.contains("//")
                && path.split(['/', '-']).all(component)
                && component(kind)
                && kind.ends_with("_c")
                && self.missing.len() < 1024
            {
                self.missing.insert(name.to_owned());
            }
        }
    }
    fn check(&self) -> Result<()> {
        ensure!(
            self.critical.is_empty(),
            "Renderer errors: {:?}",
            self.critical
        );
        Ok(())
    }
}
#[repr(C)]
struct Log {
    vtable: P,
    methods: [P; 5],
    messages: Mutex<Messages>,
}
unsafe extern "system" fn record(this: *const Log, _context: P, msg: S) {
    if this.is_null() || msg.is_null() {
        return;
    }
    let log = unsafe { &*this };
    let text = unsafe { CStr::from_ptr(msg) }
        .to_string_lossy()
        .to_ascii_lowercase();
    if let Ok(mut messages) = log.messages.lock() {
        messages.record(&text);
    }
}
unsafe extern "system" fn unused(_: P) -> P {
    0
}

pub(super) struct Listener {
    log: Box<Log>,
    unregister: P,
}
impl Listener {
    pub fn effects(&self, rt: &Runtime) -> Result<EffectReport> {
        let files = &rt.host.files;
        ensure!(
            files.build == 27678042
                && files.version == 6965
                && files.hashes.get("particles").map(String::as_str)
                    == Some("028a5a15072e59d17b9699497e8a84bdd737029906609ef2572f2d914bffc859"),
            "Unexpected particle library"
        );
        let module = rt.host.module("particles")?;
        let list = module.base + 0xb4c90;
        ensure!(
            module.has(list)
                && module.has(list + 16)
                && copy::<17>(list)
                    == [
                        0x45, 0x33, 0xc0, 0x48, 0x8d, 0x0d, 0xa6, 0x74, 0x55, 0x00, 0x33, 0xd2,
                        0xe9, 0x7f, 0xf4, 0xff, 0xff
                    ],
            "Unexpected particle diagnostic"
        );
        let lock = || {
            self.log
                .messages
                .lock()
                .ok()
                .context("Unusable renderer diagnostics")
        };
        {
            let mut messages = lock()?;
            ensure!(messages.report.is_none(), "Repeated particle query");
            messages.report = Some(EffectReport::default());
        }
        call!(list, ());
        let report = lock()?.report.take().context("No particle report")?;
        ensure!(report.valid(), "Invalid particle report");
        Ok(report)
    }

    pub fn start(rt: &Runtime) -> Result<Self> {
        let module = rt.host.module("tier0")?;
        let register = module.symbol(c"LoggingSystem_RegisterLoggingListener")?;
        let unregister = module.symbol(c"LoggingSystem_UnregisterLoggingListener")?;
        let mut log = Box::new(Log {
            vtable: 0,
            methods: [unused as *const () as P; 5],
            messages: Mutex::default(),
        });
        log.methods[0] = record as *const () as P;
        log.vtable = at(&log.methods);
        call!(register,(),P=>at(&*log));
        Ok(Self { log, unregister })
    }
    pub fn check(&self) -> Result<()> {
        self.log
            .messages
            .lock()
            .ok()
            .context("Unusable renderer diagnostics")?
            .check()
    }
    pub fn snapshot(&self) -> Result<Messages> {
        let m = self
            .log
            .messages
            .lock()
            .ok()
            .context("Unusable renderer diagnostics")?;
        m.check()?;
        Ok(m.clone())
    }
}
impl Drop for Listener {
    fn drop(&mut self) {
        call!(self.unregister,(),P=>at(&*self.log));
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn report_only_safe_resource_names() {
        let mut m = Messages::default();
        for path in [
            "particles/seasonal/firework.vpcf_c",
            "x/../../file.vpcf_c",
            "/absolute.vpcf_c",
            "c:/file.vpcf_c",
        ] {
            m.record(&format!("failed loading resource \"{path}\""));
        }
        assert_eq!(
            m.missing.into_iter().collect::<Vec<_>>(),
            ["particles/seasonal/firework.vpcf_c"]
        );
        assert_eq!(m.warnings["missing_vpcf"], 4);
    }
    #[test]
    fn lost_or_incomplete_resources_abort() {
        for e in CRITICAL {
            let mut m = Messages::default();
            m.record(e);
            assert!(m.check().is_err());
        }
    }
}
