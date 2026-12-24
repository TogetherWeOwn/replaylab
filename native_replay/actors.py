"""Bind solved replay poses to the installed meshes for a single replay tick."""

import ctypes as C
import hashlib
import json
import math
import struct
from contextlib import ExitStack, contextmanager
from pathlib import Path

from engine_host import I, P, S, gpu, note, require, rs, ss, u64
from perspective import inverse, product

# The overhead snow view excludes objects spawned from the recording.
REPLAY_OBJECT = 1 << 48
# The snow shader's eye-level input keeps replay props but omits moving bodies.
REPLAY_BODY = 1 << 33


@contextmanager
def resource(app, file):
    kind = file.rsplit(".", 1)[1]
    require(
        kind in ("vtex", "vmat", "vmdl")
        and ".." not in file
        and ":" not in file
        and "\\" not in file
        and file.startswith(("models/", "materials/", "textures/", "maps/")),
        "Invalid resource path",
    )
    h = app.invoke(rs, 19, P, (S, file.encode()), (C.c_ubyte, 0), (S, b"ReplayLab"), (C.c_ubyte, 0))
    require(h, "No manifest")
    try:
        app.invoke(rs, 27, None, (P, h))
        require(app.invoke(rs, 24, C.c_bool, (P, h)), "Resource manifest incomplete")
        require(I.from_address(h + 0x10).value == 1, "Manifest has no root")
        root = P.from_address(h + 0x18).value
        require(root, "No manifest root")
        b = P.from_address(root).value
        require(
            b and app.invoke(rs, 36, u64, (P, b)) == int.from_bytes(kind.encode(), "little"),
            "Material root",
        )
        path = P.from_address(b + 8).value
        require(path and app.invoke(rs, 49, I, (P, b)) in (2, 3), "Resource not ready")
        name = S.from_address(path).value
        require(name == file.encode() and P.from_address(b).value, "Missing resource")
        shape = None
        if kind == "vtex":
            info = app.invoke(gpu, 90, P, (P, b))
            require(info, "No texture info")
            shape = (C.c_ushort * 6).from_address(info)[:]
        if shape:
            note("texture", name=file, shape=shape)
        yield b
    finally:
        app.invoke(rs, 25, None, (P, h))


def glb(asset):
    path = Path(asset["model_record"]).resolve(strict=True)
    require(
        path.is_relative_to(Path(asset["cache"]).resolve(strict=True))
        and path.name == "model.json"
        and path.parent.name == asset["model_id"],
        "Model outside prepared assets",
    )
    m = json.loads(path.read_text())
    model = (path.parent / "data" / m["glb"]).resolve(strict=True)
    require(
        m["name"] == asset["model"]
        and m["id"] == asset["model_id"]
        and model.is_relative_to(path.parent / "data"),
        "Unexpected model record",
    )
    raw = model.read_bytes()
    require(
        hashlib.sha256(raw).hexdigest() == asset["model_sha256"] and raw[:4] == b"glTF",
        "Exported model changed",
    )
    n = struct.unpack_from("<I", raw, 12)[0]
    doc = json.loads(raw[20 : 20 + n])
    return doc, raw[n + 28 :]


def rig(asset):
    doc, data = glb(asset)
    skin = doc["skins"][0]
    ids = skin["joints"]
    parents = {j: i for i in ids for j in doc["nodes"][i].get("children", [])}
    chain = [-1 if j not in parents else ids.index(parents[j]) for j in ids]
    acc = doc["accessors"][skin["inverseBindMatrices"]]
    view = doc["bufferViews"][acc["bufferView"]]
    require(
        acc["count"] == len(ids) and acc["componentType"] == 5126 and acc["type"] == "MAT4",
        "Invalid inverse binds",
    )
    matrices = []
    offset = view.get("byteOffset", 0) + acc.get("byteOffset", 0)
    for i in range(len(ids)):
        v = struct.unpack_from("<16f", data, offset + i * view.get("byteStride", 64))
        matrices.append(inverse([v[k::4] for k in range(4)]))
    return ids, chain, matrices, doc


def convert(tr, m):
    root = [tr[i : i + 4] for i in range(0, 12, 4)]
    transform = [[v if i < 3 else v / 0.0254 for i, v in enumerate(m[k])] for k in [2, 0, 1]]
    return sum(product(root, transform + [[0, 0, 0, 1]]), [])


def transform(row):
    x, y, z = row["origin"]
    pitch, yaw, roll = [math.radians(a) for a in row["root_angles"]]
    cp, cy, cr = map(math.cos, (pitch, yaw, roll))
    sp, sy, sr = map(math.sin, (pitch, yaw, roll))
    k = row["scale"]
    return (C.c_float * 12)(
        k * cp * cy,
        k * (sr * sp * cy - cr * sy),
        k * (cr * sp * cy + sr * sy),
        x,
        k * cp * sy,
        k * (sr * sp * sy + cr * cy),
        k * (cr * sp * sy - sr * cy),
        y,
        -k * sp,
        k * cp * sr,
        k * cp * cr,
        z,
    )


