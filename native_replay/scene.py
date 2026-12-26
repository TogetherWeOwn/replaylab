"""Manage the lifetime of the map, the GPU resource groups and each still camera."""

import ctypes as C
import hashlib
import math
import struct
import time
from array import array
from contextlib import contextmanager
from itertools import compress

from actors import actors
from engine_host import I, P, S, gpu, note, ptr, require, rs, ss, u64, ui, vd
from environment import environment
from layers import MaterialDraws, draw, lighting
from perspective import SNOW_SIZE, Viewport, camera

wr = "WorldRendererMgr001"


class WorldArgs(C.Structure):
    _fields_ = [
        ("map", S),
        ("alternate", S),
        ("owner", P),
        ("listener", P),
        ("group", I),
        ("instance", I),
        ("priority", C.c_uint8),
        ("asynchronous", C.c_bool),
        ("options", C.c_ubyte * 14),
    ]


@contextmanager
def scene(app):
    sw = app.invoke(ss, 46, P, (S, b"ReplayLab"))
    require(sw, "No scene world returned")
    app.interfaces["sw"] = sw
    try:
        require(app.invoke("sw", 10, S) == b"ReplayLab", "Scene world name mismatch")
        yield sw
    finally:
        app.invoke(ss, 20, None, (P, app.interfaces[gpu]), (I, 1))
        app.invoke(ss, 25, None, (C.c_float, 1 / 64))
        app.invoke(ss, 26, C.c_bool)
        app.invoke("sw", 1, None)


@contextmanager
def midtown(app, sw):
    require(C.sizeof(WorldArgs) == 56, "World arguments")
    request = WorldArgs(map=b"dl_midtown", alternate=b"", owner=sw, priority=255)
    world = app.invoke(wr, 11, P, ptr(request))
    require(world, "No world returned")
    app.interfaces["world"] = world
    try:
        require(
            app.invoke("world", 2, C.c_bool)
            and not app.invoke("world", 3, C.c_bool)
            and app.invoke("world", 11, P) == sw,
            "World not ready",
        )
        lo = (C.c_float * 4)()
        hi = (C.c_float * 4)()
        valid = app.invoke("world", 6, C.c_bool, ptr(lo), ptr(hi))
        require(
            valid and all(math.isfinite(a + b) and a < b for a, b in zip(lo[:3], hi[:3])),
            "World bounds missing",
        )
        level = app.invoke(wr, 17, P, (P, world))
        require(level, "No world level attached")
        app.interfaces["level"] = level
        app.invoke("level", 0, None, (P, sw), (I, 0))
        app.invoke("level", 5, None, (I, 0), (I, 1))
        n = app.invoke("sw", 8, I)
        require(n > 0, "Missing map objects")
        note("world", objects=n, minimum=lo[:3], maximum=hi[:3])
        app.invoke("world", 16, None, (C.c_ubyte, 1))
        yield
    finally:
        app.invoke("world", 1, I)


def ready(app, resources, h):
    require(h, "No resource group")
    resources.append(h)
    app.invoke(rs, 27, None, (P, h))
    require(app.invoke(rs, 24, C.c_bool, (P, h)), "Resource group pending")


def wait_resident(app, items):
    pending = list(items)
    for handle in pending:
        if not app.invoke(gpu, 88, C.c_ushort, (P, handle)) & 1:
            app.invoke(gpu, 85, None, (P, handle), (I, 2048))
    end = time.monotonic() + 25
    while pending and time.monotonic() < end:
        for i in range(10):
            app.invoke(rs, 14, None)
        app.invoke(gpu, 17, None)
        pending = [b for b in pending if not app.invoke(gpu, 88, C.c_ushort, (P, b)) & 1]
    require(not pending, "GPU texture streaming incomplete")
    note("resident", textures=len(items))


def texture_batch(app, resources, paths):
    require(len(paths) > 0 and all(p.endswith(".vtex_c") for p in paths), "Invalid texture list")
    names = [k[:-2].encode("ascii") for k in paths]
    entries = (S * len(names))(*names)
    desc = C.create_string_buffer(0x38)
    marker = S(b"ReplayLab textures")
    struct.pack_into(
        "<I4xQBB6xQB", desc, 0, len(entries), C.addressof(entries), 0, 0, C.cast(marker, P).value, 0
    )

    h = app.invoke(rs, 22, P, ptr(desc))
    ready(app, resources, h)
    count = I.from_address(h + 0x10).value
    root = P.from_address(h + 0x18).value
    note("tex_root", n=count, total=len(names))
    require(root and count == len(names), "Texture count")
    refs = (P * count).from_address(root)
    files = {}
    for b in refs:
        require(
            b and app.invoke(rs, 36, u64, (P, b)) == int.from_bytes(b"vtex", "little"),
            "Texture resource",
        )
        name = S.from_address(P.from_address(b + 8).value).value

        require(
            P.from_address(b).value and app.invoke(rs, 49, I, (P, b)) == 3,
            "GPU texture missing " + name.decode(),
        )
        files[b] = name
    require(set(files.values()) == set(names), "Unexpected resource names")
    wait_resident(app, files)


