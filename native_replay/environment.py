"""Read the mounted map's authored environment, volume atlas and cubemap coefficients."""

import ctypes as C
import json
import math
import re
import struct
from contextlib import ExitStack, contextmanager
from typing import NamedTuple

from actors import resource, transform
from engine_host import I, P, S, gpu, note, ptr, require, ss, u64, ui
from perspective import inverse


def allow(app, obj):
    opts = u64.from_address(obj + 0x98)
    if opts.value >> 60 & 1:
        opts.value &= ~(1 << 60)
        app.invoke(ss, 141, None, (P, obj))


def assign(obj, off, fmt, *v):
    raw = struct.pack("<" + fmt, *v)
    C.memmove(obj + off, raw, len(raw))


def signal(app, key):
    out = P()
    require(
        app.invoke(ss, 53, P, ptr(out), (I, key)) == C.addressof(out) and out.value,
        "Missing fallback",
    )
    return out.value


def metadata(data):
    entities = [
        dict(l.strip().split(None, 1) for l in e.splitlines() if len(l.strip().split(None, 1)) == 2)
        for e in re.split(r"====[0-9]+====", data)[1:]
    ]
    return [
        {
            k.lower(): json.loads(v.removeprefix("resource_name:"))
            for k, v in e.items()
            if not k.startswith("connections")
            and k
            in (
                "brightnessscale",
                "tint_color",
                "skyname",
                "cubemapfogsource",
                "cubemapfogskyentity",
                "cubemapfogheightexponent",
                "cubemapfogheightstart",
                "cubemapfogheightwidth",
                "cubemapfogfalloffexponent",
                "cubemapfogenddistance",
                "cubemapfogstartdistance",
                "cubemapfoglodbiase",
                "targetname",
                "array_index",
                "edge_fade_dists",
                "handshake",
                "classname",
                "origin",
                "angles",
                "scales",
                "box_mins",
                "box_maxs",
                "lightprobetexture",
                "lightprobetexture_dlshd",
                "cubemaptexture",
                "light_probe_size_x",
                "light_probe_size_y",
                "light_probe_size_z",
                "light_probe_atlas_x",
                "light_probe_atlas_Y",
                "light_probe_atlas_Z",
                "priority",
                "indoor_outdoor_level",
                "diffuse_scale",
                "default_env_map",
                "default_spec_env_map",
                "edge_fade_dist",
                "render_depth_map",
            )
        }
        for e in entities
        if (
            e.get("classname", "").strip('"')
            in ("env_sky", "env_combined_light_probe_volume", "env_cubemap_box", "env_cubemap_fog")
            and e.get("StartDisabled") == "false"
        )
    ]


def sky(app, b, row):
    obj = app.invoke(ss, 39, P, (P, b), (P, app.interfaces["sw"]))
    require(obj, "No sky")
    note(
        "shader_sky",
        flags=hex(u64.from_address(obj + 0x98).value),
        extra=hex(u64.from_address(obj + 0x90).value),
    )
    assign(
        obj,
        0x30,
        "12f",
        *transform(dict(scale=1.0, root_angles=row["angles"], origin=row["origin"])),
    )
    assign(obj, 0x108, "4f", 1.0, 1.0, 1.0, float(row["brightnessscale"]))
    allow(app, obj)
    return obj


class CubeFog(NamedTuple):
    texture: str
    start: float
    end: float
    falloff: float
    height: float
    width: float
    exponent: float
    bias: float


SNOW_MATERIAL = "materials/dev/citadel_snow.vmat"


def snow_material(sky):
    # Midtown's active winter sky selects the seasonal surface in this profile.
    if re.fullmatch(r"materials/skybox/dl_midtown_winter_[0-9]+\.vmat", sky):
        return SNOW_MATERIAL
    return None


def cube_fog(rows, sky, files):
    fog = [e for e in rows if e["classname"] == "env_cubemap_fog"]
    if not fog:
        return None
    require(len(fog) == 1, "Multiple active fog controllers")
    e = fog[0]
    require(
        e["cubemapfogsource"] == "1"
        and e["cubemapfogskyentity"]
        and e["cubemapfogskyentity"] == sky.get("targetname")
        and e["angles"] == sky["angles"] == [0, 0, 0]
        and sky["tint_color"] == [255, 255, 255]
        and sky["brightnessscale"] == 1,
        "Unsupported cubemap fog source",
    )
    refs = files[sky["skyname"] + "_c"]["references"]
    textures = [path for path in refs if path.endswith(".vtex_c") and path in files]
    require(len(textures) == 1, "Invalid sky texture references")
    f = CubeFog(
        textures[0][:-2],
        e["cubemapfogstartdistance"],
        e["cubemapfogenddistance"],
        e["cubemapfogfalloffexponent"],
        e["cubemapfogheightstart"],
        e["cubemapfogheightwidth"],
        e["cubemapfogheightexponent"],
        e["cubemapfoglodbiase"],
    )
    require(
        all(type(v) in (float, int) and math.isfinite(v) for v in f[1:])
        and 0 <= f.start < f.end
        and min(f.width, f.exponent, f.falloff) > 0,
        "Invalid cubemap fog settings",
    )
    return f


