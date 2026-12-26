"""Source 2 geometry, light gathering, deferred materials and skinned forward layers."""

import ctypes as C
import math
import struct
from contextlib import ExitStack, contextmanager
from ctypes import Structure, c_char, c_ubyte, c_uint, c_uint64, c_ulonglong
from typing import NamedTuple

from actors import REPLAY_BODY, REPLAY_OBJECT, resource
from engine_host import F, I, P, S, gpu, ptr, require, ss, u64, ui, vd
from environment import signal
from perspective import (
    SNOW_BOTTOM,
    SNOW_SIZE,
    SNOW_TOP,
    SNOW_WIDTH,
    Viewport,
    camera,
    snow_camera,
)

ms = "VMaterialSystem2_001"


def stringtoken(s):
    data = s.lower().encode("ascii")
    k = 0x5BD1E995

    def mul(x):
        return x * k & 0xFFFFFFFF

    h = len(data) ^ 0x31415926
    while len(data) >= 4:
        a = mul(int.from_bytes(data[:4], "little"))
        h = mul(h) ^ mul(a ^ (a >> 24))
        data = data[4:]
    if data:
        h = mul(h ^ int.from_bytes(data, "little"))
    h = mul(h ^ (h >> 13))
    return h ^ (h >> 15)


# A mesh may mix deferred fragments and forward-only materials. Filtering just
# the whole object also draws its encoded normals onto the single HDR surface.
FORWARD_ONLY = 1 << 20
LEGACY_BLACK = 1 << 21
EXCLUDE_SNOW = 1 << 26
NO_SNOW = stringtoken("NoSnowOcclusion")
BLACK_MATERIAL = b"materials/dev/black_cheap.vmat"
MaterialName = F(S, P)
FORWARD_ATTRIBUTE = stringtoken("ForwardLayerOnly")
DrawFlags = F(ui, P, ui)
MaterialBool = F(C.c_bool, P, P, ui)


class MaterialDraws:
    def __init__(self, app):
        self.app = app
        self.error = None
        self.found = False
        self.black = False
        self.classify = DrawFlags(self.flags)
        app.invoke("MeshSystem001", 37, None, (DrawFlags, self.classify))

    def flags(self, material, flags):
        try:
            if self.error is not None:
                return flags
            table = P.from_address(material).value
            methods = self.app.tables.get(("material", table)) or self.app.verify_table(
                "material", table
            )
            require(not flags & LEGACY_BLACK, "Backdrop flag already in use")
            if MaterialName(methods[0])(material) == BLACK_MATERIAL:
                self.black = True
                return flags | LEGACY_BLACK
            attr = MaterialBool(methods[9])
            value = C.c_bool()
            if attr(material, C.byref(value), NO_SNOW) and value.value:
                flags |= EXCLUDE_SNOW
            if attr(material, C.byref(value), FORWARD_ATTRIBUTE) and value.value:
                self.found = True
                return flags | FORWARD_ONLY
        except BaseException as exc:
            # An exception must never cross the engine's callback boundary.
            self.error = exc
        return flags

    def verify(self):
        if self.error is not None:
            raise ValueError("Material classification failed") from self.error
        require(self.found, "No forward materials classified")


class Mode(Structure):
    _fields_ = [
        ("id", c_uint),
        ("reserved", c_uint),
        ("length", c_uint),
        ("capacity", c_uint),
        ("value", c_char * 128),
    ]

    def __init__(self, name):
        require(len(name) < 128, "Mode name too long")
        super().__init__(
            id=stringtoken(name), length=len(name), capacity=0xC0000080, value=name.encode()
        )


