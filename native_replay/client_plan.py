"""Bind a planned camera to a local recording before calling any Valve library."""

import hashlib
import json
import math
import mmap
import re
import struct
from dataclasses import dataclass
from pathlib import Path

from engine_host import require, sha, validate_game

from client_layout import TYPES, select_layout


class ViewRejected(ValueError):
    """A local visibility check ruled out this camera."""


def require_view(condition, reason):
    if not condition:
        raise ViewRejected(reason)


@dataclass(frozen=True)
class Recording:
    level: str
    signon: int
    snapshots: tuple[tuple[int, int], ...]
    last_tick: int


@dataclass(frozen=True)
class Subject:
    entity: int
    serial: int
    origin: tuple[float, float, float]


@dataclass(frozen=True)
class EventSubject(Subject):
    identity: str
    tick: int
    engine_tick: int


@dataclass(frozen=True)
class Shot:
    match: int | None
    view: int | None
    tick: int
    engine_tick: int
    pose: tuple[float, ...]
    hero: Subject
    unit: Subject
    original: str
    recording: str
    version: int
    build: int


@dataclass(frozen=True)
class FollowShot:
    match: int
    tick: int
    engine_tick: int
    hero: Subject
    hero_id: int
    team: int
    eye: tuple[float, float]
    recording: str
    version: int
    build: int

    @property
    def original(self):
        return self.recording


def read_document(path):
    def unique(pairs):
        obj = dict(pairs)
        require(len(obj) == len(pairs), "Repeated JSON key")
        return obj

    return json.loads(path.read_bytes(), object_pairs_hook=unique)


def natural(x):
    return type(x) is int and 0 <= x < (1 << 31)


def vector(values, size):
    require(
        isinstance(values, list)
        and len(values) == size
        and all(
            type(v) in (float, int) and math.isfinite(v) and abs(v) <= 65536
            for v in values
        ),
        "Bad vector",
    )
    return tuple(values)


def confirm_pose(view, requested):
    require(
        len(view) == 7
        and all(type(n) in (float, int) and math.isfinite(n) for n in view)
        and 0 < view[6] < 179
        and any(view[:3])
        and math.dist(view[:3], requested[:3]) < 0.03
        and max(
            abs((v - w + 180) % 360 - 180) for v, w in zip(view[3:6], requested[3:])
        )
        < 0.05,
        "Camera differs from requested pose",
    )


def confirm_world(groups, *, practice, build):
    if practice:
        subgroups = 6 if build == 27678042 else 0
        require(
            groups == ["dl_midtown"] + ["maps/dl_midtown"] * subgroups,
            "Unexpected practice world",
        )
    else:
        require(
            isinstance(groups, list)
            and 2 <= len(groups) <= 4096
            and groups[:2] == ["start", "dl_midtown"]
            and all(name == "maps/dl_midtown" for name in groups[2:]),
            "Unexpected match world",
        )


