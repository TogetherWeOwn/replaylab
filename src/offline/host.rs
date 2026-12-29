//! Build the renderer in a disposable process. The application callbacks and all
//! engine factories have process lifetime, including on the renderer's own threads.
use super::{
    ffi::*,
    files::{self, Installed},
};
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::ffi::{CStr, CString};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{OnceLock, RwLock};

pub(super) const RS: &str = "ResourceSystem013";
pub(super) const SCENE: &str = "SceneSystem_002";
pub(super) const GPU: &str = "RenderDevice003";
const DEV: &str = "RenderDeviceMgr001";
pub(super) const FS: &str = "VFileSystem017";
pub(super) const PACKAGES: [&str; 5] = [
    "citadel/maps/dl_midtown.vpk",
    "citadel/pak01_dir.vpk",
    "citadel/shaders_pc_dir.vpk",
    "core/pak01_dir.vpk",
    "core/shaders_pc_dir.vpk",
];
static INSTANCE: OnceLock<Host> = OnceLock::new();
#[derive(Deserialize)]
struct Profile {
    systems: Vec<String>,
    layouts: BTreeMap<String, (String, Vec<usize>, Vec<String>)>,
}
struct Interface {
    name: String,
    object: P,
}
#[repr(C)]
struct Object<const N: usize> {
    vtable: P,
    methods: Box<[P; N]>,
}
impl<const N: usize> Object<N> {
    fn new(methods: [P; N]) -> Self {
        let methods = Box::new(methods);
        Self {
            vtable: methods.as_ptr() as P,
            methods,
        }
    }
}
pub(super) struct Host {
    pub files: Installed,
    profile: Profile,
    modules: RwLock<BTreeMap<String, Module>>,
    interfaces: RwLock<BTreeMap<String, Interface>>,
    connected: RwLock<Vec<String>>,
    started: RwLock<Vec<String>>,
    application: Object<63>,
    setup: Object<1>,
    pub config: AtomicUsize,
    pub product: OnceLock<CString>,
    pub addons: OnceLock<usize>,
    pub base_content: OnceLock<()>,
    pub adapter: OnceLock<(I, String)>,
}

pub(super) fn instance() -> &'static Host {
    INSTANCE.get().unwrap_or_else(|| std::process::exit(35))
}

unsafe extern "system" fn unsupported(_: P) -> P {
    std::process::exit(35)
}
unsafe extern "system" fn disabled(_: P) -> P {
    0
}
unsafe extern "system" fn enabled(_: P) -> P {
    1
}
unsafe extern "system" fn product(_: P) -> P {
    instance()
        .product
        .get()
        .map_or_else(|| std::process::exit(35), |s| s.as_ptr() as P)
}
unsafe extern "system" fn addons(_: P, _: P, _: I) -> I {
    if instance().addons.get().is_none() {
        std::process::exit(35)
    }
    0
}
unsafe extern "system" fn find_addon(owner: P, s: S) -> P {
    let cb = *instance()
        .addons
        .get()
        .unwrap_or_else(|| std::process::exit(35));
    call!(cb,P,P=>owner,S=>s)
}
unsafe extern "system" fn content(_: P) -> P {
    if instance().base_content.get().is_none() {
        std::process::exit(35)
    }
    0
}
unsafe extern "system" fn game_info(_: P) -> P {
    instance().config.load(Ordering::Acquire)
}
unsafe extern "system" fn obtain_loaded(_: P, module: S, interface: S, _: I) -> P {
    let (Ok(name), Ok(key)) = (cstring(module as P), cstring(interface as P)) else {
        return 0;
    };
    let root = name.strip_suffix(".dll").unwrap_or(&name);
    instance()
        .interfaces
        .read()
        .ok()
        .and_then(|v| v.get(&key).filter(|i| i.name == root).map(|i| i.object))
        .unwrap_or(0)
}
pub(super) unsafe extern "system" fn resolve(raw: S, rc: *mut I) -> P {
    let host = instance();
    let obj = match cstring(raw as P).as_deref() {
        Ok("VApplication001") => at(&host.application),
        Ok("VRenderDeviceSetupV001") => at(&host.setup),
        Ok(key) => host.get(key).unwrap_or(0),
        Err(_) => 0,
    };
    if !rc.is_null() {
        unsafe { *rc = I::from(obj == 0) }
    }
    obj
}
unsafe extern "system" fn create_device(_: P) -> bool {
    match instance().device() {
        Ok(()) => true,
        Err(e) => {
            eprintln!("Render setup failed: {e}");
            false
        }
    }
}