class Layer(Structure):
    _fields_ = [
        ("header", c_ubyte * 0x48),
        ("flags", c_ulonglong),
        ("clear", c_uint),
        ("alignment", c_uint),
        ("color_count", c_uint),
        ("reserved", c_uint),
        ("colors", c_ulonglong * 8),
        ("target_settings", c_uint64),
        ("depth", c_ulonglong),
        ("rest", c_ubyte * (0x480 - 0xB0)),
        ("include", c_ulonglong),
        ("exclude", c_ulonglong),
        ("include_extra", c_uint64),
        ("exclude_extra", c_uint64),
        ("require_draw", c_uint),
        ("pad_draw", c_uint),
        ("exclude_draw", c_uint),
        ("pad_excluded", c_uint),
    ]


require(
    Layer.flags.offset == 0x48
    and Layer.depth.offset == 0xA8
    and Layer.include.offset == 0x480
    and Layer.require_draw.offset == 0x4A0,
    "Layer layout",
)


def layer(app, vp, title, name):
    mode = Mode(name)
    if not name:
        mode.id = 0
    addr = app.invoke(vd, 1, P, (S, title), ptr(vp), ptr(mode))
    require(addr, "Failed creating scene layer")
    return Layer.from_address(addr)


def prepass(app, vp, depth):
    light = layer(app, vp, b"ForwardLightSetup", "")
    light.flags |= 0x100004
    light.include_extra |= 0x1000
    light.exclude |= 0x800000
    app.interfaces["light"] = C.addressof(light)
    app.invoke("light", 6, None, ptr(light))
    surface_depth(app, vp, depth, b"DepthPrepass")
    world_surface(app, vp, depth, b"WorldSurface", app.attachments)
    if app.snow:
        draw_snow(app, vp)


def surface_depth(app, vp, depth, name, exclude=0):
    pre = layer(app, vp, name, "Depth")
    require(pre.depth in (0, 2**64 - 1) and not pre.color_count, "Unexpected depth layer")
    pre.flags |= 0x80004
    pre.clear = 0x300
    pre.depth = depth
    pre.include |= 1
    pre.exclude |= exclude
    pre.exclude_draw |= LEGACY_BLACK


def world_surface(app, vp, depth, name, handles, exclude=0):
    def deferred(title):
        result = layer(app, vp, title, "Deferred")
        result.depth = depth
        result.color_count = len(handles)
        for i, handle in enumerate(handles):
            result.colors[i] = handle
        result.target_settings = 0x100
        return result

    render = deferred(name)
    render.flags |= 0x401000
    render.clear = (1 << render.color_count) - 1
    render.include |= 1
    render.exclude_draw |= LEGACY_BLACK
    render.exclude |= 0x100 | exclude

    # Static markings use the same targets, without clearing the opaque surface.
    overlay = deferred(b"Static World Overlays")
    overlay.flags |= 0x400001
    overlay.include |= 8
    overlay.require_draw |= 0x10
    overlay.exclude_draw |= 4
    app.interfaces["light"] = C.addressof(overlay)
    app.invoke("light", 6, None, ptr(overlay))


def surface_defaults(app):
    defaults = [
        ("SSAO", 0),
        ("g_tDecalShadows", 0),
        ("g_tDamageFlashGradients", 2),
        ("BlueNoise", 21),
        ("FogVolume", 3),
        ("CubeMapFogTexture", 7),
        ("BRDFLookup", 0),
        ("SceneDepth", 0),
    ]
    p = app.invoke(vd, 53, P) + 0x180
    names = (ui * 8).from_address(p)
    for name, i in defaults:
        out = P()
        require(
            app.invoke(ss, 53, P, ptr(out), (I, i)) == C.addressof(out) and out.value,
            "Missing texture",
        )
        if name in getattr(app, "env", {}):
            out.value = app.env[name]
        if name == "SceneDepth":
            require(
                app.invoke(vd, 45, P, ptr(out), (u64, app.depth)) == C.addressof(out) and out.value,
                "No scene depth",
            )
        idx = next(j for j in range(8) if not names[j])
        struct.pack_into(
            "<QiI", (C.c_ubyte * 16).from_address(p + 32 + 16 * idx), 0, out.value, -1, 0
        )
        names[idx] = stringtoken(name)


