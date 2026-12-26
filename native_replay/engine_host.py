"""Isolated Windows adapter to the installed Source 2 component factories."""

import ctypes as C
import hashlib
import json
import os
import struct
import zlib
from contextlib import contextmanager
from pathlib import Path

I = C.c_int
P = C.c_void_p
S = C.c_char_p
F = C.CFUNCTYPE
Factory = F(P, S, C.POINTER(I))


class Pair(C.Structure):
    _fields_ = [("module", S), ("interface", S)]


def note(action, **record):
    print(json.dumps({"event": action, **record}), flush=True)


def require(cond, why):
    if not cond:
        raise ValueError(why)


u64 = C.c_uint64
ui = C.c_uint32
rs = "ResourceSystem013"
ss = "SceneSystem_002"
gpu = "RenderDevice003"
vd = "view"


def ptr(a):
    return P, C.addressof(a)


def sha(path):
    with open(path, "rb") as f:
        return hashlib.file_digest(f, "sha256").hexdigest()


class ToolApplication:
    """Supply game-root metadata to the engine subsystems of this standalone tool."""

    def __init__(self):

        self.callbacks = []
        self.table = (P * 63)()
        self.object = P(C.addressof(self.table))
        self.config = {18: None, 20: None, 21: None, 22: True, 23: False, 25: False, 35: 0}
        for slot in range(len(self.table)):
            fn = F(P, P)(self.access(slot))
            self.callbacks.append(fn)
            self.table[slot] = C.cast(fn, P).value

    def access(self, slot):
        def read(this):
            if slot in self.config:
                return self.config[slot]
            note("unsupported_requirement", slot=slot)
            os._exit(35)

        return read


dev = "RenderDeviceMgr001"


class RenderSetup:
    def __init__(self, host):
        self.host = host
        self.setup = F(C.c_bool, P)(self.create)
        self.table = (P * 1)(C.cast(self.setup, P).value)
        self.object = P(C.addressof(self.table))
        self.done = False

    def create(self, this):
        app = self.host
        try:
            require(not self.done, "Duplicate render initialization")
            count = app.invoke(dev, 12, I)
            require(0 < count <= 16, "No usable adapters")
            cards = []
            adapter_names = []
            for n in range(count):
                info = C.create_string_buffer(0x2C8)
                app.invoke(dev, 13, None, (I, n), (P, C.addressof(info)))
                vendor = int.from_bytes(info.raw[0x200:0x204], "little")
                adapter_names.append(info.value[:100].decode("utf-8", "replace"))
                note(
                    "adapter",
                    ordinal=n,
                    vendor=hex(vendor),
                    name=adapter_names[n],
                )
                cards.append(vendor)
            index = cards.index(0x10DE) if 0x10DE in cards else 0
            app.adapter = index
            app.adapter_name = adapter_names[index]
            handle = app.invoke(dev, 18, P, (I, index), (C.c_uint, 0), (I, 0))
            require(handle, "CreateDevice did not return a factory")
            self.factory = Factory(handle)
            for name in ("RenderDevice003", "RenderHardwareConfig002"):
                status = I(-1)
                iface = self.factory(name.encode(), C.byref(status))
                require(iface and status.value == 0, "No " + name)
                app.interfaces[name] = iface
                app.roots[name] = "rendersystemdx11"
                for key in app.connected:
                    app.invoke(key, 8, None, (Factory, app.factory), (S, name.encode("ascii")))
            self.done = True
            return True
        except Exception as e:
            note("configuration_error", reason=str(e))
            return False