impl Host {
    pub fn application_modes(&self) -> [bool; 2] {
        let app = at(&self.application);
        [method!(app, 22, P) != 0, method!(app, 25, P) != 0]
    }

    pub fn new(files: Installed, game_modes: bool) -> Result<&'static Self> {
        super::ffi::prepare(&files)?;
        let mut table = [unsupported as *const () as P; 63];
        for i in [20, 21, 23, 25, 35] {
            table[i] = disabled as *const () as P;
        }
        table[13] = obtain_loaded as *const () as P;
        table[18] = game_info as *const () as P;
        table[22] = if game_modes {
            disabled as *const () as P
        } else {
            enabled as *const () as P
        };
        table[27] = product as *const () as P;
        table[38] = addons as *const () as P;
        table[42] = find_addon as *const () as P;
        table[47] = content as *const () as P;
        let host = Self {
            files,
            profile: serde_json::from_slice(files::CORE)?,
            modules: Default::default(),
            interfaces: Default::default(),
            connected: Default::default(),
            started: Default::default(),
            application: Object::new(table),
            setup: Object::new([create_device as *const () as P]),
            product: OnceLock::new(),
            addons: OnceLock::new(),
            base_content: OnceLock::new(),
            config: AtomicUsize::new(0),
            adapter: OnceLock::new(),
        };
        ensure!(
            INSTANCE.set(host).is_ok(),
            "A client is already running in this worker"
        );
        Ok(instance())
    }
    pub fn has(&self, key: &str) -> bool {
        self.interfaces.read().unwrap().contains_key(key)
    }
    pub fn get(&self, key: &str) -> Result<P> {
        self.interfaces
            .read()
            .unwrap()
            .get(key)
            .map(|i| i.object)
            .with_context(|| format!("Missing {key}"))
    }
    pub fn register(&self, module: &str, key: &str, object: P) -> Result<P> {
        ensure!(object != 0, "Missing {key}");
        let mut all = self.interfaces.write().unwrap();
        let entry = all.entry(key.into()).or_insert_with(|| Interface {
            name: module.into(),
            object,
        });
        ensure!(entry.object == object, "Conflicting engine service {key}");
        Ok(object)
    }
    pub fn module(&self, name: &str) -> Result<Module> {
        self.modules
            .read()
            .unwrap()
            .get(name)
            .copied()
            .with_context(|| format!("Missing {name}"))
    }
    pub fn load(&self, name: &str) -> Result<Module> {
        if let Ok(module) = self.module(name) {
            return Ok(module);
        }
        let module = Module::open(&self.files, name)?;
        self.modules
            .write()
            .unwrap()
            .insert(name.to_string(), module);
        Ok(module)
    }
    pub fn obtain(&self, module: &str, key: &str) -> Result<P> {
        super::stage("getting", key);
        let factory = self.load(module)?.symbol(c"CreateInterface")?;
        self.create(module, key, factory)
    }
    fn create(&self, module: &str, key: &str, func: P) -> Result<P> {
        let mut status = -1;
        let name = CString::new(key)?;
        let obj = call!(func,P,S=>name.as_ptr(),*mut I=>&mut status);
        ensure!(status == 0 && obj != 0, "Missing {module} {key}");
        self.register(module, key, obj)
    }
    pub fn verify_loaded(&self) -> Result<BTreeMap<String, String>> {
        let mut loaded = BTreeMap::new();
        for (name, expected) in &self.files.hashes {
            let m = Module::registered(name)?;
            if let Ok(ours) = self.module(name) {
                ensure!(
                    m.is_some_and(|x| x.base == ours.base),
                    "Wrong installed module {name}"
                );
            }
            if let Some(m) = m {
                let path = files::module_path(&self.files.game, name);
                ensure!(
                    path.canonicalize()? == m.filename()?.canonicalize()?
                        && crate::install::sha(&path)? == *expected,
                    "Unverified module loaded: {name}"
                );
                loaded.insert(name.to_string(), expected.clone());
            }
        }
        Ok(loaded)
    }
    pub fn checked(&self, key: &str, n: usize) -> Result<(P, P)> {
        self.checked_for(self.get(key)?, key, n)
    }
    pub fn checked_for(&self, obj: P, key: &str, n: usize) -> Result<(P, P)> {
        ensure!(obj != 0, "Missing renderer object {key}");
        let (module, methods, expected) = self
            .profile
            .layouts
            .get(key)
            .context("Unknown renderer service")?;
        let owner = self.module(module)?;
        ensure!(methods.contains(&n), "Unexpected method {n} of {key}");
        let mut hash = Sha256::new();
        let mut function = 0;
        for &idx in methods {
            let code = slot(obj, idx);
            ensure!(owner.has(code), "Changed {key} method");
            hash.update((idx as u32).to_le_bytes());
            hash.update(((code - owner.base) as u32).to_le_bytes());
            if idx == n {
                function = code;
            }
        }
        ensure!(
            expected.contains(&format!("{:x}", hash.finalize())),
            "Engine interface changed: {key}"
        );
        Ok((obj, function))
    }
    fn device(&self) -> Result<()> {
        ensure!(self.adapter.get().is_none(), "Duplicate render setup");
        let count = core_call!(self, DEV, 12, I);
        ensure!((1..=16).contains(&count), "No usable adapters");
        let mut chosen = None;
        for i in 0..count {
            let mut info = [0u8; 0x2c8];
            core_call!(self,DEV,13,(),I=>i,P=>out(&mut info));
            let vendor = u32::from_le_bytes(info[0x200..0x204].try_into()?);
            if i == 0 || vendor == 0x10de {
                let end = info[..100].iter().position(|&b| b == 0).unwrap_or(100);
                chosen = Some((i, String::from_utf8_lossy(&info[..end]).to_string()));
                if vendor == 0x10de {
                    break;
                }
            }
        }
        let (index, adapter) = chosen.context("No hardware adapter")?;
        let device = core_call!(self,DEV,18,P,I=>index,u32=>0,I=>0);
        ensure!(device != 0, "Missing device factory");
        for key in [GPU, "RenderHardwareConfig002"] {
            self.create("rendersystemdx11", key, device)?;
            let name = CString::new(key)?;
            let connected = self.connected.read().unwrap().clone();
            for service in &connected {
                core_call!(self,service,8,(),Factory=>resolve,S=>name.as_ptr());
            }
        }
        ensure!(self.adapter.set((index, adapter)).is_ok(), "Duplicate GPU");
        Ok(())
    }
    pub fn bind_schema(&self, module: Module) -> Result<()> {
        if let Some(f) = module.get(c"InstallSchemaBindings") {
            let schema = self.get("SchemaSystem_001")?;
            ensure!(
                call!(f,B,S=>c"SchemaSystem_001".as_ptr(),P=>schema),
                "Engine schema failed"
            );
        }
        Ok(())
    }
    fn start(&self, order: &[String]) -> Result<()> {
        for key in order {
            super::stage("initializing", key);
            ensure!(
                core_call!(self, key, 3, I) == 1,
                "Renderer could not start {key}"
            );
            self.started.write().unwrap().push(key.to_owned());
        }
        Ok(())
    }
    pub fn initialize(&self) -> Result<()> {
        let order = &self.profile.systems;
        for key in order {
            self.obtain(&self.profile.layouts[key].0, key)?;
            ensure!(
                core_call!(self, key, 10, I) == 2,
                "Build configuration changed for {key}"
            );
        }
        for key in order {
            let pairs = core_call!(self, key, 6, P);
            if pairs == 0 {
                continue;
            }
            for i in 0..=order.len() {
                let pair = pairs + i * 16;
                if ptr(pair) == 0 {
                    break;
                }
                ensure!(
                    i < order.len() && self.has(&cstring(ptr(pair + 8))?),
                    "Unexpected dependency of {key}"
                );
            }
        }
        for key in ["ResourceHandleUtils001", "ResourceManifestRegistry001"] {
            let name = CString::new(key)?;
            let obj = core_call!(self,RS,2,P,S=>name.as_ptr());
            self.register("resourcesystem", key, obj)?;
        }
        self.obtain("tier0", "VStringTokenSystem001")?;
        self.obtain("rendersystemdx11", "RenderUtils_001")?;
        for key in order {
            ensure!(
                core_call!(self,key,0,B,Factory=>resolve),
                "Cannot connect {key}"
            );
            self.connected.write().unwrap().push(key.to_owned());
        }
        self.start(&order[..4])?;
        for name in PACKAGES {
            let path = self.files.game.join(name);
            ensure!(path.is_file(), "Missing {name}");
            let path = CString::new(
                path.to_str()
                    .context("Unsupported game path")?
                    .replace("_dir.vpk", ".vpk"),
            )?;
            core_call!(self,FS,31,(),S=>path.as_ptr(),S=>c"GAME".as_ptr(),I=>1,I=>2,I=>0);
        }
        super::stage("loading", "gameinfo");
        self.game_config()?;
        self.start(&order[4..5])?;
        let mut bound = std::collections::HashSet::new();
        for key in order {
            let name = &self.profile.layouts[key].0;
            if bound.insert(name) {
                self.bind_schema(self.module(name)?)?;
            }
        }
        for name in ["tier0", "rendersystemdx11"] {
            if !bound.iter().any(|k| k.as_str() == name) {
                self.bind_schema(self.module(name)?)?;
            }
        }
        self.start(&order[5..])?;
        ensure!(self.adapter.get().is_some(), "Render setup failed");
        Ok(())
    }
    pub fn finish(&self) -> Result<()> {
        let mut started = self.started.write().unwrap().drain(..).collect::<Vec<_>>();
        started.reverse();
        for method in [5, 4] {
            for key in &started {
                core_call!(self, key, method, ());
            }
        }
        let connected = self
            .connected
            .write()
            .unwrap()
            .drain(..)
            .collect::<Vec<_>>();
        for key in connected.iter().rev() {
            core_call!(self, key, 1, ());
        }
        Ok(())
    }
    pub(super) fn orb_files(&self) -> Result<BTreeMap<&'static str, bool>> {
        let mut files = BTreeMap::new();
        for path in [
            c"particles/generic/spirit_orb_ambient.vpcf_c",
            c"particles/generic/spirit_orb_ambient_model.vpcf_c",
            c"particles/generic/spirit_orb_ambient_trail_dark.vpcf_c",
            c"particles/generic/spirit_orb_ambient_enemy.vpcf_c",
            c"particles/generic/spirit_orb_ambient_enemy_model.vpcf_c",
            c"models/particle/aligned_sphere_fx_model.vmdl_c",
        ] {
            let file =
                core_call!(self,FS,13,P,S=>path.as_ptr(),S=>c"rb".as_ptr(),S=>c"GAME".as_ptr());
            if file != 0 {
                core_call!(self,FS,14,(),P=>file);
            }
            files.insert(path.to_str()?, file != 0);
        }
        Ok(files)
    }
    fn game_config(&self) -> Result<()> {
        let tier = self.module("tier0")?;
        let bytes = std::fs::read(self.files.game.join("citadel/gameinfo.gi"))?;
        ensure!(
            bytes.len() > 100 && bytes.windows(7).any(|p| p == b"citadel"),
            "Missing game configuration"
        );
        let data = CString::new(bytes)?;
        let new = tier.symbol(c"?FromString@KeyValues@@SAPEAV1@PEBD0PEAPEBD@Z")?;
        let kv = call!(new,P,S=>c"GameInfo".as_ptr(),S=>c"".as_ptr(),P=>0);
        ensure!(kv != 0, "KeyValues unavailable");
        let parse=tier.symbol(c"?LoadFromBuffer@KeyValues@@QEAA_NPEBD0PEAVIFileSystem@@0P6A_N0PEAX@ZPEAVIKeyValuesErrorSpew@@20@Z")?;
        let fs = self.get(FS)?;
        ensure!(
            call!(parse,B,P=>kv,S=>c"gameinfo.gi".as_ptr(),S=>data.as_ptr(),P=>fs,S=>c"GAME".as_ptr(),P=>0,P=>0,P=>0,P=>0),
            "Invalid game information"
        );
        let num = tier.symbol(c"?GetInt@KeyValues@@QEBAHPEBDH@Z")?;
        let find = tier.symbol(c"?FindKey@KeyValues@@QEBAPEBV1@PEBD@Z")?;
        ensure!(
            call!(num,I,P=>kv,S=>c"nomodels".as_ptr(),I=>-1) == 1
                && [c"WorldRenderer", c"MaterialSystem2", c"FileSystem"]
                    .iter()
                    .all(|key: &&CStr| call!(find,P,P=>kv,S=>key.as_ptr()) != 0),
            "Incorrect game configuration"
        );
        self.config.store(kv, Ordering::Release);
        Ok(())
    }
}
