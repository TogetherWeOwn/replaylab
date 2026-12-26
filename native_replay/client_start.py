"""Initialize the installed client inside a disposable Windows replay worker."""

import ctypes as C
import os
import struct
from contextlib import contextmanager
from dataclasses import dataclass
from pathlib import Path

from engine_host import F, Factory, Host, I, P, Pair, S, paths, require, rs

from client_layout import Libraries
from client_plan import game_files

B = C.c_bool


def ptr(obj):
    return P.from_address(obj).value


def invoke(obj, slot, result, *args):
    return F(result, P, *(t for t, v in args))(ptr(ptr(obj) + 8 * slot))(
        obj, *(v for t, v in args)
    )


def integer(a):
    return I.from_address(a).value


class Endpoints:
    def __init__(self, stop_file=None):
        self.stop_file = stop_file
        self.checks = 0
        self.buffer = C.create_string_buffer(1 << 20)

    def check(self):
        for proto, af, kind, width, pidoff in [
            ("Udp", 2, 1, 12, 8),
            ("Udp", 23, 1, 28, 24),
            ("Tcp", 2, 5, 24, 20),
            ("Tcp", 23, 5, 56, 52),
        ]:
            fn = getattr(C.windll.iphlpapi, "GetExtended" + proto + "Table")
            length = C.c_ulong(len(self.buffer))
            rv = fn(self.buffer, C.byref(length), 0, af, kind, 0)
            require(
                rv == 0 and 4 <= length.value <= len(self.buffer),
                "Cannot check worker endpoints",
            )
            n = struct.unpack_from("<I", self.buffer, 0)[0]
            require(n * width + 4 <= length.value, "Invalid endpoint report")
            if any(
                struct.unpack_from("<I", self.buffer, 4 + i * width + pidoff)[0]
                == os.getpid()
                for i in range(n)
            ):
                try:
                    if self.stop_file is not None:
                        self.stop_file.touch(exist_ok=False)
                finally:
                    os._exit(51)
        self.checks += 1


def protect_mt(dev):
    import uuid

    require(dev and not invoke(dev, 39, I), "unusable D3D11 device")
    flags = invoke(dev, 38, I)
    require(not flags & 1, "device disallows thread protection")
    context = P()
    invoke(dev, 40, None, (P, C.addressof(context)))
    require(context.value, "immediate context missing")
    try:
        ident = C.create_string_buffer(
            uuid.UUID("9B7E4E00-342C-4106-A19F-4F2704F689F0").bytes_le
        )
        mt = P()
        require(
            invoke(context.value, 0, I, (P, C.addressof(ident)), (P, C.addressof(mt)))
            == 0
            and mt.value,
            "multithread interface unavailable",
        )
        try:
            old = invoke(mt.value, 6, I)
            if not old:
                invoke(mt.value, 5, I, (I, 1))
            now = invoke(mt.value, 6, I)
            require(now and not invoke(dev, 39, I), "context safety missing")
        finally:
            invoke(mt.value, 2, I)
    finally:
        invoke(context.value, 2, I)


def needs(obj):
    rows = invoke(obj, 6, P)
    result = []
    if rows:
        for i in range(96):
            row = Pair.from_address(rows + i * C.sizeof(Pair))
            if not (row.module or row.interface):
                return result
            require(row.module and row.interface, "partial pair")
            result.append((row.module.decode("ascii"), row.interface.decode("ascii")))
        raise ValueError("dependency list has no end")
    return result


@dataclass(frozen=True)
class Surface:
    window: int
    hwnd: int
    chain: int
    width: int
    height: int
    description: C.Array
    registration: bytes


def shown(hwnd):
    return F(I, P)(("IsWindowVisible", C.windll.user32))(hwnd)


