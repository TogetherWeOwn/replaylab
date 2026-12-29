//! Apply local display choices only while the offline client has a replay open.
use super::{ffi::*, start::Runtime};
use anyhow::{Context, Result, ensure};
use std::ffi::CString;
use std::sync::atomic::Ordering;

pub(super) const GLOW: [&str; 2] = [
    "citadel_player_glow_disabled",
    "citadel_trooper_glow_disabled",
];

pub(super) struct Variables {
    tier: P,
    pub service: P,
}
pub(super) struct Setting {
    reference: [P; 2],
    set: P,
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Value {
    Bool(bool),
    Int(I),
    Float(f32),
}
impl Variables {
    pub fn new(rt: &Runtime) -> Result<Self> {
        let tier = rt.host.module("tier0")?.base;
        let service = ptr(tier + 0x3a1768);
        ensure!(
            service != 0 && ptr(service) == tier + 0x313208,
            "Unexpected variable service"
        );
        Ok(Self { tier, service })
    }
    pub fn lookup(&self, name: &str) -> Result<Option<Setting>> {
        let text = CString::new(name)?;
        let mut key = 0xffffffffu64;
        let buffer = out(&mut key);
        ensure!(
            method!(self.service,11,P,P=>buffer,S=>text.as_ptr(),I=>0) == buffer,
            "Variable lookup failed"
        );
        if key & 0xffff == 0xffff {
            return Ok(None);
        }
        let mut reference = [0usize; 2];
        call!(self.tier+0x20ebb0,P,P=>out(&mut reference),u64=>key,I=>-1);
        ensure!(
            reference[1] != 0 && cstring(ptr(reference[1]))? == name,
            "Unexpected variable"
        );
        Ok(Some(Setting {
            reference,
            set: self.tier + 0x210470,
        }))
    }
}
impl Setting {
    pub fn object(&self) -> P {
        self.reference[1]
    }
    pub fn read(&self) -> Result<Value> {
        let obj = self.reference[1];
        let value = obj + 0x58;
        Ok(match read::<i16>(obj + 0x28) {
            0 => Value::Bool(flag(value)),
            5 => Value::Int(int(value)),
            9 => Value::Float(float(value)),
            _ => anyhow::bail!("Unexpected variable type"),
        })
    }
    pub fn apply(&mut self, text: &str) -> Result<()> {
        let text = CString::new(text)?;
        call!(self.set,(),P=>out(&mut self.reference),I=>0,S=>text.as_ptr());
        Ok(())
    }
    fn restore_timing(&mut self, old: f32, expected: f32) -> Result<()> {
        let current = self.read()?;
        if current != Value::Float(old) {
            self.apply(&old.to_string())?;
            ensure!(
                self.read()? == Value::Float(old),
                "Replay setting not restored"
            );
        }
        ensure!(current == Value::Float(expected), "Replay timing changed");
        Ok(())
    }
}
pub(super) struct Display(Vec<(Setting, bool)>);
impl Display {
    fn disable(rt: &Runtime) -> Result<Self> {
        let variables = Variables::new(rt)?;
        let mut settings = Self(vec![]);
        for name in GLOW {
            let item = variables
                .lookup(name)?
                .context("Missing spectator display switch")?;
            let Value::Bool(old) = item.read()? else {
                anyhow::bail!("Expected a replay display switch")
            };
            settings.0.push((item, old));
            if !old {
                settings.0.last_mut().unwrap().0.apply("1")?;
            }
        }
        settings.check()?;
        Ok(settings)
    }
    pub fn check(&self) -> Result<()> {
        for (setting, _) in &self.0 {
            ensure!(
                setting.read()? == Value::Bool(true),
                "Spectator glow changed"
            );
        }
        Ok(())
    }
    fn restore(&mut self) -> Result<()> {
        while let Some((mut item, old)) = self.0.pop() {
            if !old {
                item.apply("0")?;
                ensure!(
                    item.read()? == Value::Bool(false),
                    "Could not restore spectator glow"
                );
            }
        }
        Ok(())
    }
    pub fn with<T>(
        rt: &Runtime,
        no_glow: bool,
        action: impl FnOnce(Option<&Display>) -> Result<T>,
    ) -> Result<T> {
        if !no_glow {
            return action(None);
        }
        let mut settings = Self::disable(rt)?;
        let value = action(Some(&settings));
        let check = settings.check();
        settings.restore()?;
        check?;
        value
    }
}
impl Drop for Display {
    fn drop(&mut self) {
        let _ = self.restore();
    }
}

pub(super) struct ReplayTiming(Vec<(Setting, f32, f32)>);

impl ReplayTiming {
    pub(super) const PROFILE: (u64, u32) = (27678042, 6965);