LIGHT_MATERIAL = "materials/dev/deferred_lighting.vmat"
FOG_MATERIAL = "materials/dev/deferred_fogging.vmat"
NPR_MATERIAL = "materials/dev/npr_dummy.vmat"


class ActorLighting(NamedTuple):
    vectors: dict[int, tuple[float, ...]]
    flags: dict[int, int]


def vector_slots(base, allocate=None):
    """The first eight float4s are inline. The view owns any subsequent four-slot pages."""
    addr, count = base, 8
    link = P.from_address(base + 0xA8)
    seen = {base}
    for _ in range(10):
        for i in range(count):
            yield (
                ui.from_address(addr + 4 * i),
                (C.c_float * 4).from_address(addr + 4 * count + 16 * i),
            )
        if not link.value:
            if allocate is None:
                return
            node = allocate(0x60)
            require(node and node % 16 == 0, "Invalid view attribute allocation")
            C.memset(node, 0, 0x60)
            link.value = node
        require(link.value not in seen and link.value % 16 == 0, "Invalid attribute chain")
        seen.add(link.value)
        addr, count = link.value + 16, 4
        link = P.from_address(link.value)
    raise ValueError("Too many actor lighting attributes")


def actor_lighting(base):
    require(base and base % 8 == 0, "Missing actor lighting material attributes")
    vectors = {}
    for key, value in vector_slots(base):
        if key.value:
            require(
                key.value not in vectors and all(map(math.isfinite, value)),
                "Invalid actor lighting vector",
            )
            vectors[key.value] = tuple(value)
    flags = {}
    require(not P.from_address(base + 0x178).value, "Unsupported actor lighting flags")
    for i, key in enumerate((ui * 12).from_address(base + 0x110)):
        if key:
            require(key not in flags, "Duplicate actor lighting flag")
            flags[key] = ui.from_address(base + 0x140 + i * 4).value
    weight = vectors.get(stringtoken("g_flNPRPrimaryLightCameraWeight"))
    require(weight and 0 <= weight[0] <= 1, "Missing or invalid actor light direction weight")
    require(
        stringtoken("g_vNPRExposureTargets") in vectors
        and all(
            stringtoken(k) in flags
            for k in ("g_bNPRBounceDiffuse", "g_bNPRExposureControl", "g_bNPRRimLighting")
        ),
        "Incomplete actor lighting material",
    )
    return ActorLighting(vectors, flags)


def bind_actor_lighting(target, lighting, yaw, allocate):
    weight = lighting.vectors[stringtoken("g_flNPRPrimaryLightCameraWeight")][0]
    yaw = math.radians(yaw)
    axis = (-math.cos(yaw) * weight, -math.sin(yaw) * weight, 1 - weight)
    length = math.hypot(*axis)
    light = (*[v / length for v in axis], 0.0)
    values = {**lighting.vectors, stringtoken("g_vNPRPrimaryLightDirection"): light}
    slots = (pair for pair in vector_slots(target, allocate) if not pair[0].value)
    for key, value in values.items():
        name, vector = next(slots)
        name.value = key
        vector[:] = value
    names = (ui * 12).from_address(target + 0x110)
    for key, value in lighting.flags.items():
        i = next((i for i, k in enumerate(names) if not k or k == key), None)
        require(i is not None, "Actor flags do not fit view")
        names[i] = key
        ui.from_address(target + 0x140 + i * 4).value = value