def open_surface(host, sdl, tier, base, width, height):
    mgr = host.interfaces["EngineServiceMgr001"]
    gpu = host.interfaces["RenderDevice003"]
    dx = host.modules["rendersystemdx11"]._handle
    require(ptr(gpu) == dx + 0x3F6278, "device type")
    mask = 0x80000008
    check_flags = F(C.c_uint64, P)(("SDL_GetWindowFlags", sdl))
    require(F(B, C.c_uint)(("SDL_InitSubSystem", sdl))(0x20), "video initialization")
    parent = F(P, S, I, I, C.c_uint64)(("SDL_CreateWindow", sdl))(
        b"ReplayLab offscreen", width, height, mask
    )
    require(parent and check_flags(parent) & mask == mask, "offscreen context missing")
    hwnd = F(P, P)(("Plat_WindowToOsSpecificHandle", tier))(parent)
    require(hwnd and not shown(hwnd), "expected hidden context")
    desc = C.create_string_buffer(40)
    struct.pack_into("<IIIIIIIII", desc, 0, 1, 1, width, height, 0, 0, 1, 0, 2)
    chain = invoke(
        gpu, 1, P, (P, parent), (P, None), (P, C.addressof(desc)), (S, b"ReplayLab")
    )
    require(
        chain
        and invoke(gpu, 6, P, (P, chain)) == parent
        and invoke(gpu, 5, P, (P, chain)) == hwnd,
        "invalid swap chain",
    )
    x = I()
    y = I()
    invoke(gpu, 8, None, (P, chain), (P, C.addressof(x)), (P, C.addressof(y)))
    require((x.value, y.value) == (width, height) and not shown(hwnd), "size mismatch")
    platform = (C.c_ubyte * 40).from_address(base + 0x8B8350)
    require(
        not any(platform) and not invoke(mgr, 18, P) and not invoke(mgr, 19, P),
        "render output already belongs to a different source",
    )
    P.from_address(base + 0x8B8350).value = invoke(gpu, 6, P, (P, chain))
    P.from_address(base + 0x8B8358).value = chain
    F(None, P, P, P)(("Plat_GetWindowClientSize", tier))(
        parent, base + 0x8B8368, base + 0x8B836C
    )
    invoke(mgr, 24, None, (P, base + 0x8B8370), (P, base + 0x8B8374))
    output_state = bytes(platform)
    require(
        invoke(mgr, 18, P) == parent
        and invoke(mgr, 19, P) == chain
        and tuple(struct.unpack_from("<4I", output_state, 24))
        == (width, height, width, height),
        "frame target setup",
    )
    return Surface(parent, hwnd, chain, width, height, desc, output_state)


def close_surface(surface, host, sdl, base):
    gpu = host.interfaces["RenderDevice003"]
    chain = surface.chain
    platform = (C.c_ubyte * 40).from_address(base + 0x8B8350)
    require(bytes(platform) == surface.registration, "Engine output changed ownership")
    C.memset(base + 0x8B8350, 0, 40)
    invoke(gpu, 2, None, (P, chain))
    require(
        not invoke(gpu, 6, P, (P, chain)) and not shown(surface.hwnd),
        "Unexpected live surface",
    )
    F(None, P)(("SDL_DestroyWindow", sdl))(surface.window)
    F(None, C.c_uint)(("SDL_QuitSubSystem", sdl))(0x20)


