"""Drive the installed demo player and its local DEMO channel. No matchmaking or server loop."""

import ctypes as C
import hashlib
import os
import struct
import time
from contextlib import contextmanager
from dataclasses import dataclass
from pathlib import Path

from engine_host import F, I, P, S, require, rs

from client_plan import Recording, Shot
from client_start import B, Runtime, integer, invoke, ptr, shown

WARMUP = 8


@dataclass(frozen=True)
class Player:
    runtime: Runtime
    jobs: tuple[int, ...]
    local: int
    channel: int
    dispatcher: int
    entities: int
    demo: int
    metadata: dict

    @property
    def tick(self):
        return integer(self.local + 0x254)

    @property
    def relative(self):
        return self.tick - integer(self.demo + 0x200)

    def verify(self):
        require(
            ptr(self.runtime.base + 0x5BA440) == self.demo
            and invoke(self.demo, 11, B)
            and ptr(self.local + 0xF0) == self.channel,
            "Lost replay",
        )
        tag = ptr(self.channel + 0x8FB0)
        require(tag and C.string_at(tag, 5) == b"DEMO\0", "Not a replay channel")

    def read(self):
        self.verify()
        return invoke(self.demo, 22, P)

    def deliver(self, pkt):
        self.verify()
        require(
            pkt and ptr(pkt + 0x50) and 1 <= integer(pkt + 0x74) <= 16777216,
            "Invalid demo packet",
        )
        require(
            invoke(self.channel, 72, B, (P, pkt)) and invoke(self.channel, 73, B),
            "Packet rejected by client",
        )

    def pump(self):
        self.runtime.host.invoke(rs, 14, None)
        F(None, P)(self.runtime.base + 0x68FB0)(self.local)


def prerequisites(rt, path, level):
    base = rt.base
    ns = rt.host.interfaces["NetworkClientService_001"]
    tier = rt.modules["tier0"]
    demo_path = os.fsencode(path)
    kv = F(P, S, S, P)(("?FromString@KeyValues@@SAPEAV1@PEBD0PEAPEBD@Z", tier))(
        b"Game", b"", None
    )
    require(kv, "KeyValues service")
    setarg = F(None, P, S, S)(("?SetString@KeyValues@@QEAAXPEBD0@Z", tier))
    for key, value in (
        (b"mode", b"remoteclient"),
        (b"levelname", level.encode("ascii")),
        (b"demofile", demo_path),
    ):
        setarg(kv, key, value)
    tasks = []
    add = F(None, P, P)(lambda this, job: tasks.append(job))
    table = (P * 1)(C.cast(add, P).value)
    sink = P(C.addressof(table))
    invoke(
        ns,
        25,
        None,
        (I, 2),
        (S, b"GameSessionManifest"),
        (S, demo_path),
        (B, False),
        (P, C.addressof(sink)),
        (P, kv),
    )
    root = ptr(ns + 0x98)
    require(
        root and tasks == [root] and ptr(root) - base == 0x522068,
        "session not enqueued",
    )
    count = C.c_uint16.from_address(root + 0x2E).value
    idx = C.c_uint16.from_address(root + 0x28).value
    rows = ptr(root + 0x20)
    require(count == 6 and rows, "client startup shape")
    jobs = []
    for n in range(count):
        require(idx < count, "unexpected order")
        row = rows + 40 * idx
        job = ptr(row)
        require(job and job not in jobs, "duplicate stage")
        jobs.append(job)
        idx = C.c_uint16.from_address(row + 0x22).value
    expected = [0x522220, 0x522300, 0x5221C8, 0x522160, 0x522128, 0x522290]
    require(
        idx == 65535 and [ptr(j) - base for j in jobs] == expected,
        "Unexpected demo prerequisites",
    )
    rt.host.buffers.extend((add, table, sink))
    return tuple(jobs)