def view_constants(fog=None, levels=0):
    buf = C.create_string_buffer(0x1300)
    # Forward materials use culling distances before evaluating fog. A zero-filled
    # disabled volume still evaluates log(0) * 0 for geometry below world height 0.
    struct.pack_into("<2f", buf, 14 * 16, 1.0, 1.0)
    struct.pack_into("<2f", buf, 16 * 16, 1.0e30, -1.0e30)
    if fog:
        require(levels > 0, "Missing sky mip levels")
        span = fog.end - fog.start
        struct.pack_into("<4f", buf, 18 * 16, -fog.start / span, 1 / span, fog.bias, fog.falloff)
        struct.pack_into(
            "<4f", buf, 19 * 16, -fog.height / fog.width, 1 / fog.width, fog.exponent, levels - 1
        )
        struct.pack_into("<2f", buf, 24 * 16, fog.start**2, fog.height)
        struct.pack_into("<4f", buf, 25 * 16, 1, 1, 1, 1)
    else:
        struct.pack_into("<4f", buf, 18 * 16, 1.0, 0.0, 0.0, 1.0)
        struct.pack_into("<4f", buf, 19 * 16, 1.0, 0.0, 1.0, 0.0)
        struct.pack_into("<2f", buf, 24 * 16, 1.0e30, 1.0e30)
    struct.pack_into("<16f", buf, 20 * 16, *[float(i % 5 == 0) for i in range(16)])
    struct.pack_into("<8f", buf, 26 * 16, *[1.0] * 8)
    # The forward pass only applies the material's exposure control when NPR is enabled.
    struct.pack_into("<I", buf, 42 * 16 + 12, 1)
    return buf


def controls(app):
    buf = view_constants(app.fog, app.fog_levels if app.fog else 0)
    cb = app.invoke(gpu, 67, P, (I, 0), (I, C.sizeof(buf)), ptr(buf), (S, b"ReplayLab"))
    require(cb, "No constant settings")
    app.buffers.append(cb)
    p = app.invoke(vd, 53, P) + 0x230
    names = (ui * 4).from_address(p)
    idx = next(j for j in range(4) if not names[j])
    struct.pack_into("<QiI", (C.c_ubyte * 16).from_address(p + 16 + 16 * idx), 0, cb, 0, 0)
    names[idx] = stringtoken("PerViewConstantBufferCitadel_t")


def attrs():
    data = C.create_string_buffer(0x3A0)
    for i in range(8):
        struct.pack_into("<i", data, 0x1A8 + i * 16, -1)
    for i in range(4):
        struct.pack_into("<qq", data, 0x2A8 + i * 24, -1, -1)
    struct.pack_into("<i", data, 0x390, 1)
    return data


LIGHTMAP_CHANNELS = (
    "direct_light_shadows",
    "directional_irradiance_sh2_dc",
    "directional_irradiance_sh2_lum",
)


def baked_buffer(level, textures):
    # The world owns the lightmap textures, channel tokens and normalization constants.
    data = level + 0x150
    count = I.from_address(data + 8).value
    require(
        C.c_ubyte.from_address(data).value == 1
        and 3 <= count <= 8
        and I.from_address(data + 0x50).value == count,
        "Missing or invalid world lightmap table",
    )
    channels = (ui * count).from_address(data + 0x54)
    slots = (P * count).from_address(data + 0x10)
    table = dict(zip(channels, slots))
    require(
        len(table) == count
        and set(textures) == set(LIGHTMAP_CHANNELS)
        and all(v and table.get(stringtoken(k)) == v for k, v in textures.items()),
        "World lightmap disagrees with mounted textures",
    )
    buf = P.from_address(data + 0x78).value
    require(buf, "No baked lighting constants")
    return buf


def variant_key(key, value):
    # Source 2 caches the shader variant by the mixed token and its value.
    mask = (1 << 64) - 1
    x = (key << 32) | value
    x = ((x ^ (x >> 30)) * 0xBF58476D1CE4E5B9) & mask
    x = ((x ^ (x >> 27)) * 0x94D049BB133111EB) & mask
    return x ^ (x >> 31)


def shader_settings(option, surface, textures):
    data = attrs()
    option = stringtoken(option)
    struct.pack_into("<I", data, 0x110, option)
    struct.pack_into("<I", data, 0x140, 1)
    struct.pack_into("<Q", data, 0x388, variant_key(option, 1))
    struct.pack_into("<I", data, 0x180, 0xFBB845F0)
    struct.pack_into("<Qi", data, 0x1A0, surface, -1)
    for i, (name, handle) in enumerate(textures.items(), 1):
        struct.pack_into("<I", data, 0x180 + i * 4, stringtoken(name))
        struct.pack_into("<QiI", data, 0x1A0 + i * 16, handle, -1, 0)
    return data