def bind_services(host, files, layout):
    modules = Libraries(host.modules, layout)

    def request(name, key):
        if name not in modules:
            modules.load(name, files[name])
        rc = I(-1)
        obj = Factory(("CreateInterface", modules[name]))(key.encode(), C.byref(rc))
        require(obj and rc.value == 0, "unavailable " + name + " " + key)
        if key in host.interfaces:
            require(host.interfaces[key] == obj, "Conflicting service " + key)
        host.interfaces[key] = obj
        host.roots[key] = name
        return obj

    client = request("client", "Source2Client002")
    ns = request("engine2", "NetworkClientService_001")
    require(ptr(client) == modules.client.client_type, "client layout")
    require(ptr(ns) - modules["engine2"]._handle == 0x521DE8, "network layout")
    for mod, key in needs(client) + needs(ns):
        request(mod, key)
    if "navsystem" in files:
        server = request("server", "Source2Server001")
        for mod, key in needs(server) + [
            ("engine2", "INETSUPPORT_001"),
            ("host", "SaveRestoreDataVersion001"),
            ("client", "LocalServerClientAccess001"),
            ("server", "ClientLocalServerAccess001"),
        ]:
            if key not in host.interfaces:
                request(mod, key)
    config = request("client", "Source2ClientConfig001")
    require(ptr(config) == modules.client.config_type, "configuration layout")
    own = invoke(config, 2, P, (S, b"GameConfigClientV001"))
    require(own == config, "configuration lookup")
    host.interfaces["GameConfigClientV001"] = config
    host.roots["GameConfigClientV001"] = "client"
    startup_services = {
        "engine2": "Source2EngineToClient001 GameResourceServiceClientV001 EngineServiceMgr001 NetworkService_001 RenderService_001 NetworkP2PService_001 NetworkServerService_001 HostStateMgr001 InputService_001 SplitScreenService_001 SoundService_001 BenchmarkService001 MapListService_001 GameUIService_001 StatsService_001 ClientServerSharedHandleSystem001 GameResourceServiceServerV001 Source2EngineToServer001",
        "inputsystem": "InputSystemVersion001 InputStackSystemVersion001",
        "valve_wmf": "VMediaFoundation001",
        "valve_avi": "VAvi001",
        "networksystem": "SerializedEntitiesVersion001 FlattenedSerializersVersion001 NetworkMessagesVersion001",
        "imemanager": "IMEManager001",
        "vscript": "VScriptManager010",
        "host": "GameSystem2HostHook Source2Host001",
        "client": "Source2ClientUI001 Source2ClientPrediction001",
        "server": "Source2ServerConfig001 ServerToolsInfo_001",
        "tier0": "TestScriptMgr001",
        "soundsystem": "SoundSystem001 SoundOpSystem001",
        "pulse_system": "IPulseSystem_001",
        "panorama": "PanoramaUIEngine001",
        "panorama_text_pango": "PanoramaTextServices001",
        "v8system": "Source2V8System001",
        "particles": "ParticleSystemMgr003",
        "panoramauiclient": "PanoramaUIClient001",
        "localize": "Localize_001",
        "scenesystem": "SceneUtils_001",
    }
    if "navsystem" in files:
        startup_services["server"] = (
            "Source2ServerConfig001 Source2GameClients001 Source2GameEntities001"
        )
    for name, keys in startup_services.items():
        for key in keys.split():
            if key not in host.interfaces:
                request(name, key)
    if "navsystem" in files:
        cfg = host.interfaces["Source2ServerConfig001"]
        owner = invoke(cfg, 2, P, (S, b"GameConfigServerV001"))
        require(
            owner
            and owner + 8 == cfg
            and ptr(owner) == modules.server.config_owner_type,
            "GameConfigServerV001",
        )
        host.interfaces["GameConfigServerV001"] = owner
        host.roots["GameConfigServerV001"] = "server"
    return modules


def configure(host, modules, files, registered_configs, init):
    base = modules["engine2"]._handle
    for name in (
        "engine2",
        "networksystem",
        "scenefilecache",
        "vphysics2",
        "host",
        "client",
        "server",
        *(["navsystem"] if "navsystem" in modules else []),
        "pulse_system",
        "particles",
    ):
        lib = modules[name]
        if name not in host.modules and hasattr(lib, "InstallSchemaBindings"):
            require(
                F(B, S, P)(("InstallSchemaBindings", lib))(
                    b"SchemaSystem_001", host.interfaces["SchemaSystem_001"]
                ),
                "schema " + name,
            )
    nbase = modules["networksystem"]._handle
    timing = C.CDLL(str(files["steamnetworkingsockets"]))
    modules["steamnetworkingsockets"] = timing
    loadclock = F(P)(("SteamNetworkingUtils_LibV4", timing))
    official = loadclock()
    require(official and loadclock() == official, "network timing API missing")
    before = invoke(official, 12, C.c_int64)
    after = invoke(official, 12, C.c_int64)
    require(0 < before <= after, "engine timing service failed")
    clockref = P.from_address(nbase + 0x2A5780)
    require(not clockref.value, "timing service conflict")
    clockref.value = official
    registered_configs.append((clockref, official))
    init("Source2ClientConfig001")
    init("HostUtils001")
    for slot, k, mod, layout in [
        (0x8B72B0, "Source2ClientConfig001", "client", modules.client.config_type),
        (0x8B72B8, "Source2ServerConfig001", "server", modules.server.config_type),
    ]:
        ref = host.interfaces[k]
        require(
            ptr(ref) == layout
            and Factory(("CreateInterface", modules[mod]))(k.encode(), None) == ref,
            "configuration owner",
        )
        field = P.from_address(base + slot)
        require(not field.value, "engine already configured")
        field.value = ref
        registered_configs.append((field, ref))
    init("SplitScreenService_001")
    host.invoke(
        "VFileSystem017",
        31,
        None,
        (S, str(Path.cwd()).encode()),
        (S, b"MOD"),
        (I, 0),
        (I, 2),
        (I, 0),
    )