def index_client(client, player, recording):
    count = integer(client + 0x188)
    stream = ptr(client + 0x190)
    require(
        0 <= count <= recording.last_tick * 128 and (not count or stream),
        "Invalid ability index",
    )
    event_digest = hashlib.sha256()
    for idx in range(count):
        row = stream + 24 * idx
        tick, player_id, caster = struct.unpack("<III", C.string_at(row, 12))
        name = S.from_address(row + 16).value or b""
        require(len(name) < 257, "ability name length")
        event_digest.update(struct.pack("<IIII", tick, player_id, caster, len(name)))
        event_digest.update(name)
    snapshots = integer(player + 0x18A8)
    rows = ptr(player + 0x18B0)
    require(snapshots == len(recording.snapshots) and rows, "Invalid snapshot count")
    entries = tuple(struct.iter_unpack("<ii", C.string_at(rows, 8 * snapshots)))
    require(entries == recording.snapshots, "The engine indexed different seek points")
    return {
        "snapshots": snapshots,
        "abilities": count,
        "ability_sha256": event_digest.hexdigest(),
    }


def start_player(rt: Runtime, path: Path, recording: Recording):
    base, client_api = rt.base, rt.client
    host = rt.host
    loop = rt.loop
    ns = host.interfaces["NetworkClientService_001"]
    client = host.interfaces["Source2Client002"]
    mgr = host.interfaces["EngineServiceMgr001"]
    jobs = prerequisites(rt, path, recording.level)
    result = invoke(jobs[0], 3, I)
    require(result == 1 and invoke(ns, 23, P), "game client failed")
    entity_factory = client_api.entity_factory
    require(
        ptr(entity_factory) == client_api.entity_factory_type,
        "Source2EntitySystem missing",
    )
    resource = host.interfaces["GameResourceServiceClientV001"]
    require(
        ptr(client_api.game_resources) == resource, "unbound game resource interface"
    )
    code = bool(ptr(client_api.entity_system))
    stateptr = ptr(client_api.entity_system)
    require(
        code and stateptr and ptr(stateptr + 0x2110), "missing client entity manager"
    )
    dispatcher = invoke(mgr, 28, P)
    require(
        dispatcher
        and dispatcher == mgr + 0x178
        and not I.from_address(dispatcher).value,
        "engine loop queue missing",
    )
    before_count = I.from_address(dispatcher + 0x20).value
    invoke(loop, 4, None, (P, dispatcher), (I, 0))
    after_count = I.from_address(dispatcher + 0x20).value
    require(ptr(resource + 0x58) == stateptr, "game resource system disconnected")
    player = base + 0x632F68
    file = player + 0x20
    require(
        ptr(player) == base + 0x4D9ED8
        and ptr(file) == base + 0x4DA030
        and not ptr(file + 0x28),
        "player state",
    )
    require(
        after_count > before_count and ptr(stateptr) == client_api.entity_system_type,
        "Client did not register its callbacks",
    )
    try:
        result = invoke(jobs[1], 3, I)
    finally:
        resources = ptr(player + 0x19B0)
        if resources:
            host.invoke(rs, 27, None, (P, resources))
    require(
        result == 1 and resources and host.invoke(rs, 24, B, (P, resources)),
        "Playback resource load failed",
    )
    metadata = index_client(client, player, recording)
    metadata["resources"] = integer(resources + 0x10)
    local = invoke(ns, 23, P)
    channel = ptr(local + 0xF0)
    require(
        channel and ptr(channel) == rt.modules["networksystem"]._handle + 0x238D80,
        "Missing DEMO channel",
    )
    p = Player(rt, jobs, local, channel, dispatcher, stateptr, player, metadata)
    p.verify()
    return p