def light_settings(surface, textures, constants):
    data = shader_settings("D_BAKED_LIGHTING_FROM_LIGHTMAP", surface, textures)
    struct.pack_into("<I", data, 0x230, stringtoken("BakedLightingConstantBuffer_t"))
    struct.pack_into("<QiI", data, 0x240, constants, 0, 0)
    return data


@contextmanager
def lighting(app):
    with ExitStack() as assets:
        def compute_material(path, mode):
            binding = assets.enter_context(resource(app, path))
            app.interfaces["material"] = P.from_address(binding).value
            require(app.invoke("material", 0, S) == path.encode(), "Lighting material name")
            key = ui(mode)
            shader = app.invoke("material", 5, P, ptr(key))
            require(shader, "No compute shader for " + path)
            return shader

        app.lightmaps = {
            name: assets.enter_context(resource(app, f"maps/dl_midtown/lightmaps/{name}.vtex"))
            for name in LIGHTMAP_CHANNELS
        }
        app.baked = baked_buffer(app.interfaces["level"], app.lightmaps)
        style = assets.enter_context(resource(app, NPR_MATERIAL))
        app.interfaces["material"] = P.from_address(style).value
        require(
            app.invoke("material", 0, S) == NPR_MATERIAL.encode(), "Actor lighting material name"
        )
        app.actor_lighting = actor_lighting(app.invoke("material", 7, P))
        app.shader = compute_material(LIGHT_MATERIAL, stringtoken("Deferred"))
        app.fog_shader = compute_material(FOG_MATERIAL, 0)
        app.lights = []
        yield


def bind_slot(addr, i, tag, binding, access):
    p, index = binding
    ui.from_address(addr + 0x260 + 4 * i).value = tag
    u64.from_address(addr + 0x280 + 16 * i).value = p
    I.from_address(addr + 0x288 + 16 * i).value = -1
    ui.from_address(addr + 0x500 + 4 * i).value = tag
    I.from_address(addr + 0x540 + 8 * i).value = index
    I.from_address(addr + 0x544 + 8 * i).value = access