def mesh_groups(app, obj, mask):
    bits = int(mask, 16)
    require(len(mask) == 16 and 0 <= bits < 2**64, "mesh selection")
    fast = C.c_ubyte.from_address(obj + 0xAF)
    fast.value = bits if 1 <= bits <= 255 else 0
    info = P.from_address(obj + 0xC0)
    if not fast.value and not info.value and bits != 2**64 - 1:
        app.invoke(ss, 127, None, (P, obj))
        require(info.value, "no mesh data")
    if not fast.value and info.value:
        u64.from_address(info.value + 0x420).value = bits


def pose(obj, model, tr, row, asset):
    n = I.from_address(obj + 0xF0).value
    block = P.from_address(obj + 0xF8).value
    parent = P.from_address(model + 0x180).value
    require(
        block and parent and 0 < n < 1024 and I.from_address(model + 0x178).value == n,
        "Unsupported skeleton",
    )
    parents = (C.c_int16 * n).from_address(parent)[:]
    ids, chain, bind, doc = rig(asset)
    require(parents == chain and len(ids) == n, "Skeleton hierarchy differs")
    joints = {j["node"]: j for j in row["measurement"]["joints"]}
    require(
        set(ids) == set(joints) and len(row["measurement"]["joints"]) == n, "Joint list differs"
    )
    error = 0
    posed = []
    for index, node in enumerate(ids):
        base = (C.c_float * 12).from_address(block + 48 * index)
        error = max(error, max(abs(a - b) for a, b in zip(base, convert(tr[:], bind[index]))))
        j = joints[node]
        require(j["name"] == doc["nodes"][node].get("name"), "Wrong joint name")
        posed.extend(convert(tr[:], list(zip(*j["world_columns"]))))
    require(
        error < 0.015 and len(posed) == n * 12 and all(math.isfinite(x) for x in posed),
        "Invalid bind or pose for " + asset["model"],
    )
    note("actor_pose", entity=row["entity"], bones=n, bind_error=error)
    (C.c_float * (12 * n)).from_address(block)[:] = posed


@contextmanager
def scene_model(app, binding, tr, mask, body):
    require(all(math.isfinite(v) for v in tr), "Invalid model transform")
    obj = app.invoke(
        "MeshSystem001",
        20,
        P,
        (P, binding),
        (P, C.addressof(tr)),
        (S, b"AnimatableSceneObjectDesc"),
        (u64, 0),
        (u64, 1),
        (P, app.interfaces["sw"]),
    )
    require(obj, "No animated scene object")
    try:
        mesh_groups(app, obj, mask)
        if app.snow:
            flags = u64.from_address(obj + 0x98)
            require(
                not flags.value & (REPLAY_OBJECT | REPLAY_BODY), "Replay group already in use"
            )
            flags.value |= REPLAY_OBJECT | (REPLAY_BODY if body else 0)
            app.invoke(ss, 141, None, (P, obj))
        yield obj
    finally:
        app.invoke(ss, 16, None, (P, obj))


@contextmanager
def actors(app, rows, assets, props=()):
    placed = {}
    bindings = {}
    with ExitStack() as stack:

        def add(name, tr, mask, *, body):
            require(name + "_c" in app.verified_models, "Unverified model " + name)
            if name not in bindings:
                bindings[name] = stack.enter_context(resource(app, name))
            return stack.enter_context(scene_model(app, bindings[name], tr, mask, body))

        # Props stay in the scene during every actor omission, including the empty pass.
        for name, prop in props:
            require(prop["scale"] > 0, "Invalid breakable scale")
            tr = transform(
                dict(origin=prop["origin"], root_angles=prop["angles"], scale=prop["scale"])
            )
            add(name, tr, prop["mesh_mask"], body=False)
        for row in rows:
            key = row["entity"]
            require(key and key not in placed, "Duplicate actor")
            asset = assets[row["assets"]]
            path = asset["model"]
            require(
                row.get("measurement") and row.get("material_group") is None,
                "Unsupported material or missing animation",
            )
            require(row["scale"] > 0, "Invalid actor scale")
            tr = transform(row)
            obj = add(path, tr, row["mesh_group_mask"], body=True)
            pose(obj, P.from_address(bindings[path]).value, tr, row, asset)
            placed[key] = obj
        yield placed


def hide(app, placed, exclude):
    for eid, obj in placed.items():
        flags = u64.from_address(obj + 0x98)
        flags.value = (flags.value & ~(1 << 60)) | ((eid in exclude) << 60)
        app.invoke(ss, 141, None, (P, obj))