def shot_for(
    plan: Path, index: int, game: Path, demo: Path, rewrite: Path | None = None
):
    events = plan / "event-plan.json"
    is_event = events.is_file()
    if is_event:
        source = read_document(events)
        require(
            source["status"] == "studio_event_review"
            and source["labels_produced"] == 0
            and rewrite is None
            and natural(index)
            and index < len(source["rows"]),
            "Invalid event plan",
        )
        row = source["rows"][index]
        source["snapshots"] = row["event"]["snapshots"]
        hero, target = source["snapshots"]
        require(
            row["identity"] in ("orb_window", "orb_closed", "deadhead")
            and row["mode"] == "fly"
            and row["clear"] == 15
            and row["mask"] == row["foreground"] == row["other_candidates"] == 0
            and (row["target"], row["serial"]) == (target["entity"], target["serial"]),
            "Invalid event target",
        )
        row["pose"] = [*row["position"], *row["angles"], 0.0]
        row["hero"] = [hero["entity"], hero["serial"]]
        row["unit"] = [target["entity"], target["serial"]]
    else:
        rows = read_document(plan / "views.json")
        source = read_document(plan / "motion.json")
        require(
            source["frame"] == "native"
            and source["schema"] == 12
            and natural(source["labels_produced"])
            and source["labels_produced"] == 0,
            "Expected a native camera study",
        )
        require(
            natural(index) and index < len(rows) == len(source["cameras"]),
            "Camera index outside the study",
        )
        row = rows[index]
        camera = {k: row[k] for k in ("tick", "engine", "pose")}
        require(
            camera == source["cameras"][index], "Different camera or time in the study"
        )
    tick, net = row["tick"], row["engine"]
    require(
        natural(tick) and natural(net) and tick > 9 and net >= tick,
        "Invalid replay clocks",
    )
    pose = vector(row["pose"], 6)
    require(
        any(pose[:3]) and -89 <= pose[3] <= 89 and abs(pose[4]) <= 360 and pose[5] == 0,
        "Unsupported free camera",
    )
    require(natural(source["match_id"]) and source["match_id"] > 0, "Invalid match ID")

    def subject(pair):
        require(
            isinstance(pair, list)
            and len(pair) == 2
            and all(map(natural, pair))
            and 0 < pair[0] < 16384
            and pair[1] < 131072,
            "Bad entity identity",
        )
        matches = [
            item
            for item in source["snapshots"]
            if item["tick"] == tick and item["entity"] == pair[0]
        ]
        require(
            len(matches) == 1
            and all(
                natural(matches[0][name])
                for name in ("tick", "net", "entity", "serial")
            )
            and matches[0]["serial"] == pair[1]
            and matches[0]["net"] == net,
            "Wrong entity, serial or tick",
        )
        return Subject(*pair, vector(matches[0]["origin"], 3))

    hero = subject(row["hero"])
    unit = subject(row["unit"])
    if is_event:
        unit = EventSubject(
            unit.entity, unit.serial, unit.origin, row["identity"], tick, net
        )
    require(hero.entity != unit.entity, "Hero and unit share an identity")
    version = source["source"]
    require(
        version["revision"] == 1
        and natural(version["client"])
        and natural(version["build"]),
        "Unknown source profile",
    )
    for package in (
        "steam.inf",
        "pak01_dir.vpk",
        "shaders_pc_dir.vpk",
        "shaders_vulkan_dir.vpk",
        "maps/dl_midtown.vpk",
    ):
        require(
            sha(game / "citadel" / package) == version["hashes"][package],
            "Installation changed. Regenerate the study for " + package,
        )
    actual = sha(demo)
    original = source["demo"]
    require(re.fullmatch(r"[a-f0-9]{64}", original), "Bad source recording hash")
    if rewrite is not None:
        audit = read_document(rewrite)
        require(
            audit["output_sha256"] == actual and audit["source_sha256"] == original,
            "Unrelated rewrite receipt",
        )
    else:
        require(original == actual, "The study belongs to another replay")
    return Shot(
        source["match_id"],
        index,
        tick,
        net,
        pose,
        hero,
        unit,
        original,
        actual,
        version["client"],
        version["build"],
    )


def steam_build(game: Path):
    require(len(game.parents) >= 3, "Missing Steam library")
    library = game.parents[2]
    text = (library / "appmanifest_1422450.acf").read_text(encoding="utf-8-sig")

    def field(name):
        values = re.findall(
            r'(?im)^[ \t]*"' + name + r'"[ \t]+"([^"\r\n]*)"[ \t]*$', text
        )
        require(len(values) == 1, "Missing or ambiguous Steam field " + name)
        return values[0]

    build = field("buildid")
    require(
        field("appid") == "1422450"
        and field("StateFlags") == "4"
        and re.fullmatch(r"[1-9][0-9]{0,18}", build)
        and build == field("TargetBuildID"),
        "Steam update incomplete. Finish updating Deadlock before using the client.",
    )
    folder = field("installdir")
    require(
        folder == game.parent.name and game == library / "common" / folder / "game",
        "Wrong Steam installation",
    )
    return int(build)


def module_path(game, name):
    root = game / "citadel" if name in {"host", "client", "server"} else game
    return root / "bin" / "win64" / (name + ".dll")


def module_catalog():
    catalog = read_document(Path(__file__).with_name("client_modules.json"))
    common = catalog["common"]
    core = read_document(Path(__file__).with_name("profile.json"))["modules"]
    require(
        not (common.keys() | core.keys()) & TYPES.keys(), "Conflicting client profile"
    )
    require(
        all(core[name] == common[name] for name in core.keys() & common.keys()),
        "Conflicting core profiles",
    )
    return core, common, catalog["variants"]


def extended_builds():
    _, _, variants = module_catalog()
    return {
        entry["build"]: entry["version"]
        for variant in variants
        if (entry := variant.get("extended_build")) is not None
    }