def projection_parameters(angles, w, h):
    # The compute shader reconstructs a camera-relative ray from an integer pixel.
    centered = camera([0.0, 0.0, 0.0], angles, w, h)
    matrix = struct.unpack_from("<16f", centered, 0x3C8)
    columns = [matrix[(i % 4) * 4 + i // 4] for i in range(16)]
    return (2 / w, -2 / h, -1 + 1 / w, 1 - 1 / h), columns


def projection(app, vp, angles):
    target = app.invoke(vd, 53, P)
    require(target, "Missing view attributes")
    params = (C.c_ubyte * 0x3A0).from_address(target)
    ix = next(i for i in range(8) if ui.from_address(target + 4 * i).value == 0)
    require(not ui.from_address(target + 0xB0).value, "Existing matrix")
    pixel, columns = projection_parameters(angles, vp.width, vp.height)
    struct.pack_into("<I", params, 4 * ix, stringtoken("PixelToProj"))
    struct.pack_into("<4f", params, 0x20 + 16 * ix, *pixel)
    struct.pack_into("<I", params, 0xB0, stringtoken("HighPrecisionWorldFromProj"))
    struct.pack_into("<16f", params, 0xC0, *columns)
    allocate = F(P, C.c_size_t)(("MemAlloc_AllocFunc", app.modules["tier0"]))
    bind_actor_lighting(target, app.actor_lighting, angles[1], allocate)


def sky_layer(app, vp, angles, result, depth):
    sky = layer(app, vp, b"Sky", "")
    addr = C.addressof(sky)
    app.interfaces["light"] = addr
    frustum = camera([0.0, 0.0, 0.0], angles, vp.width, vp.height, 1.0, 1000.0)
    struct.pack_into("<2f", frustum, 40, -1.0, -1.0)
    app.invoke("light", 4, None, ptr(frustum))
    sky.flags |= 0x1804
    sky.depth = depth
    sky.color_count = 1
    sky.colors[0] = result
    sky.target_settings = 1
    ui.from_address(addr + 0x6DC).value = 0xE5FD3C88
    ui.from_address(addr + 0x1F0).value = 0x7761A96E
    I.from_address(addr + 0x220).value = 0
    sky.include |= 0x2000000000000000


def clear_color(surface, alpha):
    address = C.addressof(surface) + 0x5D0
    struct.pack_into("<H2x4f", (C.c_ubyte * 20).from_address(address), 0, 1, 0, 0, 0, alpha)


def compute_layer(app, vp, depth, name, shader, flags, slots, option):
    @F(None, P, P, P, P)
    def run(obj, view, ctx, layer):
        try:
            require(view == app.interfaces["view"] and layer == addr, "Unexpected layer")

            app.interfaces["ctx"] = ctx
            ok = app.invoke(ms, 41, C.c_bool, (P, shader), ptr(flags), (P, ctx))
            require(ok, name + " shader")
            app.invoke("ctx", 100, None, (ui, vp.width), (ui, vp.height), (ui, 1))
            app.dispatches.append(name)
        except BaseException as exc:
            app.dispatches.append(str(exc))

    dispose = F(P, P, I)(lambda ptr, flag: ptr)
    world = F(C.c_bool, P)(lambda ptr: False)
    table = (P * 3)(*(C.cast(cb, P).value for cb in [run, dispose, world]))
    obj = P(C.addressof(table))
    app.lights.append((run, dispose, world, table, obj))
    addr = app.invoke("view", 2, P, (S, name.encode()), ptr(vp), ptr(obj), (C.c_bool, False))
    require(addr, "Missing shader layer")
    light = Layer.from_address(addr)
    light.depth = depth
    light.flags |= 0x407804
    light.target_settings = 1
    light.color_count = 0
    for i, (tag, binding, access) in enumerate(slots):
        bind_slot(addr, i, tag, binding, access)
    ui.from_address(addr + 0x1F0).value = option
    I.from_address(addr + 0x220).value = 1


def texture_binding(app, handle):
    p = P()
    require(
        app.invoke("view", 45, P, ptr(p), (u64, handle)) == C.addressof(p) and p.value,
        "No texture",
    )
    idx = I(-1)
    require(
        app.invoke("view", 94, C.c_bool, (P, p.value), ptr(idx), (P, None)) and idx.value >= 0,
        "Undefined slot",
    )
    return p.value, idx.value


def overhead_depth(app):
    vp = Viewport(1, 0, 0, SNOW_SIZE, SNOW_SIZE, 0, 1)
    app.snow_map = target(app, vp, b"SnowOcclusionDepth", 48)
    occlusion = layer(app, vp, b"Snow Occlusion Depth", "Depth")
    app.interfaces["light"] = C.addressof(occlusion)
    overhead = snow_camera()
    app.invoke("light", 4, None, ptr(overhead))
    # The snow view includes roof glass that the opaque depth prepass omits.
    occlusion.include |= 0xD000000000
    occlusion.require_draw |= 0x20
    occlusion.exclude |= 0x100 | REPLAY_OBJECT
    occlusion.exclude_draw |= LEGACY_BLACK | EXCLUDE_SNOW
    occlusion.flags |= 0x4001000004
    occlusion.target_settings |= 1
    occlusion.depth = app.snow_map
    occlusion.color_count = 0
    occlusion.colors[0] = 2**64 - 1
    occlusion.clear = 0x300
    app.invoke(vd, 44, None, (u64, app.snow_map))
    return struct.unpack_from("<16f", overhead, 0x388)


def draw_snow(app, vp):
    # Sampling the cast here makes nearby snow change when an actor is hidden.
    # Keep both snow inputs on the same scenery, leaving the main depth intact.
    depth = target(app, vp, b"SnowSceneDepth", 48)
    surface_depth(app, vp, depth, b"Ground depth", exclude=REPLAY_BODY)
    app.snow_ground = depth
    app.invoke(vd, 44, None, (u64, depth))
    matrix = overhead_depth(app)
    normals = target(app, vp, b"NormalsForSnow", 37)
    world_surface(app, vp, depth, b"Normals for snow", [normals], exclude=REPLAY_BODY)
    desc = C.create_string_buffer(0x80)
    struct.pack_into("<I4xQQQ", desc, 0, 3, *app.attachments[:3])
    struct.pack_into("<QQ", desc, 0x48, 0x100, 2**64 - 1)
    addr = app.invoke(
        vd, 11, P, (S, b"Snow"), ptr(vp), (P, app.snow), ptr(desc), (C.c_bool, True)
    )
    require(addr, "Missing snow layer")
    snow = Layer.from_address(addr)
    require(
        snow.color_count == 3 and snow.depth == 2**64 - 1
        and snow.colors[:3] == app.attachments[:3],
        "Snow targets",
    )
    snow.flags |= 0x804
    bind_slot(addr, 0, stringtoken("SceneDepth"), texture_binding(app, depth), 1)
    bind_slot(addr, 1, stringtoken("SnowOcclusionDepth"), texture_binding(app, app.snow_map), 1)
    bind_slot(addr, 3, stringtoken("g_tGBufferFlagsAndNormals"), texture_binding(app, normals), 1)
    # No trail history exists for a standalone still.
    ui.from_address(addr + 0x268).value = stringtoken("SnowTrails")
    u64.from_address(addr + 0x2A0).value = signal(app, 2)
    I.from_address(addr + 0x2A8).value = -1
    ui.from_address(addr + 0x190).value = stringtoken("g_mWorldToSnowOcclusion")
    (C.c_float * 16).from_address(addr + 0x1A0)[:] = [
        matrix[i // 4 + 4 * (i % 4)] for i in range(16)
    ]
    params = (
        ("g_vSnowOcclusionParams", (8 / (SNOW_TOP - SNOW_BOTTOM), 24 / SNOW_WIDTH, 16, 0)),
        ("g_vSnowTrailParams", (2 / 9, 1 / 256, 1 / 2048, 6)),
        ("g_vSnowTrailWindow", (0, 0, 0, 0)),
        ("g_vSnowTrailTimeParams", (0, 0, 1, 6)),
    )
    for i, (name, vec) in enumerate(params):
        ui.from_address(addr + 0xE0 + i * 4).value = stringtoken(name)
        (C.c_float * 4).from_address(addr + 0x100 + i * 16)[:] = vec


def mount(app, vp, depth, angles):
    desc = (I * 5)(vp.width, vp.height, 15, 0, 0x40D)
    result = app.invoke("view", 88, u64, (S, b"HDRColor"), ptr(desc), (I, 0))
    require(result != 2**64 - 1, "No HDR")

    # Empty and masked pixels can exit the lighting shader before its first write.
    clear = layer(app, vp, b"Clear color", "")
    clear.flags |= 0x400000
    clear.colors[0] = result
    clear.color_count = 1
    clear.clear = 0xFF
    clear.target_settings = 1
    # Set alpha explicitly. Opaque shaders can leave the destination alpha intact.
    clear_color(clear, 1.0)
    projection(app, vp, angles)

    refs = [texture_binding(app, t) for t in (*app.attachments, result, depth)]
    app.dispatches = []

    target_slots = [
        (stringtoken("GBufferLight"), refs[4], 3),
        (stringtoken("SceneDepth"), refs[5], 1),
    ]
    channels = [0x239415FF, 0xACA19749, 0x2AB0F340, 0x1B2BA732]
    inputs = [(token, refs[i], 1) for i, token in enumerate(channels)]
    flags = light_settings(refs[4][0], app.lightmaps, app.baked)
    compute_layer(
        app, vp, depth, "Deferred Lighting", app.shader, flags, inputs + target_slots, 0xCE93A602
    )
    sky_layer(app, vp, angles, result, depth)
    if app.fog:
        flags = shader_settings(
            "D_CUBEMAP_FOG", refs[4][0], {"CubeMapFogTexture": app.env["CubeMapFogTexture"]}
        )
        compute_layer(
            app, vp, depth, "Deferred Fogging", app.fog_shader, flags, target_slots,
            stringtoken("D_CUBEMAP_FOG"),
        )
    # Forward materials can cover pixels outside the opaque prepass.
    # Write that depth before the rim shader reads it in the color pass.
    front = layer(app, vp, b"ActorDepth", "Forward")
    front.depth = depth
    front.flags |= 0x401000
    front.color_count = 0
    front.colors[0] = 0
    render = layer(app, vp, b"Actors", "Forward")
    render.depth = depth
    render.flags |= 0x404000
    render.color_count = 1
    render.colors[0] = result
    bind_slot(C.addressof(render), 0, 0xBB095F48, refs[-1], 1)
    # This still uses one color surface. A unit reverse-depth boundary keeps
    # translucent fragments in it instead of sending them to an absent second target.
    direct = signal(app, 0)
    for forward in (front, render):
        forward.include = 1 << 43
        forward.exclude |= 0x100
        forward.require_draw |= FORWARD_ONLY
        offset = C.addressof(forward)
        ui.from_address(offset + 0x264).value = stringtoken("RefractFrontDepth")
        struct.pack_into("<QiI", (C.c_ubyte * 16).from_address(offset + 0x290), 0, direct, -1, 0)
    render.target_settings = 0x100
    app.hdr = result
    app.invoke("view", 44, None, (u64, result))


def target(app, vp, title, fmt):
    desc = (I * 5)(vp.width, vp.height, fmt, 0, 13)
    obj = app.invoke(vd, 88, u64, (S, title), ptr(desc), (I, 0))
    require(obj != 2**64 - 1, "No render target")
    info = (I * 5)()
    app.invoke(vd, 42, None, (u64, obj), ptr(info))
    require(info[:4] == desc[:4], "Unexpected render target settings")
    return obj


def backdrop(app, vp):
    # The core black shader tests LessEqual. The rest of Midtown uses reverse
    # depth. Ask the two native passes for their range and color without a DSV.
    def draw_pass(mode, fmt):
        title = b"Backdrop" + mode.encode()
        handle = target(app, vp, title, fmt)
        surface = layer(app, vp, title, mode)
        surface.include |= 1
        surface.exclude |= 0x100
        surface.require_draw = LEGACY_BLACK
        surface.color_count = 1
        surface.colors[0] = handle
        surface.flags |= 0x400000
        surface.target_settings = 1
        surface.clear = 1
        clear_color(surface, 0.0)
        app.invoke(vd, 44, None, (u64, handle))
        return handle

    return draw_pass("Depth", 17), draw_pass("Forward", 15)


def draw(app, vp, angles):
    require(app.invoke(gpu, 169, C.c_bool), "Requires 32-bit depth with stencil")
    color = target(app, vp, b"replayColor", 37)
    depth = target(app, vp, b"replayDepth", 48)
    app.attachments = [color] + [
        target(app, vp, ("Surface%d" % i).encode(), fmt) for i, fmt in enumerate((0, 0, 49), 1)
    ]
    app.invoke(vd, 21, None, (S, b"ReplayLab"))
    try:
        app.depth = depth
        controls(app)
        surface_defaults(app)
        prepass(app, vp, depth)
        mount(app, vp, depth, angles)
        if app.draws.black and app.backdrop is None:
            app.backdrop_targets = backdrop(app, vp)
        for obj in app.attachments:
            app.invoke(vd, 44, None, (u64, obj))
    finally:
        app.invoke(vd, 22, None)
