//! Ownership and startup order of the installed client for offline playback.
use super::{
    ffi::*,
    files::{Client, Panorama, PanoramaClient, Server},
    host::{FS, GPU, Host, RS, SCENE, resolve},
    surface::{Surface, protect_device},
};
use anyhow::{Context, Result, ensure};
use std::ffi::{CStr, CString};
use std::sync::atomic::Ordering;

const NETWORK: &str = "NetworkClientService_001";
const GAME: &str = "Source2Client002";
const RENDER: &str = "RenderService_001";
const UI: &str = "PanoramaUIClient001";
const ADDITIONAL: &[(&str, &str)] = &[
    (
        "engine2",
        "Source2EngineToClient001 GameResourceServiceClientV001 EngineServiceMgr001 NetworkService_001 RenderService_001 NetworkP2PService_001 NetworkServerService_001 HostStateMgr001 InputService_001 SplitScreenService_001 SoundService_001 BenchmarkService001 MapListService_001 GameUIService_001 StatsService_001 ClientServerSharedHandleSystem001 GameResourceServiceServerV001 Source2EngineToServer001",
    ),
    (
        "inputsystem",
        "InputSystemVersion001 InputStackSystemVersion001",
    ),
    ("valve_wmf", "VMediaFoundation001"),
    ("valve_avi", "VAvi001"),
    (
        "networksystem",
        "SerializedEntitiesVersion001 FlattenedSerializersVersion001 NetworkMessagesVersion001",
    ),
    ("imemanager", "IMEManager001"),
    ("vscript", "VScriptManager010"),
    ("host", "GameSystem2HostHook Source2Host001"),
    ("client", "Source2ClientUI001 Source2ClientPrediction001"),
    ("server", "Source2ServerConfig001 ServerToolsInfo_001"),
    ("tier0", "TestScriptMgr001"),
    ("soundsystem", "SoundSystem001 SoundOpSystem001"),
    ("pulse_system", "IPulseSystem_001"),
    ("panorama", "PanoramaUIEngine001"),
    ("panorama_text_pango", "PanoramaTextServices001"),
    ("v8system", "Source2V8System001"),
    ("particles", "ParticleSystemMgr003"),
    ("panoramauiclient", "PanoramaUIClient001"),
    ("localize", "Localize_001"),
    ("scenesystem", "SceneUtils_001"),
];

fn dependencies(host: &Host, service: P) -> Result<()> {
    let pairs = method!(service, 6, P);
    if pairs == 0 {
        return Ok(());
    }
    for i in 0..96 {
        let [module, interface] = read::<[P; 2]>(pairs + 16 * i);
        if module == 0 && interface == 0 {
            return Ok(());
        }
        let key = cstring(interface)?;
        let name = cstring(module)?;
        ensure!(!key.is_empty() && !name.is_empty(), "Partial dependency");
        host.obtain(&name, &key)?;
    }
    anyhow::bail!("Dependency list has no end")
}