def load_world(p: Player, level):
    rt = p.runtime
    host, jobs, local, client_api = rt.host, p.jobs, p.local, rt.client
    resource = host.interfaces["GameResourceServiceClientV001"]
    task = jobs[2]
    n = integer(task + 0x18)
    count = integer(task + 0x48)
    require(
        ptr(task + 0x10) == resource and 0 <= count <= 32 and 0 <= n <= 100,
        "unexpected load list",
    )
    for i in range(count):
        secondary = ptr(ptr(task + 0x50) + 8 * i)
        require(
            ptr(secondary) == client_api.manifest_task_type, "unexpected load operation"
        )
        require(0 <= integer(secondary + 16) <= 200, "unexpected secondary resources")
        for j in range(integer(secondary + 16)):
            handle = ptr(ptr(secondary + 24) + 8 * j)
            if handle and not host.invoke(rs, 24, B, (P, handle)):
                host.invoke(rs, 27, None, (P, handle))
    for i in range(n):
        h = ptr(ptr(task + 0x20) + i * 8)
        if h:
            invoke(resource, 30, None, (P, h))
    host.invoke(rs, 14, None)
    code = invoke(task, 3, I, (I, 0))
    groups = jobs[3]
    require(
        code == 1
        and (1 if level == "dl_midtown" else 2) <= integer(groups + 0x18) <= 4096
        and ptr(groups + 0x20),
        "Unexpected map group count",
    )
    ids = [integer(ptr(groups + 0x20) + 4 * k) for k in range(integer(groups + 0x18))]
    limit = time.monotonic() + 32
    while C.c_uint16.from_address(local + 0x3F0).value != 65535:
        require(time.monotonic() < limit, "Timed out loading the map")
        p.pump()
    group_names = []
    for index in ids:
        geo = F(P, P, I)(rt.base + 0x80240)(local, index)
        require(geo, "Missing map group")
        name = invoke(geo, 0, S)
        require(name, "Unnamed map group")
        if not invoke(geo, 1, S):
            ref = invoke(ptr(local + 0x3A8), 16, P, (I, index))
            require(ref, "Missing world reference")
            try:
                require(invoke(ref, 2, B), "World not ready")
            finally:
                invoke(ref, 1, None)
        group_names.append(name.decode("ascii"))
    if level == "dl_midtown":
        require(group_names == ["dl_midtown"], "Unexpected practice world")
    else:
        require(
            level == "start" and "start" in group_names and "dl_midtown" in group_names,
            "Unexpected world",
        )
    require(
        invoke(groups, 3, I, (I, 0)) == 1 and invoke(jobs[4], 3, I, (I, 0)) == 1,
        "World or shaders are not ready",
    )
    p.verify()
    require(invoke(jobs[5], 3, I, (I, 0)) == 1, "Replay did not resume")
    return group_names


@dataclass(frozen=True)
class World:
    player: Player
    session: int
    ctx: int
    groups: list[str]


