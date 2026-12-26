"""Provenance and independent playback checks for locally recorded bot matches."""

import ctypes as C
import itertools
import math
from dataclasses import dataclass
from pathlib import Path

from engine_host import require, sha

from client_demo import WARMUP
from client_plan import (
    Shot,
    Subject,
    confirm_loaded,
    inspect_recording,
    natural,
    read_document,
    steam_build,
    vector,
)
from practice_config import CAPTURE, PROFILES, UNAVAILABLE, practice_options

SOURCE = "valve_local_practice"
RATE = 64
BEGIN = 4 * RATE
MIN_SECONDS = 8
MAX_SECONDS = 300


def build_identity(game: Path):
    build = steam_build(game)
    install = game / "citadel"
    info = dict(
        v.split("=", 1)
        for v in (install / "steam.inf").read_text().splitlines()
        if "=" in v
    )
    version = int(info["ClientVersion"])
    require(
        version > 0
        and version == int(info["ServerVersion"])
        and int(info["appID"]) == 1422450,
        "Client and server must match",
    )
    packages = (
        "steam.inf",
        "pak01_dir.vpk",
        "shaders_pc_dir.vpk",
        "shaders_vulkan_dir.vpk",
        "maps/dl_midtown.vpk",
    )
    return {
        "build": build,
        "version": version,
        "packages": {v: sha(install / v) for v in packages},
        "profiles": {
            v: sha(Path(__file__).with_name(v))
            for v in ("client_modules.json", "profile.json")
        },
    }


def seconds_ok(seconds):
    require(
        natural(seconds) and MIN_SECONDS <= seconds <= MAX_SECONDS,
        "Unsupported recording length",
    )
    return seconds


def validate_sample(row, first, t):
    players = row["players"]
    require(
        natural(row["tick"])
        and row["tick"] == t
        and natural(row["server_tick"])
        and row["server_tick"] == first + t,
        "Out-of-order player sample",
    )
    require(
        isinstance(players, list) and len(players) == 12, "Incomplete practice roster"
    )
    indices = set()
    teams = []
    for p in players:
        idx = p["entity"]
        require(
            natural(idx)
            and 0 < idx < 16384
            and idx not in indices
            and natural(p["serial"])
            and p["serial"] < 1 << 17
            and natural(p["team"])
            and natural(p["hero_id"])
            and p["hero_id"] > 0
            and type(p["alive"]) is bool
            and type(p["model_loaded"]) is bool,
            "Invalid server player sample",
        )
        indices.add(idx)
        teams.append(p["team"])
        vector(p["origin"], 3)
    require(sorted(teams) == [2] * 6 + [3] * 6, "Unexpected team sizes")


def validate_audit(doc, seconds):
    first = doc["tick_zero"]
    last = seconds_ok(seconds) * RATE
    samples = doc["samples"]
    require(
        natural(first)
        and first > 0
        and isinstance(samples, list)
        and len(samples) == last - BEGIN + 1,
        "Missing practice ticks",
    )
    for t, row in enumerate(samples, BEGIN):
        validate_sample(row, first, t)
    return first, last


@dataclass(frozen=True)
class Practice:
    build: dict
    digest: str
    first: int
    last: int
    samples: list
    audit_hash: str
    receipt_hash: str

    def sample(self, tick):
        require(
            natural(tick) and BEGIN <= tick <= self.last,
            "Missing playback reference tick",
        )
        return self.samples[tick - BEGIN]

    def views(self, options):
        first = self.request(options.tick, options.players, options.camera)
        if not options.also_view:
            return {".": first}
        require(options.measure, "Additional views require --measure")
        shots = {"view-000": first}
        for n, args in enumerate(options.also_view, 1):
            players = list(map(int, args[:2]))
            camera = list(map(float, args[2:]))
            shots[f"view-{n:03}"] = self.request(options.tick, players, camera)
        return shots

    def request(self, tick, players, pose):
        require(
            natural(tick) and BEGIN + WARMUP <= tick < self.last,
            "Use a recorded tick with lead-in and a following packet",
        )
        then = self.sample(tick - WARMUP)["players"]
        now = self.sample(tick)["players"]
        previous = {p["entity"]: p for p in then}
        choices = {}
        for p in now:
            prior = previous.get(p["entity"])
            if (
                prior
                and p["alive"]
                and p["model_loaded"]
                and prior["alive"]
                and prior["model_loaded"]
                and all(prior[k] == p[k] for k in ("serial", "hero_id", "team"))
            ):
                choices[p["entity"]] = p
        if players is None:
            pairs = [
                (a, b)
                for a, b in itertools.combinations(sorted(choices), 2)
                if math.dist(choices[a]["origin"], choices[b]["origin"]) >= 64
            ]
            require(pairs, "No distinct pair of standing players")
            players = min(
                pairs, key=lambda ids: math.dist(*(choices[k]["origin"] for k in ids))
            )
        require(
            len(players) == 2
            and players[0] != players[1]
            and all(natural(v) and v in choices for v in players),
            "Unavailable practice subjects",
        )
        a, b = [subject(choices[k]) for k in players]
        if pose is None:
            pose = pair_camera(a.origin, b.origin)
        x, y, z, pitch, yaw = vector(pose, 5)
        require(
            any((x, y, z)) and -89 <= pitch <= 89 and abs(yaw) <= 360,
            "Unsupported practice camera",
        )
        return Shot(
            None,
            None,
            tick,
            self.first + tick,
            (x, y, z, pitch, yaw, 0.0),
            a,
            b,
            self.digest,
            self.digest,
            self.build["version"],
            self.build["build"],
        )