@contextmanager
def load_map(app, textures, entities, files):
    require(not hasattr(app, "draws"), "A fresh renderer is required")
    app.draws = MaterialDraws(app)
    resources = []
    try:
        for group in [b"GameStartup", b"GpuLightBinnerManifest"]:
            h = app.invoke(
                rs, 20, P, (S, group), (C.c_ubyte, 1), (S, b"ReplayLab startup"), (C.c_ubyte, 255)
            )
            ready(app, resources, h)
        bind = P.from_address(app.interfaces[ss] + 0x2F08).value
        require(bind and P.from_address(bind).value, "Skin material absent")
        with scene(app) as sw, midtown(app, sw):
            texture_batch(app, resources, textures)
            with lighting(app), environment(app, entities, files):
                wait_resident(app, app.lightmaps.values())
                if app.fog:
                    wait_resident(app, [app.env["CubeMapFogTexture"]])
                yield
    finally:
        for cb in app.buffers:
            app.invoke(gpu, 69, None, (P, cb))
        for h in reversed(resources):
            app.invoke(rs, 25, None, (P, h))


def update(app):
    app.invoke(rs, 14, None)
    app.invoke(ss, 76, None, (I, 1))


@contextmanager
def at_tick(app, rows, assets, props=()):
    app.backdrop_view = None
    with actors(app, rows, assets, props) as placed:
        app.invoke(wr, 32, None)
        update(app)
        wait_resident(
            app,
            [
                app.env[key]
                for key in (
                    "lightprobetexture",
                    "lightprobetexture_dlshd",
                    "cubemaptexture",
                    "BRDFLookup",
                    "BlueNoise",
                )
            ],
        )
        try:
            yield placed
        finally:
            app.invoke(ss, 26, C.c_bool)


class ReadbackError(RuntimeError):
    pass


def surface(app, texture, width, height, fmt):
    out = P()
    result = app.invoke("view", 45, P, ptr(out), (u64, texture))
    require(result == C.addressof(out) and out.value, "Missing texture")
    rect = (I * 4)(0, 0, width, height)
    pitch = width * (4 if fmt == 17 else 8)
    buf = (C.c_ubyte * (pitch * height))()
    C.memset(C.addressof(buf), 0x6D, C.sizeof(buf))
    ok = app.invoke(
        gpu,
        74,
        C.c_bool,
        (P, out.value),
        ptr(rect),
        (I, 0),
        (I, 0),
        ptr(rect),
        ptr(buf),
        (I, fmt),
        (I, pitch),
    )
    if not ok:
        raise ReadbackError("Surface readback")
    raw = bytes(buf)
    if raw == b"\x6d" * len(raw):
        raise ReadbackError("Empty surface")
    return raw


class Backdrop:
    """Static, single-sided black portals drawn with the core range shader."""

    def __init__(self, ranges, color, width, height):
        size = width * height
        require(len(ranges) == size * 4 and len(color) == size * 8, "Backdrop size")
        self.indices = array("I", compress(range(size), memoryview(ranges).cast("I")))
        self.depth = array("f")
        self.color = array("Q")
        distances = memoryview(ranges).cast("f")
        pixels = memoryview(color).cast("Q")
        # Opaque black in RGBA16F has one nonzero byte. The per-index check
        # below accounts for every such byte, including at the frame edges.
        require(
            color.count(b"\0") == len(color) - len(self.indices),
            "Backdrop coverage changed",
        )
        # The core shader writes Euclidean range. Our fly camera projects 4 / view_z.
        focal = width * 0.375
        for i in self.indices:
            y, x = divmod(i, width)
            length = math.hypot((x + 0.5 - width / 2) / focal, (y + 0.5 - height / 2) / focal, 1)
            require(
                pixels[i] == 0x3C00000000000000 and math.isfinite(distances[i]) and distances[i] > 0,
                "Invalid core surface",
            )
            z = 4 * length / distances[i]
            require(0 < z <= 1.00001, "Invalid backdrop depth")
            self.depth.append(min(z, 1))
            self.color.append(pixels[i])

    def resolve(self, rgb, depth):
        src = memoryview(depth).cast("f")
        out = shade = None
        for n, i in enumerate(self.indices):
            if self.depth[n] <= src[i * 2]:
                continue
            if out is None:
                out = bytearray(depth)
                dst = memoryview(out).cast("f")
                if rgb is not None:
                    shade = bytearray(rgb)
                    pixel = memoryview(shade).cast("Q")
            dst[i * 2] = self.depth[n]
            if shade is not None:
                pixel[i] = self.color[n]
        return (rgb if shade is None else bytes(shade), depth if out is None else bytes(out))