pub(super) struct Runtime {
    pub host: &'static Host,
    pub base: P,
    pub client: Client,
    pub server: Server,
    panorama: Panorama,
    ui: PanoramaClient,
    pub surface: Option<Surface>,
    pub loop_obj: P,
    pub pipeline: P,
    pub device: P,
    ready: Vec<(&'static str, P)>,
    connected: Vec<P>,
    registered: Vec<(P, P)>,
    startup: Vec<P>,
    server_initialized: bool,
    ui_started: bool,
}

impl Runtime {
    pub fn bind(host: &'static Host) -> Result<Self> {
        let device = protect_device(host.get(GPU)?)?;
        let game = host.obtain("client", GAME)?;
        let ns = host.obtain("engine2", NETWORK)?;
        let base = host.module("engine2")?.base;
        let layout = &host.files.layout;
        let lib = host.module("client")?;
        let client = layout.client.bind(lib.base, lib.len)?;
        ensure!(
            ptr(game) == client.client_type && ptr(ns) == base + 0x521de8,
            "Unverified client binding"
        );
        dependencies(host, game)?;
        dependencies(host, ns)?;
        let practice = host.files.hashes.contains_key("navsystem");
        if practice {
            let sv = host.obtain("server", "Source2Server001")?;
            dependencies(host, sv)?;
            for (name, key) in [
                ("engine2", "INETSUPPORT_001"),
                ("host", "SaveRestoreDataVersion001"),
                ("client", "LocalServerClientAccess001"),
                ("server", "ClientLocalServerAccess001"),
            ] {
                if !host.has(key) {
                    host.obtain(name, key)?;
                }
            }
        }
        let config = host.obtain("client", "Source2ClientConfig001")?;
        ensure!(
            ptr(config) == client.config_type
                && method!(config,2,P,S=>c"GameConfigClientV001".as_ptr()) == config,
            "Configuration service changed"
        );
        host.register("client", "GameConfigClientV001", config)?;
        for &(name, keys) in ADDITIONAL {
            let keys = if practice && name == "server" {
                "Source2ServerConfig001 Source2GameClients001 Source2GameEntities001"
            } else {
                keys
            };
            for key in keys.split_ascii_whitespace() {
                if !host.has(key) {
                    host.obtain(name, key)?;
                }
            }
        }
        let lib = host.module("server")?;
        let server = layout.server.bind(lib.base, lib.len)?;
        let lib = host.module("panorama")?;
        let panorama = layout.panorama.bind(lib.base, lib.len)?;
        let lib = host.module("panoramauiclient")?;
        let ui = layout.panoramauiclient.bind(lib.base, lib.len)?;
        if practice {
            let cfg = host.get("Source2ServerConfig001")?;
            let owner = method!(cfg,2,P,S=>c"GameConfigServerV001".as_ptr());
            ensure!(
                owner != 0 && owner + 8 == cfg && ptr(owner) == server.config_owner_type,
                "Server config owner changed"
            );
            host.register("server", "GameConfigServerV001", owner)?;
        }
        Ok(Self {
            host,
            base,
            client,
            server,
            panorama,
            ui,
            surface: None,
            loop_obj: 0,
            pipeline: 0,
            device,
            ready: vec![],
            connected: vec![],
            registered: vec![],
            startup: vec![],
            server_initialized: false,
            ui_started: false,
        })
    }