def subject(row):
    return Subject(row["entity"], row["serial"] & 1023, vector(row["origin"], 3))


def pair_camera(a, b):
    x, y, z = [(p + q) * 0.5 for p, q in zip(a, b)]
    yaw = math.atan2(b[1] - a[1], b[0] - a[0]) + math.pi / 2
    distance = max(230.0, math.dist(a, b) * 0.93)
    return [
        x - distance * math.cos(yaw),
        y - distance * math.sin(yaw),
        z + 108.0,
        math.degrees(math.atan2(64.0, distance)),
        math.degrees(yaw),
    ]


def load_practice(directory, game, expected_seconds=None):
    require(
        directory.is_dir()
        and {f.name for f in directory.iterdir()}
        == {"match.json", "practice.dem", "audit.json"},
        "Incomplete practice directory",
    )
    for f in directory.iterdir():
        require(
            f.is_file() and not f.is_symlink() and 0 < f.stat().st_size < 1 << 29,
            "Unexpected practice file",
        )
    receipt = directory / "match.json"
    audit = directory / "audit.json"
    demo = directory / "practice.dem"
    doc = read_document(receipt)
    confirm_loaded(game, doc.get("loaded_modules"), practice=True)
    seconds = seconds_ok(doc["seconds"])
    require(
        (expected_seconds is None or expected_seconds == seconds)
        and doc["schema"] == 1
        and doc["source"] == SOURCE
        and doc["labels_produced"] is False
        and doc["map"] == "dl_midtown"
        and doc["tick_rate"] == RATE
        and doc["profiles"] == PROFILES
        and doc["recording_options"] == CAPTURE
        and doc["unavailable"] == sorted(UNAVAILABLE)
        and natural(doc["endpoint_checks"])
        and doc["endpoint_checks"] >= seconds
        and doc["engine"] == build_identity(game)
        and doc["settings"] == practice_options(game),
        "Invalid source or changed game files",
    )
    digest = sha(demo)
    audit_hash = sha(audit)
    require(
        doc["replay_sha256"] == digest and doc["audit_sha256"] == audit_hash,
        "Practice recording or audit has changed",
    )
    payload = read_document(audit)
    first, last = validate_audit(payload, seconds)
    require(
        payload["replay_sha256"] == digest
        and first == doc["tick_zero"]
        and last == doc["packets"],
        "Practice clocks or files disagree",
    )
    return Practice(
        doc["engine"], digest, first, last, payload["samples"], audit_hash, sha(receipt)
    )


def recording_for(demo, practice, shot):
    recording = inspect_recording(demo, shot, local_tick=practice.first)
    require(
        recording.last_tick == practice.last and recording.level == "dl_midtown",
        "Incomplete local match",
    )
    return recording


def check_players(p, practice):
    from client_start import integer
    from client_view import actor, current_members, entity

    sample = practice.sample(p.relative)
    require(p.tick == sample["server_tick"], "Wrong server tick")
    expected = {row["entity"]: row for row in sample["players"]}
    bits = current_members(p)
    found = set()
    for i in range(bits.bit_length()):
        if not (bits & (1 << i)):
            continue
        obj, serial, label = entity(p, i)
        if label != b"player":
            continue
        require(i in expected and i not in found, "Unexpected player")
        row = expected[i]
        want = subject(row)
        _, result = actor(p, want, False)
        require(
            serial == want.serial
            and integer(obj + 0x1640) == row["hero_id"]
            and C.c_ubyte.from_address(obj + 0x3EF).value == row["team"]
            and result["scene_origin"] == want.origin,
            "Player identity, team or position disagrees with recorded server tick",
        )
        found.add(i)
    require(found == set(expected), "Missing player on playback")
    return len(found)


def audit_summary(practice, shot, frame):
    require(len(frame["subjects"]) == 2, "Expected two subjects")
    matches = []
    for view, sub in zip(frame["subjects"], (shot.hero, shot.unit), strict=True):
        xyz = vector(list(view["scene_origin"]), 3)
        matching_ticks = []
        for t in range(shot.tick - WARMUP, shot.tick + 1):
            if any(
                subject(p) == Subject(sub.entity, sub.serial, xyz)
                for p in practice.sample(t)["players"]
                if p["entity"] == sub.entity
            ):
                matching_ticks.append(t)
        matches.append({"entity": sub.entity, "matching_origin_ticks": matching_ticks})
    return {
        "scene_position_checks": matches,
        "source": SOURCE,
        "receipt_sha256": practice.receipt_hash,
        "audit_sha256": practice.audit_hash,
        "checked_before_draw_tick": shot.tick - WARMUP,
        "checked_server_tick": shot.engine_tick - WARMUP,
        "verified_players": len(practice.sample(shot.tick - WARMUP)["players"]),
    }