def supports_extended(build, version):
    return (
        type(build) is int
        and type(version) is int
        and extended_builds().get(build) == version
    )


def installed_variant(game):
    return {name: sha(module_path(game, name)) for name in TYPES}


def confirm_loaded(game, loaded, practice=False):
    core, common, variants = module_catalog()
    expected = core | common
    required = set(TYPES) | {
        "engine2",
        "tier0",
        "steam_api64",
        "scenesystem",
        "animationsystem",
        "particles",
        "materialsystem2",
        "rendersystemdx11",
        "worldrenderer",
        "filesystem_stdio",
    }
    if practice:
        required.add("navsystem")
    require(
        isinstance(loaded, dict) and required <= loaded.keys(),
        "Missing engine module evidence",
    )
    hashes = {name: loaded[name] for name in TYPES}
    require(
        hashes == installed_variant(game), "Receipt belongs to another installation"
    )
    select_layout(variants, hashes)
    for name in loaded.keys() - TYPES.keys():
        require(
            name in expected and loaded[name] == expected[name],
            "Unknown installed module " + name,
        )


def loaded_modules(game, modules, practice=False):
    import ctypes as C

    core, common, _ = module_catalog()
    kernel = C.WinDLL("kernel32", use_last_error=True)
    module = kernel.GetModuleHandleW
    module.argtypes = [C.c_wchar_p]
    module.restype = C.c_void_p
    filename = kernel.GetModuleFileNameW
    filename.argtypes = [C.c_void_p, C.POINTER(C.c_wchar), C.c_uint32]
    filename.restype = C.c_uint32
    buf = C.create_unicode_buffer(32768)
    seen = {}
    for name in sorted(core.keys() | common.keys() | TYPES.keys()):
        handle = module(name + ".dll")
        if name in modules:
            require(handle == modules[name]._handle, "Wrong loaded handle for " + name)
        if not handle:
            continue
        n = filename(handle, buf, len(buf))
        expected = module_path(game, name)
        require(
            0 < n < len(buf) and expected.samefile(buf.value),
            "Wrong installed copy of " + name,
        )
        seen[name] = sha(expected)
    confirm_loaded(game, seen, practice)
    return seen


def game_files(game: Path, *, practice=False):
    stamp = steam_build(game)
    profile = validate_game(game)
    _, common, variants = module_catalog()
    layout = select_layout(variants, installed_variant(game), steam_build=stamp)
    files = {}
    for name in (*common, *TYPES):
        if name == "navsystem" and not practice:
            continue
        p = module_path(game, name)
        if name in common:
            require(sha(p) == common[name], "Client ABI needs verification for " + name)
        files[name] = p
    require(steam_build(game) == stamp, "Steam build changed during file verification")
    return profile, files, layout


def uint(data, pos, end):
    n = 0
    for bit in range(0, 35, 7):
        require(pos < end, "Truncated command")
        byte = data[pos]
        pos += 1
        require(bit != 28 or byte < 16, "Command integer overflow")
        n |= (byte & 127) << bit
        if not (byte & 128):
            return n, pos
    raise ValueError("Invalid varint")


def header(data, version, *, local_tick=None):
    fields = {}
    pos = 0
    while pos < len(data):
        tag, pos = uint(data, pos, len(data))
        field, wire = tag >> 3, tag & 7
        require(field > 0 and wire in (0, 1, 2, 5), "Unsupported demo header")
        if field in (1, 5, 6) or (local_tick is not None and field == 11):
            require(wire == 2 and field not in fields, "Ambiguous header")
        if local_tick is not None and field in (2, 9, 15):
            require(wire == 0 and field not in fields, "Ambiguous practice header")
        if wire == 0:
            value = 0
            for n in range(10):
                require(
                    pos < len(data) and (n < 9 or data[pos] <= 1),
                    "Invalid header integer",
                )
                value |= (data[pos] & 127) << (7 * n)
                pos += 1
                if data[pos - 1] < 128:
                    break
            if local_tick is not None and field in (2, 9, 15):
                fields[field] = value
        else:
            if wire == 2:
                size, pos = uint(data, pos, len(data))
            else:
                size = 8 if wire == 1 else 4
            if field in (1, 5, 6, 11):
                fields[field] = data[pos : pos + size]
            pos += size
        require(pos <= len(data), "Incomplete demo header")
    if local_tick is not None:
        require(
            fields.get(1) == b"PBDEMS2\0"
            and fields.get(5) == b"dl_midtown"
            and fields.get(2) == (1 << 64) - 1
            and fields.get(9) == 1
            and fields.get(11) == b"valve_demo_2"
            and fields.get(15) == local_tick
            and fields.get(6, b"").endswith(b"\\citadel"),
            "Unexpected local recording header",
        )
        return "dl_midtown"
    require(
        fields.get(1) == b"PBDEMS2\0" and fields.get(5) == b"start",
        "Only stock Midtown is supported",
    )
    require(
        re.search(
            rb"(?:^|/)citadel_v" + str(version).encode() + rb"/citadel\Z",
            fields.get(6, b""),
        ),
        "Demo version differs from the study",
    )
    return fields[5].decode("ascii")