    pub fn from_game(rt: &Runtime) -> Result<Self> {
        let host = rt.host;
        ensure!(
            (host.files.build, host.files.version) == Self::PROFILE,
            "Unverified replay clock"
        );
        let kv = host.config.load(Ordering::Acquire);
        ensure!(kv != 0, "Missing game configuration");
        let number = host
            .module("tier0")?
            .symbol(c"?GetInt@KeyValues@@QEBAHPEBDH@Z")?;
        let variables = Variables::new(rt)?;
        let mut settings = Self(Vec::new());
        for (name, expected) in [("cl_updaterate", 128), ("cl_interp_ratio", 0)] {
            let path = CString::new(format!("ConVars/{name}"))?;
            let value = call!(number,I,P=>kv,S=>path.as_ptr(),I=>-1);
            ensure!(value == expected, "Unexpected game setting for {name}");
            let setting = variables.lookup(name)?.context("Missing replay setting")?;
            let Value::Float(old) = setting.read()? else {
                anyhow::bail!("Unexpected type for {name}");
            };
            ensure!(old.is_finite(), "Invalid {name}");
            settings.0.push((setting, old, value as f32));
            let item = &mut settings.0.last_mut().unwrap().0;
            if old != value as f32 {
                item.apply(&value.to_string())?;
            }
            ensure!(
                item.read()? == Value::Float(value as f32),
                "Cannot set {name}"
            );
        }
        Ok(settings)
    }

    pub fn restore(&mut self) -> Result<()> {
        let mut result = Ok(());
        while let Some((mut item, old, expected)) = self.0.pop() {
            result = result.and(item.restore_timing(old, expected));
        }
        result
    }
}

impl Drop for ReplayTiming {
    fn drop(&mut self) {
        let _ = self.restore();
    }
}

#[test]
fn timing_mismatch_still_restores_the_first_variable() {
    unsafe extern "system" fn apply(reference: P, _: I, text: S) {
        let setting = ptr(reference + size_of::<P>());
        if cstring(text as P).as_deref().ok() == Some("64") {
            unsafe { ((setting + 0x58) as *mut f32).write_unaligned(64.) };
        }
    }
    let variable = |data: &mut [u32; 24], initial: f32| {
        data[0x28 / 4] = 9;
        data[0x58 / 4] = initial.to_bits();
        Setting {
            reference: [0, out(data)],
            set: apply as *const () as P,
        }
    };
    for explicit in [false, true] {
        let (mut rate, mut ratio) = ([0; 24], [0; 24]);
        let mut settings = ReplayTiming(vec![
            (variable(&mut rate, 128.), 64., 128.),
            (variable(&mut ratio, 2.), 2., 0.),
        ]);
        if explicit {
            assert_eq!(
                settings.restore().unwrap_err().to_string(),
                "Replay timing changed"
            );
            assert_eq!(f32::from_bits(rate[0x58 / 4]), 64.);
        }
        drop(settings);
        assert_eq!(f32::from_bits(rate[0x58 / 4]), 64.);
        assert_eq!(f32::from_bits(ratio[0x58 / 4]), 2.);
    }
}