def connect_steam(host, dll, modinfo, modules, files, connect):
    tier = host.modules["tier0"]
    steam_file = dll.parent / "steam_appid.txt"
    app_id = int((modinfo.get("appID") or modinfo["AppID"]).strip())
    require(
        steam_file.is_file()
        and steam_file.read_text("ascii").removesuffix("\0").strip() == str(app_id)
        and app_id == 1422450,
        "installed game identity mismatch",
    )
    require(
        not os.getenv("SteamAppId") or os.getenv("SteamAppId") == str(app_id),
        "unexpected ambient app id",
    )
    working = Path.cwd()
    try:
        os.chdir(dll.parent)
        connect("Source2Client002")
    finally:
        os.chdir(working)
    steam_module = C.CDLL(str(files["steam_api64"]))
    modules["steam_api64"] = steam_module
    apps = F(P)(("SteamAPI_SteamApps_v008", steam_module))()
    utils = F(P)(("SteamAPI_SteamUtils_v010", steam_module))()
    steam_id = (
        F(C.c_uint32, P)(("SteamAPI_ISteamUtils_GetAppID", steam_module))(utils)
        if utils
        else None
    )
    owned = bool(
        apps
        and steam_id == app_id
        and F(B, P, C.c_uint32)(("SteamAPI_ISteamApps_BIsSubscribedApp", steam_module))(
            apps, app_id
        )
    )
    require(owned, "Steam has not confirmed the installed game")
    lv = F(I, P, S, I)(("?GetInt@KeyValues@@QEBAHPEBDH@Z", tier))(
        host.application.config[18], b"Engine2/LvConfig", -1
    )
    require(lv in (-1, 0, 1), "unsupported game configuration for offline playback")
    content = bool(
        apps
        and lv != 0
        and F(B, P)(("SteamAPI_ISteamApps_BIsLowViolence", steam_module))(apps)
    )
    if content:
        raise RuntimeError("extra content mount required for this installation")
    host.application.config[47] = content


def start_ui(host, modules, base, connect, init):
    ui = host.interfaces["PanoramaUIEngine001"]
    require(not invoke(ui, 13, P), "duplicate UI engine")
    fs = host.interfaces["VFileSystem017"]
    require(ptr(base + 0x62F618) == fs, "unexpected filesystem root")

    def search_roots_size(key):
        paths = (C.c_uint32 * 52)()
        paths[1] = 0xC00000C8
        invoke(fs, 43, None, (S, key), (I, 0), (P, C.addressof(paths)), (I, -1))
        return paths[0] & 0x3FFFFFFF

    roots = search_roots_size(b"ADDONS")
    require(roots == 0, "extra addons unsupported")
    addon_total = F(I, P, P, I)(lambda owner, out, count: roots)
    host.application.table[38] = C.cast(addon_total, P).value
    addon_handler = F(P, P, S)(base + 0x196BC0)
    host.application.table[42] = C.cast(addon_handler, P).value
    host.application.callbacks.extend([addon_total, addon_handler])
    uiapp = host.interfaces["PanoramaUIClient001"]
    connect("PanoramaUIClient001")
    init("PanoramaUIClient001")
    mgr = host.interfaces["EngineServiceMgr001"]
    surface = invoke(mgr, 18, P)
    require(not surface, "not a windowless renderer")
    ui_engine = invoke(
        uiapp,
        11,
        P,
        (S, host.application.config[20]),
        (P, surface),
        (B, False),
        (B, True),
    )
    require(
        ui_engine
        and invoke(ui, 13, P) == ui_engine
        and ptr(modules.panoramauiclient.ui_engine) == ui_engine,
        "no UI object",
    )
    return ui_engine