def game_config(app):
    tier = app.modules["tier0"]
    path = app.game / "citadel" / "gameinfo.gi"
    data = path.read_bytes()
    require(len(data) > 100 and b"citadel" in data, "No game configuration")
    kv = F(P, S, S, P)(("?FromString@KeyValues@@SAPEAV1@PEBD0PEAPEBD@Z", tier))(
        b"GameInfo", b"", None
    )
    require(kv, "KeyValues service")
    parse = F(C.c_bool, P, S, S, P, S, P, P, P, S)(
        (
            "?LoadFromBuffer@KeyValues@@QEAA_NPEBD0PEAVIFileSystem@@0P6A_N0PEAX@ZPEAVIKeyValuesErrorSpew@@20@Z",
            tier,
        )
    )
    success = parse(
        kv, b"gameinfo.gi", data, app.interfaces["VFileSystem017"], b"GAME", None, None, None, None
    )
    require(success, "Game configuration failed to load")
    num = F(I, P, S, I)(("?GetInt@KeyValues@@QEBAHPEBDH@Z", tier))
    find = F(P, P, S)(("?FindKey@KeyValues@@QEBAPEBV1@PEBD@Z", tier))
    require(
        num(kv, b"nomodels", -1) == 1
        and find(kv, b"WorldRenderer")
        and find(kv, b"MaterialSystem2")
        and find(kv, b"FileSystem"),
        "Incorrect game configuration",
    )
    app.application.config[18] = kv
    note("gameinfo", length=len(data), sha=hashlib.sha256(data).hexdigest())


paths = [
    "citadel/maps/dl_midtown.vpk",
    "citadel/pak01_dir.vpk",
    "citadel/shaders_pc_dir.vpk",
    "core/pak01_dir.vpk",
    "core/shaders_pc_dir.vpk",
]


def mount(app, packages):
    require(
        list(packages) == [path for path in paths if "shaders" not in path],
        "Mismatched package order",
    )
    base = app.game
    for name in paths:
        path = base / name
        require(path.is_file(), "Missing " + name)
        app.invoke(
            "VFileSystem017",
            31,
            None,
            (S, str(path).replace("_dir.vpk", ".vpk").encode()),
            (S, b"GAME"),
            (I, 1),
            (I, 2),
            (I, 0),
        )
        note("mount", package=name)


def load_hash(app, name, buf):
    require(
        name.endswith("_c")
        and not Path(name).is_absolute()
        and ".." not in name
        and ":" not in name
        and not name.startswith(("/", "\\")),
        "Bad compiled resource name",
    )
    f = app.invoke("VFileSystem017", 13, P, (S, name.encode("ascii")), (S, b"rb"), (S, b"GAME"))
    if not f:
        raise ValueError("No mounted resource " + name)
    try:
        h = hashlib.sha256()
        crc = 0
        total = 0
        while True:
            n = app.invoke("VFileSystem017", 11, I, (P, C.addressof(buf)), (I, len(buf)), (P, f))
            require(0 <= n <= len(buf), "Bad file read")
            if not n:
                break
            data = memoryview(buf)[:n]
            h.update(data)
            crc = zlib.crc32(data, crc)
            total += n
            require(total < 500000000, "File size outside checks")
        return total, crc, h.hexdigest()
    finally:
        app.invoke("VFileSystem017", 14, None, (P, f))


def validate_game(game):
    profile = json.loads(Path(__file__).with_name("profile.json").read_bytes())
    require(os.name == "nt" and C.sizeof(P) == 8, "The native renderer requires Windows x64")
    require(profile["revision"] == 1, "Unsupported host profile")
    root = game / "bin" / "win64"
    for name, digest in profile["modules"].items():
        require(
            sha(root / (name + ".dll")) == digest,
            f"Unverified engine module {name}.dll. A compatible native profile is required.",
        )
    return profile