    pub fn target(&self) -> Result<&Surface> {
        self.surface
            .as_ref()
            .context("Missing hidden capture target")
    }
    fn connect(&mut self, key: &str) -> Result<()> {
        super::stage("connecting", key);
        let obj = self.host.get(key)?;
        ensure!(method!(obj,0,B,Factory=>resolve), "Cannot connect {key}");
        self.connected.push(obj);
        Ok(())
    }
    fn init(&mut self, key: &'static str) -> Result<()> {
        super::stage("initializing", key);
        let obj = self.host.get(key)?;
        ensure!(method!(obj, 3, I) == 1, "Cannot initialize {key}");
        self.ready.push((key, obj));
        Ok(())
    }
    fn register(&mut self, location: P, service: P) -> Result<()> {
        ensure!(
            ptr(location) == 0 && service != 0,
            "Engine already configured"
        );
        unsafe {
            (location as *mut P).write(service);
        }
        self.registered.push((location, service));
        Ok(())
    }
    fn configure(&mut self, practice: bool) -> Result<()> {
        let host = self.host;
        for name in [
            "engine2",
            "networksystem",
            "scenefilecache",
            "host",
            "client",
            "server",
            "navsystem",
            "pulse_system",
            "particles",
        ] {
            if name != "navsystem" || practice {
                host.bind_schema(host.module(name)?)?;
            }
        }
        let timing = host.load("steamnetworkingsockets")?;
        let clock = timing.symbol(c"SteamNetworkingUtils_LibV4")?;
        let source = call!(clock, P);
        ensure!(
            source != 0 && call!(clock, P) == source,
            "Timing source unavailable"
        );
        let before = method!(source, 12, i64);
        ensure!(
            before > 0 && method!(source, 12, i64) >= before,
            "Non-monotonic engine time"
        );
        self.register(host.module("networksystem")?.base + 0x2a5780, source)?;
        self.init("Source2ClientConfig001")?;
        self.init("HostUtils001")?;
        for (offset, key, name, kind) in [
            (
                0x8b72b0,
                "Source2ClientConfig001",
                "client",
                self.client.config_type,
            ),
            (
                0x8b72b8,
                "Source2ServerConfig001",
                "server",
                self.server.config_type,
            ),
        ] {
            let cfg = host.get(key)?;
            let id = CString::new(key)?;
            let factory = host.module(name)?.symbol(c"CreateInterface")?;
            ensure!(
                ptr(cfg) == kind && call!(factory,P,S=>id.as_ptr(),P=>0) == cfg,
                "Configuration owner mismatch"
            );
            self.register(self.base + offset, cfg)?;
        }
        self.init("SplitScreenService_001")?;
        let cwd = CString::new(
            std::env::current_dir()?
                .to_str()
                .context("Unsupported working directory")?,
        )?;
        core_call!(host,FS,31,(),S=>cwd.as_ptr(),S=>c"MOD".as_ptr(),I=>0,I=>2,I=>0);
        Ok(())
    }
    fn steam(&mut self, info: &str) -> Result<()> {
        let host = self.host;
        let path = host.files.game.join("bin/win64");
        let app = info
            .lines()
            .find_map(|s| {
                s.strip_prefix("appID=")
                    .or_else(|| s.strip_prefix("AppID="))
            })
            .context("Missing app ID")?
            .trim();
        ensure!(
            app == "1422450"
                && std::fs::read_to_string(path.join("steam_appid.txt"))?
                    .trim_end_matches('\0')
                    .trim()
                    == app
                && std::env::var("SteamAppId")
                    .ok()
                    .is_none_or(|x| x.is_empty() || x == app),
            "Unexpected Steam installation"
        );
        let work = std::env::current_dir()?;
        std::env::set_current_dir(&path)?;
        let result = self.connect(GAME);
        std::env::set_current_dir(work)?;
        result?;
        let lib = host.load("steam_api64")?;
        let apps = call!(lib.symbol(c"SteamAPI_SteamApps_v008")?, P);
        let utils = call!(lib.symbol(c"SteamAPI_SteamUtils_v010")?, P);
        ensure!(
            apps != 0
                && utils != 0
                && call!(lib.symbol(c"SteamAPI_ISteamUtils_GetAppID")?,u32,P=>utils) == 1422450
                && call!(lib.symbol(c"SteamAPI_ISteamApps_BIsSubscribedApp")?,B,P=>apps,u32=>1422450),
            "Steam has not confirmed the installed game"
        );
        let number = host
            .module("tier0")?
            .symbol(c"?GetInt@KeyValues@@QEBAHPEBDH@Z")?;
        let lv = call!(number,I,P=>host.config.load(Ordering::Acquire),S=>c"Engine2/LvConfig".as_ptr(),I=>-1);
        ensure!(
            (-1..=1).contains(&lv)
                && (lv == 0
                    || !call!(lib.symbol(c"SteamAPI_ISteamApps_BIsLowViolence")?,B,P=>apps)),
            "This installation needs a different content mount"
        );
        ensure!(
            host.base_content.set(()).is_ok(),
            "Content already registered"
        );
        Ok(())
    }
    fn ui_engine(&mut self) -> Result<P> {
        let host = self.host;
        let ui = host.get("PanoramaUIEngine001")?;
        let fs = host.get(FS)?;
        ensure!(
            method!(ui, 13, P) == 0 && ptr(self.base + 0x62f618) == fs,
            "Previous UI engine or wrong filesystem"
        );
        let mut roots = [0u32; 52];
        roots[1] = 0xc00000c8;
        method!(fs,43,(),S=>c"ADDONS".as_ptr(),I=>0,P=>out(&mut roots),I=>-1);
        ensure!(
            roots[0] & 0x3fffffff == 0 && host.addons.set(self.base + 0x196bc0).is_ok(),
            "Extra addons are unsupported"
        );
        let app = host.get(UI)?;
        self.connect(UI)?;
        self.init(UI)?;
        let mgr = host.get("EngineServiceMgr001")?;
        ensure!(method!(mgr, 18, P) == 0, "Expected a windowless renderer");
        let engine = method!(app,11,P,P=>0,P=>0,B=>false,B=>true);
        ensure!(
            engine != 0 && method!(ui, 13, P) == engine && ptr(self.ui.ui_engine) == engine,
            "Missing native UI"
        );
        self.ui_started = true;
        Ok(engine)
    }
    fn pipeline(&mut self, engine: P) -> Result<()> {
        let host = self.host;
        let app = host.get(UI)?;
        let mgr = host.get("EngineServiceMgr001")?;
        let gpu = host.get(GPU)?;
        let config = host.get("Source2ClientConfig001")?;
        ensure!(
            ptr(engine) == self.panorama.engine_type
                && method!(engine, 92, P) != 0
                && ptr(self.client.panorama_engine) == 0,
            "UI engine not ready"
        );
        call!(self.client.bind_panorama,(),P=>engine);
        ensure!(ptr(self.client.panorama_client) == app, "Missing client UI");
        self.init(GAME)?;
        let svc = host.get(RENDER)?;
        let utils = host.get("SceneUtils_001")?;
        ensure!(
            ptr(self.client.scene_utils) == utils
                && ptr(self.base + 0x62f740) == utils
                && svc == self.base + 0x8b4670,
            "Renderer changed"
        );
        let mut token = 0i32;
        let key = out(&mut token);
        ensure!(
            method!(config,13,P,P=>key) == key && method!(utils,26,P,I=>token) != 0,
            "Missing client pipeline"
        );
        call!(self.base+0x1e63c0,(),P=>svc);
        let primary = method!(utils,26,P,I=>0x42a7ed89);
        ensure!(
            primary != 0 && int(svc + 0x1a8) == token,
            "Missing primary pipeline"
        );
        let target = self.surface.as_mut().context("Missing render target")?;
        ensure!(
            method!(mgr, 19, P) == target.chain
                && ptr(self.client.render_device) == gpu
                && ptr(self.client.scene_system) == host.get(SCENE)?,
            "Unregistered surface"
        );
        method!(config,12,(),P=>target.chain,P=>out(&mut *target.desc));
        let current = method!(utils,26,P,I=>token);
        ensure!(
            current != 0 && cstring(method!(current, 5, P))? == "Citadel",
            "Expected the installed Citadel renderer"
        );
        self.pipeline = primary;
        Ok(())
    }
    fn start_loop(&mut self, engine: P) -> Result<()> {
        let host = self.host;
        let group = core_call!(host,RS,20,P,S=>c"GameStartup".as_ptr(),u8=>1,S=>c"ReplayLab startup".as_ptr(),u8=>255);
        ensure!(group != 0, "Startup group unavailable");
        self.startup.push(group);
        core_call!(host,RS,27,(),P=>group);
        core_call!(host, RS, 14, ());
        let client = &self.client;
        let subclasses = ptr(client.subclass_system);
        ensure!(
            ptr(client.startup) != 0
                && subclasses != 0
                && ptr(subclasses) == client.subclass_system_type,
            "Missing client startup or subclasses"
        );
        if !flag(subclasses + 0x182) {
            method!(subclasses, 3, ());
            core_call!(host, RS, 14, ());
        }
        ensure!(flag(subclasses + 0x182), "Missing entity definitions");
        ensure!(
            ptr(host.get("Source2ClientUI001")?) == client.client_ui_type
                && [0, engine].contains(&ptr(client.panorama_engine))
                && ptr(client.panels) == 0,
            "Client UI already active"
        );
        if ptr(client.panorama_engine) == 0 {
            call!(client.bind_panorama,(),P=>engine);
        }
        let service = host.get("GameUIService_001")?;
        ensure!(
            cstring(client.ui_root)? == "CitadelHudRoot"
                && cstring(client.ui_layout)? == "file://{resources}/layout/base_hud.xml",
            "Unexpected HUD definition"
        );
        let stack = method!(service,30,P,I=>3);
        let target = self.target()?;
        let window = method!(engine,9,P,I=>0,I=>0,I=>target.width as I,I=>target.height as I,B=>false,B=>false,B=>true,P=>client.ui_root,P=>stack);
        ensure!(
            window != 0 && ptr(window) == self.panorama.window_type,
            "Missing overlay target"
        );
        method!(window,52,(),I=>1002);
        method!(window,47,(),B=>true);
        method!(window,45,(),B=>false);
        let root = method!(service,33,P,P=>client.ui_root,P=>window,B=>true,B=>true);
        ensure!(root != 0 && ptr(root + 8) != 0, "Missing HUD panel");
        let inner = ptr(root + 8);
        let style = method!(inner, 71, P);
        method!(style,38,(),I=>0);
        ensure!(
            method!(inner,15,B,P=>client.ui_layout,B=>false) && ptr(client.panels) != 0,
            "Missing game panels"
        );
        let factory = client.loop_factory;
        ensure!(
            ptr(factory) == client.loop_factory_type
                && ptr(client.loop_delegate) == 0
                && ptr(client.loop_dependency) != 0
                && ptr(client.physics) != 0
                && ptr(client.loop_service) != 0,
            "Unexpected loop services"
        );
        let player_loop = method!(factory, 2, P);
        ensure!(
            player_loop != 0
                && ptr(player_loop) == client.loop_type
                && ptr(player_loop + 16) == client.loop_delegate_type
                && ptr(client.loop_delegate) == player_loop + 16,
            "Loop registration failed"
        );
        self.loop_obj = player_loop;
        Ok(())
    }
    pub fn start(&mut self, width: usize) -> Result<()> {
        let host = self.host;
        let game = &host.files.game;
        let practice = host.files.hashes.contains_key("navsystem");
        let mount = |suffix: &str, root: &CStr| -> Result<()> {
            let path = CString::new(
                game.join(suffix)
                    .to_str()
                    .context("Unsupported Steam path")?,
            )?;
            core_call!(host,FS,31,(),S=>path.as_ptr(),S=>root.as_ptr(),I=>1,I=>2,I=>0);
            Ok(())
        };
        for name in ["citadel", "core"] {
            mount(name, c"GAME")?;
        }
        if practice {
            mount("citadel/pak01.vpk", c"MOD")?;
            let file = core_call!(host,FS,13,P,S=>c"scripts/items/items_game.txt".as_ptr(),S=>c"rb".as_ptr(),S=>c"MOD".as_ptr());
            ensure!(file != 0, "Missing mounted item definitions");
            core_call!(host,FS,14,(),P=>file);
        }
        for key in [
            "SoundSystem001",
            "SoundOpSystem001",
            "Source2ClientConfig001",
            "HostUtils001",
            "SceneFileCache002",
            "ResponseRulesCache001",
            "VPhysics2_Interface_001",
            "Source2V8System001",
            "PanoramaTextServices001",
            "Localize_001",
            "PanoramaUIEngine001",
            "IPulseSystem_001",
            "ParticleSystemMgr003",
        ] {
            self.connect(key)?;
        }
        if practice {
            self.connect("NavSystem001")?;
            self.connect("Source2ServerConfig001")?;
        } else {
            self.connect("ServerToolsInfo_001")?;
        }
        for key in ["EntitySubclassUtilsV001", "NetworkSystemVersion001"] {
            self.connect(key)?;
        }
        let info = std::fs::read_to_string(game.join("citadel/steam.inf"))?;
        let product = info
            .lines()
            .find_map(|s| s.strip_prefix("ProductName="))
            .context("Missing product name")?;
        ensure!(
            product.is_ascii() && host.product.set(CString::new(product)?).is_ok(),
            "Unexpected product name"
        );
        for key in [
            RENDER,
            "SplitScreenService_001",
            "NetworkService_001",
            "NetworkServerService_001",
            NETWORK,
        ] {
            self.connect(key)?;
        }
        self.configure(practice)?;
        self.init("IPulseSystem_001")?;
        self.init("ParticleSystemMgr003")?;
        if practice {
            for key in [
                "EntitySubclassUtilsV001",
                "Source2ServerConfig001",
                "NavSystem001",
            ] {
                self.init(key)?;
            }
        } else {
            self.init("ServerToolsInfo_001")?;
            self.init("EntitySubclassUtilsV001")?;
            let sv = &self.server;
            let factory = sv.subclass_factory;
            ensure!(
                ptr(factory + 24) == sv.subclass_system
                    && ptr(sv.subclass_system) == sv.subclass_system_type
                    && ptr(sv.subclass_registry) == 0,
                "Unexpected subclass owner"
            );
            method!(factory, 6, ());
            ensure!(method!(factory, 0, B), "Missing subclasses");
            self.server_initialized = true;
            ensure!(ptr(sv.subclass_registry) != 0, "Subclass registry failed");
        }
        for key in [
            "NetworkService_001",
            "NetworkServerService_001",
            NETWORK,
            "SceneFileCache002",
            "ResponseRulesCache001",
            "VPhysics2_Interface_001",
            "Source2V8System001",
            "PanoramaTextServices001",
            "Localize_001",
            "PanoramaUIEngine001",
        ] {
            self.init(key)?;
        }
        let engine = self.ui_engine()?;
        self.surface = Some(Surface::new(host, width)?);
        self.init(RENDER)?;
        self.steam(&info)?;
        if practice {
            ensure!(
                ptr(self.server.startup_objects) == 0 && int(self.server.startup_count) == 0,
                "Previous practice session"
            );
            self.connect("Source2Server001")?;
            ensure!(
                ptr(self.server.config_owner) == host.get("GameConfigServerV001")?,
                "Server config registration failed"
            );
            self.init("Source2Server001")?;
            ensure!(
                ptr(self.server.entities) != 0
                    && ptr(self.server.subclass_registry) != 0
                    && ptr(self.base + 0x62f818) == host.get("Source2GameClients001")?
                    && ptr(self.base + 0x62f820) == host.get("Source2GameEntities001")?,
                "Server components not registered"
            );
        }
        self.pipeline(engine)?;
        self.start_loop(engine)
    }
    pub fn finish(&mut self) -> Result<()> {
        if self.loop_obj != 0 && int(self.loop_obj + 0x468) != 0 {
            ensure!(ptr(self.client.loop_state) != 0, "Missing loop state");
            method!(self.loop_obj, 1, ());
        }
        self.ready.sort_by_key(|(key, _)| *key == NETWORK);
        for &(_, obj) in self.ready.iter().rev() {
            method!(obj, 5, ());
        }
        for &(key, obj) in self.ready.iter().rev() {
            if key == GAME {
                for &group in self.startup.iter().rev() {
                    core_call!(self.host,RS,25,(),P=>group);
                }
                core_call!(self.host, RS, 14, ());
            }
            if key == "EntitySubclassUtilsV001" && self.server_initialized {
                method!(self.server.subclass_factory, 2, ());
            }
            if key == UI && self.ui_started {
                method!(obj, 12, ());
            }
            method!(obj, 4, ());
            if key == NETWORK && self.loop_obj != 0 {
                method!(self.client.loop_factory,3,(),P=>self.loop_obj);
            }
        }
        if let Some(target) = self.surface.take() {
            target.finish(self.host)?;
        }
        for &(field, service) in &self.registered {
            ensure!(ptr(field) == service, "Configuration changed ownership");
            unsafe {
                (field as *mut P).write(0);
            }
        }
        for &obj in self.connected.iter().rev() {
            method!(obj, 1, ());
        }
        Ok(())
    }
}