def bind_pipeline(host, modules, base, surface, ui_engine, init):
    client_api = modules.client
    uiapp = host.interfaces["PanoramaUIClient001"]
    mgr = host.interfaces["EngineServiceMgr001"]
    gpu = host.interfaces["RenderDevice003"]
    config = host.interfaces["Source2ClientConfig001"]
    chain, desc = surface.chain, surface.description
    require(
        ptr(ui_engine) == modules.panorama.engine_type and invoke(ui_engine, 92, P),
        "UI engine not ready",
    )
    require(not ptr(client_api.panorama_engine), "UI client already registered")
    F(None, P)(client_api.bind_panorama)(ui_engine)
    require(ptr(client_api.panorama_client) == uiapp, "missing client UI service")
    init("Source2Client002")
    rend = host.interfaces["RenderService_001"]
    su = host.interfaces["SceneUtils_001"]
    require(
        ptr(client_api.scene_utils) == su
        and ptr(base + 0x62F740) == su
        and rend == base + 0x8B4670,
        "renderer configuration",
    )
    cfg_token = I(0)
    require(
        invoke(config, 13, P, (P, C.addressof(cfg_token))) == C.addressof(cfg_token),
        "configuration key",
    )
    require(invoke(su, 26, P, (I, cfg_token.value)), "client pipeline not present")
    F(None, P)(base + 0x1E63C0)(rend)
    primary = invoke(su, 26, P, (I, 0x42A7ED89))
    require(
        primary and I.from_address(rend + 0x1A8).value == cfg_token.value,
        "missing configured game pipeline",
    )
    require(
        invoke(mgr, 19, P) == chain
        and ptr(client_api.render_device) == gpu
        and ptr(client_api.scene_system) == host.interfaces["SceneSystem_002"],
        "surface services",
    )
    invoke(config, 12, None, (P, chain), (P, C.addressof(desc)))
    pipeline = invoke(invoke(su, 26, P, (I, cfg_token.value)), 5, S)
    require(pipeline == b"Citadel", "Expected the installed Citadel renderer")
    return primary


def start_loop(host, modules, startup, ui_engine, surface):
    client_api = modules.client
    width, height = surface.width, surface.height
    for group in (b"GameStartup",):
        h = host.invoke(
            rs,
            20,
            P,
            (S, group),
            (C.c_ubyte, 1),
            (S, b"ReplayLab startup"),
            (C.c_ubyte, 255),
        )
        require(h, "resource group not registered")
        startup.append(h)
        host.invoke(rs, 27, None, (P, h))
        host.invoke(rs, 14, None)
    require(ptr(client_api.startup), "game startup missing on client")
    subclasses = ptr(client_api.subclass_system)
    require(
        subclasses and ptr(subclasses) == client_api.subclass_system_type,
        "subclass registry missing",
    )
    if not B.from_address(subclasses + 0x182).value:
        invoke(subclasses, 3, None)
        host.invoke(rs, 14, None)
    require(B.from_address(subclasses + 0x182).value, "Missing entity definitions")
    clientui = host.interfaces["Source2ClientUI001"]
    require(ptr(clientui) == client_api.client_ui_type, "invalid client UI")
    require(
        ptr(client_api.panorama_engine) in (None, ui_engine)
        and not ptr(client_api.panels),
        "unexpected prior UI",
    )
    if not ptr(client_api.panorama_engine):
        F(None, P)(client_api.bind_panorama)(ui_engine)
    ui_service = host.interfaces["GameUIService_001"]
    root_name = S(client_api.ui_root).value
    layout = S(client_api.ui_layout).value
    require(
        root_name == b"CitadelHudRoot"
        and layout == b"file://{resources}/layout/base_hud.xml",
        "game HUD layout changed",
    )
    stack = invoke(ui_service, 30, P, (I, 3))
    window = invoke(
        ui_engine,
        9,
        P,
        (I, 0),
        (I, 0),
        (I, width),
        (I, height),
        (B, False),
        (B, False),
        (B, True),
        (S, root_name),
        (P, stack),
    )
    require(
        window and ptr(window) == modules.panorama.window_type,
        "HUD overlay target failed",
    )
    invoke(window, 52, None, (I, 1002))
    invoke(window, 47, None, (B, True))
    invoke(window, 45, None, (B, False))
    hudroot = invoke(
        ui_service, 33, P, (S, root_name), (P, window), (B, True), (B, True)
    )
    require(hudroot and ptr(hudroot + 8), "HUD panel missing")
    inner = ptr(hudroot + 8)
    invoke(invoke(inner, 71, P), 38, None, (I, 0))
    loaded = invoke(inner, 15, B, (S, layout), (B, False))
    require(loaded and ptr(client_api.panels), "Missing client panels")
    loop_factory = client_api.loop_factory
    require(
        ptr(loop_factory) == client_api.loop_factory_type
        and not ptr(client_api.loop_delegate),
        "unexpected loop owner",
    )
    require(
        ptr(client_api.loop_dependency)
        and ptr(client_api.physics)
        and ptr(client_api.loop_service),
        "client static deps",
    )
    loop = invoke(loop_factory, 2, P)
    require(
        loop
        and ptr(loop) == client_api.loop_type
        and ptr(loop + 16) == client_api.loop_delegate_type,
        "loop class mismatch",
    )
    require(ptr(client_api.loop_delegate) == loop + 16, "loop registration failed")
    return loop_factory, loop