@contextmanager
def environment(app, rows, files):
    app.env = {}
    with ExitStack() as stack:

        def load(key, path):
            app.env[key] = stack.enter_context(resource(app, path))
            return app.env[key]

        load("BRDFLookup", "textures/dev/brdf_lut.vtex")
        load("BlueNoise", "textures/dev/blue_noise_256.vtex")
        vols = [e for e in rows if e["classname"] == "env_combined_light_probe_volume"]
        cubes = [e for e in rows if "cubemaptexture" in e]
        skys = [e for e in rows if e["classname"] == "env_sky"]
        require(vols and cubes and len(skys) == 1, "Unsupported map environment")
        for k in ["lightprobetexture", "lightprobetexture_dlshd", "cubemaptexture"]:
            require(
                all(e.get(k) == vols[0][k] for e in (cubes if k == "cubemaptexture" else vols)),
                "Mixed probe atlases",
            )
            load(k, vols[0][k])
        app.snow = None
        material = snow_material(skys[0]["skyname"])
        if material:
            app.snow = P.from_address(load("Snow", material)).value
            app.interfaces["material"] = app.snow
            require(app.snow and app.invoke("material", 0, S) == material.encode(), "Snow material")
        app.fog = cube_fog(rows, skys[0], files)
        if app.fog:
            cube = load("CubeMapFogTexture", app.fog.texture)
            info = app.invoke(gpu, 90, P, (P, cube))
            require(info, "Missing sky texture information")
            w, h, depth, levels = struct.unpack("<3HB", C.string_at(info, 7))
            require(
                w == h and depth == 1 and 1 <= levels <= w.bit_length(),
                "Invalid sky texture layout",
            )
            app.fog_levels = levels
            note("cube_fog", levels=levels, **app.fog._asdict())
        obj = sky(app, load("sky", skys[0]["skyname"]), skys[0])
        stack.callback(app.invoke, ss, 16, None, (P, obj))
        # Direct illumination is already present in the map's baked textures.
        for e in vols:
            stack.enter_context(probe(app, e))
        for e in cubes:
            stack.enter_context(cubemap(app, e))
        note("environment", probes=len(vols), reflections=len(cubes))
        yield


def volume(e):
    raw = transform(dict(origin=e["origin"], root_angles=e["angles"], scale=1.0))
    m = [raw[i : i + 4] for i in [0, 4, 8]]
    fade = e["edge_fade_dists"]
    lo = [x - v for x, v in zip(e["box_mins"], fade)]
    hi = [x + v for x, v in zip(e["box_maxs"], fade)]
    center = [(a + b) / 2 for a, b in zip(lo, hi)]
    radii = [(b - a) / 2 for a, b in zip(lo, hi)]
    trans = [sum(x * y for x, y in zip(row, center + [1])) for row in m[:3]]
    extent = [sum(abs(x) * y for x, y in zip(row, radii)) for row in m[:3]]
    mins = (C.c_float * 3)(*(v - r for v, r in zip(trans, extent)))
    maxs = (C.c_float * 3)(*(v + r for v, r in zip(trans, extent)))

    return raw, m, lo, hi, fade, mins, maxs


@contextmanager
def probe(app, e):
    raw, m, lo, hi, fade, mins, maxs = volume(e)
    inv = inverse(m + [[0, 0, 0, 1]])
    atlas = app.env["lightprobetexture"]
    shadows = app.env["lightprobetexture_dlshd"]
    empty = signal(app, 6)
    gray = signal(app, 22)
    textures = [atlas, empty, empty, gray, shadows]
    dims = (C.c_ushort * 3).from_address(app.invoke(gpu, 90, P, (P, atlas)))[:]
    size = [e["light_probe_size_" + x] for x in "xyz"]
    offsets = [e["light_probe_atlas_" + x] for x in "xyz"]
    require(
        all(
            (n + pos) * k <= d and n > 0 and pos >= 0
            for n, pos, k, d in zip(size, offsets, [1, 1, 6], dims)
        ),
        "Volume outside atlas",
    )
    alpha = [0.5 / d for d in dims]
    uv = [
        (v - (l if j == 3 else 0)) / (h - l)
        for row, l, h in zip(inv, lo, hi)
        for j, v in enumerate(row)
    ]
    indexes = [app.invoke(gpu, 204, ui, (P, b), (I, 0), (I, 3)) for b in textures]
    obj = app.invoke(ss, 40, P, (P, app.interfaces["sw"]))
    require(obj, "No probe object")
    handles = (P * 5).from_address(obj + 0x128)
    old = handles[:]
    try:
        if e["array_index"] == 0:
            note(
                "shader_probe",
                flags=hex(u64.from_address(obj + 0x98).value),
                extra=hex(u64.from_address(obj + 0x90).value),
                indexes=indexes,
                origin=e["origin"],
                dims=dims,
            )
        assign(obj, 0x30, "12f", *raw)
        assign(obj, 0xF0, "9f", *lo, *hi, *fade)
        assign(obj, 0x114, "IiB", e["handshake"] & 0xFFFFFFFF, e.get("indoor_outdoor_level", 0), 0)
        app.invoke(ss, 28, None, (P, obj), ptr(mins), ptr(maxs))
        assign(obj, 0x150, "12f", *uv)
        assign(obj, 0x180, "3fI", *alpha, 1)
        assign(obj, 0x190, "3fI", 1 - alpha[0], 1 - alpha[1], 1 / 6 - alpha[2], indexes[0])
        assign(obj, 0x1A0, "4f", 1.0, 1.0, 1.0, 1.0)
        assign(
            obj, 0x1B0, "3fI", *(v * k / d for v, k, d in zip(size, [1, 1, 6], dims)), indexes[4]
        )
        assign(
            obj, 0x1C0, "3fI", *(v * k / d for v, k, d in zip(offsets, [1, 1, 6], dims)), indexes[1]
        )
        assign(obj, 0x1D0, "2f2I", 0.5, 0.5, indexes[2], indexes[3])
        assign(obj, 0x1E0, "3i", *size)
        handles[:] = textures
        allow(app, obj)
        app.invoke(ss, 44, None, (P, obj))
        yield obj
    finally:
        handles[:] = old
        app.invoke(ss, 16, None, (P, obj))