class Host:
    def __init__(self, game, profile):
        self.game = game
        self.profile = profile
        self.modules = {}
        self.interfaces = {}
        self.roots = {}
        self.tables = {}
        self.connected = []
        self.started = []
        self.buffers = []
        self.application = ToolApplication()
        self.lookup = F(P, P, S, S, I)(self.obtain_loaded)
        self.application.table[13] = C.cast(self.lookup, P).value
        self.setup = RenderSetup(self)
        self.factory = Factory(self.resolve)

    def obtain_loaded(self, this, module, interface, mode):
        key = interface.decode("ascii")
        return (
            self.interfaces.get(key)
            if self.roots.get(key) == module.decode("ascii").removesuffix(".dll")
            else None
        )

    def resolve(self, raw, rc):
        if raw == b"VRenderDeviceSetupV001":
            obj = C.addressof(self.setup.object)
        elif raw == b"VApplication001":
            obj = C.addressof(self.application.object)
        else:
            obj = self.interfaces.get(raw.decode("ascii"))
        if rc:
            rc[0] = 0 if obj else 1
        return obj

    def obtain(self, name, key):
        if name not in self.modules:
            path = self.game / "bin" / "win64" / (name + ".dll")
            require(
                sha(path) == self.profile["modules"][name], "Build changed while loading " + name
            )
            self.modules[name] = C.CDLL(str(path))
        factory = Factory(("CreateInterface", self.modules[name]))
        status = I(-1)
        obj = factory(key.encode("ascii"), C.byref(status))
        require(obj and status.value == 0, "No " + key)
        self.interfaces[key] = obj
        self.roots[key] = name

    def verify_table(self, key, table):
        module, slots, expected = self.profile["layouts"][key]
        base = self.modules[module]._handle
        methods = {slot: P.from_address(table + 8 * slot).value for slot in slots}
        signature = b"".join(struct.pack("<II", i, addr - base) for i, addr in methods.items())
        require(
            hashlib.sha256(signature).hexdigest() in expected, "Engine interface changed " + key
        )
        self.tables[key, table] = methods
        return methods

    def invoke(self, key, method, result, *args):
        obj = self.interfaces[key]
        table = P.from_address(obj).value
        methods = self.tables.get((key, table)) or self.verify_table(key, table)
        fn = F(result, P, *(t for t, v in args))(methods[method])
        return fn(obj, *(v for t, v in args))

    def connect(self, order):
        for key in order:
            if not self.invoke(key, 0, C.c_bool, (Factory, self.factory)):
                raise ValueError(f"Engine refused {key}")
            self.connected.append(key)

    def start(self, order):
        for key in order:
            status = self.invoke(key, 3, I)
            if status != 1:
                raise ValueError(f"Engine refused {key}")
            self.started.append(key)

    def finish(self):
        for key in self.started[::-1]:
            self.invoke(key, 5, None)
        for key in self.started[::-1]:
            self.invoke(key, 4, None)
        for key in self.connected[::-1]:
            self.invoke(key, 1, None)

    def initialize(self, packages):
        order = self.profile["systems"]
        for key in order:
            self.obtain(self.profile["layouts"][key][0], key)
            require(self.invoke(key, 10, I) == 2, "Build configuration changed " + key)
        for key in order:
            pairs = self.invoke(key, 6, C.POINTER(Pair))
            if not pairs:
                continue
            for i in range(len(order) + 1):
                if not pairs[i].module:
                    break
                name = pairs[i].interface.decode("ascii")
                require(name in self.interfaces, "Unexpected dependency " + name)
            else:
                raise ValueError("Unterminated dependency list")
        for key in ("ResourceHandleUtils001", "ResourceManifestRegistry001"):
            obj = self.invoke(rs, 2, P, (S, key.encode("ascii")))
            require(obj, "Missing " + key)
            self.interfaces[key] = obj
            self.roots[key] = "resourcesystem"
        self.obtain("tier0", "VStringTokenSystem001")
        self.obtain("rendersystemdx11", "RenderUtils_001")
        self.connect(order)
        self.start(order[:4])
        mount(self, packages)
        game_config(self)
        self.start(order[4:5])
        for name, module in self.modules.items():
            if hasattr(module, "InstallSchemaBindings"):
                fn = F(C.c_bool, S, P)(("InstallSchemaBindings", module))
                require(
                    fn(b"SchemaSystem_001", self.interfaces["SchemaSystem_001"]),
                    "Schema failed for " + name,
                )
        self.start(order[5:])
        require(self.setup.done, "Render setup failed")
        note("initialized", systems=len(self.started), adapter=self.adapter)


@contextmanager
def engine(game, packages):
    profile = validate_game(game)
    C.windll.kernel32.SetErrorMode(0x8003)
    with os.add_dll_directory(str(game / "bin" / "win64")):
        host = Host(game, profile)
        try:
            host.initialize(packages)
            yield host
        finally:
            host.finish()
    note("shutdown")