@dataclass(frozen=True)
class Runtime:
    host: Host
    modules: Libraries
    surface: Surface
    loop: int
    pipeline: int

    @property
    def base(self):
        return self.modules["engine2"]._handle

    @property
    def client(self):
        return self.modules.client


@contextmanager
def client_session(host, game, files, layout, sdl, tier, width, height):
    objects = []
    ready = []
    registered_configs = []
    startup = []
    surface = None
    loop = None
    practice = "navsystem" in files
    sv_active = False
    native_ui_started = False
    modules = bind_services(host, files, layout)
    base = modules["engine2"]._handle
    client_api = modules.client
    dll = files["engine2"]

    def connect(key):
        obj = host.interfaces[key]
        require(invoke(obj, 0, B, (Factory, host.factory)), "Unable to connect " + key)
        objects.append((key, obj))

    def init(key):
        obj = host.interfaces[key]
        require(invoke(obj, 3, I) == 1, "init failed " + key)
        ready.append((key, obj))

    try:
        for directory in (game / "citadel", game / "core"):
            host.invoke(
                "VFileSystem017",
                31,
                None,
                (S, str(directory).encode()),
                (S, b"GAME"),
                (I, 1),
                (I, 2),
                (I, 0),
            )
        if practice:
            host.invoke(
                "VFileSystem017",
                31,
                None,
                (S, str(game / "citadel/pak01.vpk").encode()),
                (S, b"MOD"),
                (I, 1),
                (I, 2),
                (I, 0),
            )
            file = host.invoke(
                "VFileSystem017",
                13,
                P,
                (S, b"scripts/items/items_game.txt"),
                (S, b"rb"),
                (S, b"MOD"),
            )
            require(file, "mounted item definitions missing")
            host.invoke("VFileSystem017", 14, None, (P, file))
        connect("SoundSystem001")
        connect("SoundOpSystem001")
        connect("Source2ClientConfig001")
        connect("HostUtils001")
        for key in [
            "SceneFileCache002",
            "ResponseRulesCache001",
            "VPhysics2_Interface_001",
            "Source2V8System001",
            "PanoramaTextServices001",
            "Localize_001",
            "PanoramaUIEngine001",
            "IPulseSystem_001",
            "ParticleSystemMgr003",
            *(
                ["NavSystem001", "Source2ServerConfig001"]
                if practice
                else ["ServerToolsInfo_001"]
            ),
            "EntitySubclassUtilsV001",
            "NetworkSystemVersion001",
        ]:
            connect(key)
        modinfo = dict(
            l.strip().split("=", 1)
            for l in (game / "citadel/steam.inf").read_text().splitlines()
            if "=" in l
        )
        modname = C.create_string_buffer(modinfo["ProductName"].encode("ascii"))
        host.application.config[27] = C.addressof(modname)
        connect("RenderService_001")
        connect("SplitScreenService_001")
        connect("NetworkService_001")
        connect("NetworkServerService_001")
        connect("NetworkClientService_001")
        configure(host, modules, files, registered_configs, init)
        init("IPulseSystem_001")
        init("ParticleSystemMgr003")
        if practice:
            init("EntitySubclassUtilsV001")
            init("Source2ServerConfig001")
            init("NavSystem001")
        else:
            init("ServerToolsInfo_001")
            init("EntitySubclassUtilsV001")
            sv = modules.server
            svfactory = sv.subclass_factory
            require(
                ptr(svfactory + 0x18) == sv.subclass_system
                and ptr(sv.subclass_system) == sv.subclass_system_type,
                "subclass owner mismatch",
            )
            require(not ptr(sv.subclass_registry), "subclasses double-start")
            invoke(svfactory, 6, None)
            require(invoke(svfactory, 0, B), "server entity subclasses")
            sv_active = True
            require(ptr(sv.subclass_registry), "subclass registry failed")
        init("NetworkService_001")
        init("NetworkServerService_001")
        init("NetworkClientService_001")
        for dep in [
            "SceneFileCache002",
            "ResponseRulesCache001",
            "VPhysics2_Interface_001",
        ]:
            init(dep)
        init("Source2V8System001")
        init("PanoramaTextServices001")
        init("Localize_001")
        init("PanoramaUIEngine001")
        ui_engine = start_ui(host, modules, base, connect, init)
        native_ui_started = True
        surface = open_surface(host, sdl, tier, base, width, height)
        init("RenderService_001")
        connect_steam(host, dll, modinfo, modules, files, connect)
        if practice:
            sv = modules.server
            require(
                not ptr(sv.startup_objects) and not integer(sv.startup_count),
                "Previous server entity system",
            )
            connect("Source2Server001")
            require(
                ptr(sv.config_owner) == host.interfaces["GameConfigServerV001"],
                "Server config registration failed",
            )
            init("Source2Server001")
            require(
                ptr(sv.entities) and ptr(sv.subclass_registry),
                "Server initialization failed",
            )
            for slot, key in [
                (0x62F818, "Source2GameClients001"),
                (0x62F820, "Source2GameEntities001"),
            ]:
                require(
                    ptr(base + slot) == host.interfaces[key],
                    "Server components not registered",
                )
        primary = bind_pipeline(host, modules, base, surface, ui_engine, init)
        loop_factory, loop = start_loop(host, modules, startup, ui_engine, surface)
        yield Runtime(host, modules, surface, loop, primary)
    finally:
        if loop and I.from_address(loop + 0x468).value:
            require(ptr(client_api.loop_state), "missing loop service")
            invoke(loop, 1, None)
        ready.sort(key=lambda t: 1 if t[0] == "NetworkClientService_001" else 0)
        for k, obj in ready[::-1]:
            invoke(obj, 5, None)
        for k, obj in ready[::-1]:
            if k == "Source2Client002":
                for h in startup[::-1]:
                    host.invoke(rs, 25, None, (P, h))
                host.invoke(rs, 14, None)
            if k == "EntitySubclassUtilsV001" and sv_active:
                invoke(svfactory, 2, None)
            if k == "PanoramaUIClient001" and native_ui_started:
                invoke(obj, 12, None)
            invoke(obj, 4, None)
            if k == "NetworkClientService_001" and loop:
                invoke(loop_factory, 3, None, (P, loop))
        if surface:
            close_surface(surface, host, sdl, base)
        for field, ref in registered_configs:
            require(field.value == ref, "config identity changed")
            field.value = None
        for k, obj in objects[::-1]:
            invoke(obj, 1, None)


@contextmanager
def open_client(game: Path, width: int, height: int, *, practice=False):
    profile, files, layout = game_files(game, practice=practice)
    C.windll.kernel32.SetErrorMode(0x8003)
    with os.add_dll_directory(str(files["engine2"].parent)):
        sdl = C.CDLL(str(files["SDL3"]))
        tier = C.CDLL(str(files["tier0"]))
        require(
            F(P)(("Plat_LoadSDL", tier))()
            and sdl._handle == F(P)(("Plat_GetModuleSDL", tier))(),
            "SDL3 unavailable",
        )
        host = Host(game, profile)
        try:
            host.initialize([p for p in paths if "shaders" not in p])
            protect_mt(ptr(host.interfaces["RenderDevice003"] + 0x1F1 * 8))
            with client_session(
                host, game, files, layout, sdl, tier, width, height
            ) as runtime:
                yield runtime
        finally:
            host.finish()