def ambient(app, e, m):
    class SH(C.Structure):
        _fields_ = [("count", I), ("data", P), ("capacity", I), ("storage", ui)]

    lut = app.env["cubemaptexture"]
    info = app.invoke(gpu, 90, P, (P, lut))
    require(
        info and 0 <= e["array_index"] < C.c_ushort.from_address(info + 4).value, "Cubemap index"
    )
    require(
        ui.from_address(info + 0x60).value == 27 * C.c_ushort.from_address(info + 4).value,
        "Cubemap coefficients",
    )
    coeff = (C.c_float * 27)()
    v = SH(0, C.addressof(coeff), 27, 0x80000000)
    require(
        app.invoke(gpu, 94, C.c_bool, (P, lut), (I, e["array_index"]), ptr(v))
        and v.count == 27
        and v.data == C.addressof(coeff),
        "Invalid cubemap",
    )
    require(all(math.isfinite(x) for x in coeff), "Invalid coefficient")
    y, a, b, c = [
        sum(coeff[9 * i + k] * w for i, w in enumerate((0.2126, 0.7152, 0.0722))) for k in range(4)
    ]
    y *= 0.282095
    xyz = [0.325735 * (-c * r[0] - a * r[1] + b * r[2]) for r in m]
    size = math.sqrt(sum(v * v for v in xyz))
    if y <= 0:
        xyz = [0.0] * 3
    elif size > 0.99 * y:
        xyz = [v * (0.99 * y / size) for v in xyz]
    return [*xyz, y]


@contextmanager
def cubemap(app, e):
    raw, m, lo, hi, fade, mins, maxs = volume(e)
    radius = max(math.sqrt(sum(v * v for v in x)) for x in [lo, hi])
    desc = C.create_string_buffer(0x120)
    struct.pack_into("<i", desc, 0, 5)
    struct.pack_into("<7f", desc, 4, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, radius)
    struct.pack_into("<II", desc, 0x38, 0xFFFFFFFF, 0xFF010000)
    struct.pack_into("<3f", desc, 0x98, *e["origin"])
    struct.pack_into("<6f", desc, 0xD4, *mins, *maxs)
    obj = app.invoke(ss, 38, P, (P, C.addressof(desc)), (P, app.interfaces["sw"]))
    require(obj, "No environment map")
    handles = (P * 2).from_address(obj + 0x290)
    old = handles[:]
    try:
        assign(obj, 0x30, "12f", *raw)
        assign(obj, 0x2A0, "i7f", 1, radius, *lo, *hi)
        assign(
            obj,
            0x2C0,
            "3fIIi",
            1.0,
            1.0,
            1.0,
            e["handshake"] & 0xFFFFFFFF,
            e["array_index"],
            e.get("indoor_outdoor_level", 0),
        )
        assign(
            obj, 0x2D8, "5f", e.get("edge_fade_dist", 0.0), *fade, float(e.get("diffuse_scale", 1))
        )
        bits = (
            int(any(e["angles"]))
            | (2 if e.get("default_env_map") else 0)
            | (4 if e.get("default_spec_env_map") else 0)
            | (8 if e.get("render_depth_map") else 0)
        )
        assign(obj, 0x2EC, "B", bits)
        assign(obj, 0x2F0, "4f", *ambient(app, e, m))
        handles[:] = [app.env["cubemaptexture"], signal(app, 6)]
        allow(app, obj)
        if bits & 6:
            app.invoke(ss, 29, None, (P, obj))
        else:
            app.invoke(ss, 28, None, (P, obj), ptr(mins), ptr(maxs))
        app.invoke(ss, 45, None, (P, obj))
        if e["array_index"] == 0:
            note("shader_cubemap", flags=bits, radius=radius)
        yield obj
    finally:
        handles[:] = old
        app.invoke(ss, 16, None, (P, obj))