def snow_receipt(previous, roof, ground, pixels):
    # The second word is stencil and padding. Only depth controls coverage.
    def measure(raw, size, require_coverage):
        require(len(raw) == size * 8, "Snow depth size")
        depth = array("I", raw)[::2]
        if previous["state"] == "inactive":
            peak = max(depth)
            require(peak <= 0x3F800000 and (peak or not require_coverage), "Invalid snow depth")
        return hashlib.sha256(depth).hexdigest()

    top = measure(roof, SNOW_SIZE * SNOW_SIZE, True)
    surface = measure(ground, pixels, False)
    if previous["state"] == "inactive":
        return dict(state="active", depth_sha256=top, surface_sha256=surface, stable=True)
    if top != previous["depth_sha256"] or surface != previous["surface_sha256"]:
        return {**previous, "stable": False}
    return previous


def frame(app, row, w, h, with_color=True):
    camera_id = (w, h, tuple(row["position"]), tuple(row["angles"]))
    if getattr(app, "backdrop_view", None) != camera_id:
        app.backdrop_view = camera_id
        app.snow_receipt = dict(state="inactive")
        app.backdrop = None
    app.backdrop_targets = None
    app.invoke(ss, 61, None, (I, w), (I, h))
    vp = Viewport(1, 0, 0, w, h, 0, 1)
    sw = app.interfaces["sw"]
    cam = camera(row["position"], row["angles"], w, h)
    key = (u64 * 2)()
    app.invoke(ss, 144, None)
    app.invoke("VMaterialSystem2_001", 20, None)
    app.invoke(ss, 26, C.c_bool)
    app.invoke(ss, 20, None, (P, app.interfaces[gpu]), (I, 1))
    try:
        require(app.invoke(ss, 97, P, ptr(key), (I, -1)) == C.addressof(key), "No view key")
        obj = app.invoke(
            ss,
            21,
            P,
            (S, b"ReplayLab camera"),
            ptr(key),
            ptr(cam),
            (P, None),
            (P, sw),
            ptr(vp),
            (P, None),
            (ui, 0x10000),
        )
        require(obj, "No view returned")
        app.interfaces[vd] = obj
        app.invoke(vd, 24, None, (I, 2))
        app.invoke(vd, 65, None, (C.c_float, 0.0))
        exposure = C.c_float(1)
        app.invoke(vd, 27, None, ptr(exposure))
        app.invoke(vd, 48, None, (C.c_ubyte, 1))
        draw(app, vp, row["angles"])
    finally:
        app.invoke(ss, 25, None, (C.c_float, 1 / 64))
        require(app.invoke(ss, 26, C.c_bool), "No frame")
    app.draws.verify()
    passes = ["Deferred Lighting", "Deferred Fogging"] if app.fog else ["Deferred Lighting"]
    require(app.dispatches == passes, f"Unexpected lighting dispatch {app.dispatches}")
    color = surface(app, app.hdr, w, h, 15) if with_color else None
    depth = surface(app, app.depth, w, h, 48)
    if app.snow:
        top = surface(app, app.snow_map, SNOW_SIZE, SNOW_SIZE, 48)
        ground = surface(app, app.snow_ground, w, h, 48)
        app.snow_receipt = snow_receipt(app.snow_receipt, top, ground, w * h)
    if app.backdrop_targets is not None:
        distance, shade = app.backdrop_targets
        app.backdrop = Backdrop(
            surface(app, distance, w, h, 17), surface(app, shade, w, h, 15), w, h
        )
    if app.draws.black:
        require(app.backdrop is not None, "Missing backdrop")
        return app.backdrop.resolve(color, depth)
    return color, depth