def inspect_recording(
    path: Path, shot: Shot, rewrite: Path | None = None, *, local_tick=None
):
    require(
        local_tick is None
        or (shot.match is None and shot.view is None and rewrite is None),
        "Mixed practice and match inputs",
    )
    with (
        path.open("rb") as f,
        mmap.mmap(f.fileno(), 0, access=mmap.ACCESS_READ) as data,
    ):
        require(
            16 < len(data) < 1 << 31 and data[:8] == b"PBDEMS2\0", "Bad Source 2 replay"
        )
        require(hashlib.sha256(data).hexdigest() == shot.recording, "Replay changed")
        require(
            rewrite is not None or shot.recording == shot.original,
            "Missing rewrite receipt",
        )
        logical = hashlib.sha256()
        records = payload_bytes = 0
        info, groups = struct.unpack_from("<II", data, 8)
        pos = 16
        signon = 0
        tick = 0
        snapshots = []
        level = None
        ended = False
        trailer = []
        sync = False
        local_groups = 0
        while pos < len(data):
            offset = pos
            tag, pos = uint(data, pos, len(data))
            t, pos = uint(data, pos, len(data))
            size, pos = uint(data, pos, len(data))
            end = pos + size
            kind = tag & ~64
            records += 1
            require(
                end <= len(data) and size < 1 << 26, "Truncated or oversized record"
            )
            if rewrite is not None and kind in (7, 8):
                field, at = uint(data, pos, end)
                length, at = uint(data, at, end)
                require(
                    tag == kind and field == 26 and at + length == end,
                    "Noncanonical rewritten packet",
                )
                logical.update(struct.pack("<III", kind, t, length))
                logical.update(data[at:end])
                payload_bytes += length
            if ended:
                trailer.append((kind, offset, t))
                require(len(trailer) <= 2, "Extra command after the trailer")
            elif level is None:
                require(
                    tag == 1 and t == 0xFFFFFFFF and size <= 65536,
                    "Missing demo header",
                )
                level = header(data[pos:end], shot.version, local_tick=local_tick)
            elif not sync:
                require(
                    t == 0xFFFFFFFF
                    and (
                        kind in (3, 4, 5, 6, 8)
                        or (local_tick is not None and kind == 18 and size > 0)
                    ),
                    "Unexpected sign-on command",
                )
                local_groups += kind == 18
                signon += kind == 8
                sync = kind == 3
            elif kind == 7:
                require(t == tick + 1 and size > 0, "Missing or out-of-order packet")
                tick = t
            elif kind == 13:
                require(
                    t == tick
                    and t > 0
                    and size > 0
                    and (not snapshots or snapshots[-1][0] < t),
                    "Invalid snapshot",
                )
                snapshots.append((t, offset))
            else:
                require(
                    tag == 0 and size == 0 and t == tick, "Unsupported replay command"
                )
                ended = True
            pos = end
        require(
            signon
            and sync
            and (local_tick is None or (local_groups == 2 and signon == 10))
            and snapshots
            and shot.tick <= tick
            and trailer == [(15, groups, tick), (2, info, tick)],
            "Incomplete replay, invalid trailer or unreachable tick",
        )
        if rewrite is not None:
            audit = read_document(rewrite)
            expected = {
                "output_sha256": shot.recording,
                "source_sha256": shot.original,
                "records": records,
                "packets": signon + tick,
                "payload_bytes": payload_bytes,
                "snapshots": [list(x) for x in snapshots],
                "logical_sha256": logical.hexdigest(),
            }
            require(
                all(audit[key] == value for key, value in expected.items()),
                "Rewritten packet audit disagrees",
            )
        return Recording(level, signon, tuple(snapshots), tick)