@contextmanager
def activate(p: Player, groups):
    rt = p.runtime
    host, base, loop = rt.host, rt.base, rt.loop
    local, dispatcher = p.local, p.dispatcher
    ns = host.interfaces["NetworkClientService_001"]
    parent, chain, hwnd = rt.surface.window, rt.surface.chain, rt.surface.hwnd
    session = ptr(loop + 0x60)
    require(
        session
        and session == ptr(local + 0x3A8)
        and invoke(session, 8, P) == ptr(session + 0x32C8)
        and ptr(session + 0x32C8),
        "invalid native session",
    )
    rend = host.interfaces["RenderService_001"]
    require(not integer(session + 0xFC) and not ptr(base + 0x8B83C0), "already active")
    context = C.create_string_buffer(C.string_at(base + 0x8B8350, 40), 96)
    ctx = C.addressof(context)
    require(
        ptr(ctx) == parent and ptr(ctx + 8) == chain and not shown(hwnd),
        "expected hidden target",
    )
    require(
        invoke(ns, 23, P) == local and ptr(ptr(ns) + 19 * 8) == base + 0x1CE090,
        "invalid event service",
    )
    invoke(ns, 19, None, (P, dispatcher), (I, 0))
    invoke(rend, 19, None, (P, dispatcher), (I, 0))
    invoke(rend, 14, None, (P, ctx), (P, dispatcher))
    primary = rt.pipeline
    require(
        primary and ptr(primary) and not ptr(session + 0xE0), "missing world pipeline"
    )
    invoke(session, 6, None, (P, primary))
    require(invoke(session, 7, P) == primary, "world pipeline binding failed")
    bridge = base + 0x8B5E50
    require(
        ptr(bridge) == base + 0x530B20
        and ptr(bridge + 64) == base + 0x530BF0
        and not ptr(bridge + 0x118),
        "bridge mismatch",
    )
    loopref = P.from_address(bridge + 0x118)
    loopref.value = loop
    bridge_name = S(base + 0x530040).value
    invoke(rend, 23, None, (S, bridge_name), (I, 1000), (P, bridge + 64))
    invoke(loop, 2, None, (P, ctx), (P, dispatcher))
    try:
        require(
            ptr(loop + 0x60) == session and ptr(base + 0x8B83C0) == session,
            "World activation failed",
        )
        yield World(p, session, ctx, groups)
    finally:
        invoke(rend, 24, None, (P, bridge + 64))
        require(loopref.value == loop, "loop owner")
        loopref.value = None
        invoke(loop, 3, None, (P, ctx), (P, dispatcher))
        invoke(rend, 15, None, (P, ctx), (P, dispatcher))
        invoke(rend, 19, None, (P, dispatcher), (I, 1))
        invoke(ns, 19, None, (P, dispatcher), (I, 1))


def seek(p: Player, recording: Recording, shot: Shot):
    target = shot.tick - WARMUP
    require(
        p.relative == 1 and p.tick - p.relative == shot.engine_tick - shot.tick,
        "Recording clock does not match the camera",
    )
    invoke(p.demo, 19, None, (I, target), (I, 0))
    for i in range(recording.last_tick + 1):
        pkt = p.read()
        if not pkt:
            p.pump()
            pkt = p.read()
        require(pkt, "Ended before the requested frame")
        p.deliver(pkt)
        if (recording.signon + i + 1) % 8 == 0:
            p.pump()
        require(p.relative <= target, "Engine advanced past the target")
        if p.relative == target:
            require(integer(p.demo + 0x208) == target, "Seek interrupted")
            for _ in range(2):
                require(not p.read(), "Unexpected packet at end of seek")
                if integer(p.demo + 0x208) == -1:
                    break
            require(
                integer(p.demo + 0x208) == -1
                and p.relative == target
                and integer(p.demo + 0x22C) == target,
                "Unfinished seek",
            )
            return
    raise ValueError("Did not reach requested tick")


@contextmanager
def playback(rt: Runtime, path: Path, recording: Recording, shot: Shot):
    p = start_player(rt, path, recording)
    with path.open("rb") as stream:
        for i in range(recording.signon + 1):
            pkt = p.read()
            if not pkt:
                break
            stream.seek(ptr(pkt + 0x68))
            require(
                stream.read(1) in (b"\x08", b"\x48"),
                "Missing resource pause during sign-on",
            )
            p.deliver(pkt)
        require(
            not pkt and B.from_address(p.jobs[2] + 0x68).value,
            "Missing startup resources",
        )
        groups = load_world(p, recording.level)
        with activate(p, groups) as world:
            for j in range(i, recording.signon + 1):
                pkt = p.read()
                require(pkt, "Missing sign-on record")
                stream.seek(ptr(pkt + 0x68))
                expected = 8 if j < recording.signon else 7
                require(
                    stream.read(1) in (bytes([expected]), bytes([expected | 64])),
                    "Unexpected packet type during sign-on",
                )
                p.deliver(pkt)
            seek(p, recording, shot)
            yield world
