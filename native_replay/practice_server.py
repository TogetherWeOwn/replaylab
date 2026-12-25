"""Run the installed local match, with a private observer and the built-in recorder."""

import ctypes as C
import struct
import sys
import time
from dataclasses import dataclass
from pathlib import Path

from engine_host import F, I, P, S, require, rs

from client_start import B, Runtime, integer, invoke, ptr
from practice_config import (
    CAPTURE,
    Endpoints,
    PracticeSettings,
    check_local,
    local_session,
)


@dataclass(frozen=True)
class LocalMatch:
    rt: Runtime
    nss: int
    srv: int
    factory: int
    loop: int
    dispatcher: int
    context: C.Array
    settings: PracticeSettings
    endpoints: Endpoints

    @property
    def sv(self):
        return self.rt.modules["server"]._handle

    def check(self):
        require(
            ptr(self.nss + 0x150) == self.srv and integer(self.srv + 0x38) == 3,
            "Local match stopped",
        )
        check_local(invoke(self.srv, 46, P))
        self.settings.verify()
        self.endpoints.check()

    def pump(self):
        host = self.rt.host
        resource = host.interfaces["GameResourceServiceServerV001"]
        host.invoke(rs, 14, None)
        F(None, P)(self.rt.base + 0x1B01D0)(resource)
        F(None, P, P)(self.rt.base + 0xB3AB0)(self.srv, self.srv + 0x2F8)

    def shutdown(self):
        host, sv = self.rt.host, self.sv
        loop, nss, dispatcher, lf = self.loop, self.nss, self.dispatcher, self.factory
        ctx = C.addressof(self.context)
        endpoints = self.endpoints
        invoke(loop, 3, None, (P, ctx), (P, dispatcher))
        invoke(nss, 19, None, (P, dispatcher), (I, 1))
        endpoints.check()
        require(not ptr(nss + 0x150), "World did not close")
        invoke(loop, 1, None)
        invoke(lf, 3, None, (P, loop))
        decals = sv + 0x39DC2E0
        require(ptr(decals) == sv + 0x3160808, "unknown emitter")
        loaded = integer(decals + 32)
        if loaded:
            require(0 < loaded < 100 and ptr(sv + 0x4815B20), "invalid level data")
            invoke(decals, 4, None)
        require(not integer(decals + 32), "decal assets still active")
        host.invoke(rs, 5, None)
        endpoints.check()


def prerequisites(root):
    count = C.c_uint16.from_address(root + 0x2E).value
    idx = C.c_uint16.from_address(root + 0x28).value
    rows = ptr(root + 0x20)
    require(count < 60 and (not count or rows), "prerequisite list")
    jobs = []
    for n in range(count):
        require(idx < count, "unexpected order")
        row = rows + 40 * idx
        job = ptr(row)
        require(job and job not in jobs, "duplicate stage")
        jobs.append(job)
        idx = C.c_uint16.from_address(row + 0x22).value
    return jobs


def prepare(match, tasks):
    host, sv, base = match.rt.host, match.sv, match.rt.base
    host.invoke(rs, 14, None)
    require(
        len(tasks) == 4 and all(ptr(j) == sv + 0x2DFB080 for j in tasks[:3]),
        "stage list",
    )
    for j in tasks[:3]:
        n = integer(j + 0x10)
        require(0 <= n <= 40, "manifest count")
        for h in range(n):
            ref = ptr(ptr(j + 0x18) + 8 * h)
            if not host.invoke(rs, 24, B, (P, ref)):
                host.invoke(rs, 27, None, (P, ref))
        host.invoke(rs, 14, None)
        res = invoke(j, 3, I, (C.c_double, 0.0))
        require(res == 1, "level resource not ready")
    root = tasks[-1]
    require(ptr(root) == base + 0x523A28, "Server startup list changed")
    j, spawn, groups = prerequisites(root)
    require(
        ptr(spawn) == base + 0x523A70 and ptr(groups) == base + 0x523980,
        "Server startup stages changed",
    )
    require(ptr(j) == base + 0x5239D0, "server manifest prerequisite mismatch")
    resource = host.interfaces["GameResourceServiceServerV001"]
    n = integer(j + 0x18)
    require(ptr(j + 16) == resource and 0 <= n <= 100, "server resource session")
    for idx in range(n):
        h = ptr(ptr(j + 0x20) + 8 * idx)
        if h:
            invoke(resource, 30, None, (P, h))
    host.invoke(rs, 14, None)
    require(
        0 < integer(groups + 0x10) <= 128 and resource == base + 0x5BE0B0,
        "Expected local spawn groups",
    )
    start = time.monotonic()
    result = 0
    while not result and time.monotonic() - start < 20:
        result = invoke(root, 3, I, (C.c_double, sys.float_info.max))
        if not result:
            match.pump()
    require(result == 1, "Server map not ready")
    match.check()


def start(rt, options, endpoints):
    host, base, sv = rt.host, rt.base, rt.modules["server"]._handle
    nss = host.interfaces["NetworkServerService_001"]
    ns = host.interfaces["NetworkSystemVersion001"]
    require(
        ptr(sv + 0x4558360) and not ptr(nss + 0x150) and not integer(ns + 0x98),
        "Previous server or missing navigation",
    )
    kv = local_session(rt)
    endpoints.check()
    settings = PracticeSettings(rt, options)
    mgr = host.interfaces["EngineServiceMgr001"]
    dispatcher = invoke(mgr, 28, P)
    token = ptr(rt.base + 0x5B8760)
    require(
        dispatcher
        and dispatcher == mgr + 0x178
        and not integer(dispatcher)
        and token
        and S.from_address(rt.base + 0x5B8768).value == b"EventModInitialized_t",
        "event registration",
    )
    require(
        F(B, P, P, P, P)(rt.base + 0x46B20)(
            dispatcher, C.create_string_buffer(96), None, token
        ),
        "mod startup cancelled",
    )
    endpoints.check()
    require(
        B.from_address(sv + 0x38C97F0).value
        and F(P, P, I)(sv + 0x8215C0)(sv + 0x38C97C0, 1),
        "required bot profiles unavailable",
    )
    lf = sv + 0x39DFE60
    require(
        ptr(lf) == sv + 0x3176250 and not ptr(sv + 0x455FF18),
        "local game factory unavailable",
    )
    loop = invoke(lf, 2, P)
    require(
        loop and ptr(loop) == sv + 0x3178DD0 and ptr(sv + 0x455FF18) == loop + 16,
        "loop mismatch",
    )
    tasks = []

    def enqueue(this, job):
        tasks.append(job)

    add = F(None, P, P)(enqueue)
    table = (P * 1)(C.cast(add, P).value)
    sink = P(C.addressof(table))
    ok = invoke(loop, 0, B, (P, kv), (P, C.addressof(sink)))
    srv = ptr(nss + 0x150)
    require(ok and srv and ptr(srv) == base + 0x4EA650, "Unexpected local world")
    check_local(invoke(srv, 46, P))
    endpoints.check()
    context = C.create_string_buffer(C.string_at(base + 0x8B8350, 40), 96)
    match = LocalMatch(rt, nss, srv, lf, loop, dispatcher, context, settings, endpoints)
    prepare(match, tasks)
    require(
        invoke(mgr, 28, P) == dispatcher and not integer(dispatcher),
        "Server dispatcher not available",
    )
    ctx = C.addressof(context)
    invoke(loop, 4, None, (P, dispatcher), (I, 0))
    invoke(nss, 19, None, (P, dispatcher), (I, 0))
    invoke(loop, 2, None, (P, ctx), (P, dispatcher))
    endpoints.check()
    require(
        ptr(loop + 0x460) == srv and B.from_address(loop + 0x6E).value,
        "activation failed",
    )
    match.check()
    settings.apply(CAPTURE)
    return match


def one_tick(match):
    base, sv, srv = match.rt.base, match.sv, match.srv
    dispatcher, nss, ctx = match.dispatcher, match.nss, C.addressof(match.context)

    def tell(rva, event):
        tag = ptr(base + rva)
        name = S.from_address(base + rva + 8).value.decode()
        require(tag and name.startswith("EventServer"), "non-server event")
        ok = F(B, P, P, P, P)(base + 0x46B20)(dispatcher, event, None, tag)
        require(ok and ptr(nss + 0x150) == srv, "session lost")

    srvstep = C.create_string_buffer(C.string_at(ctx, 40), 96)
    struct.pack_into("<BB", srvstep, 40, 1, 1)
    C.memmove(C.addressof(srvstep) + 48, base + 0x533730, 16)
    simtick = C.create_string_buffer(C.string_at(ctx, 40), 96)
    struct.pack_into("<BB", simtick, 40, 1, 1)
    post = C.create_string_buffer(C.string_at(srvstep, 96), 97)
    struct.pack_into("<B", post, 48, 1)
    last = (C.c_ubyte * 16)(1)
    tell(0x5B8A70, srvstep)
    tell(0x5B9330, srvstep)
    tell(0x5B93A0, srvstep)
    tell(0x5B9250, simtick)
    tell(0x5B92C0, last)
    tell(0x5B9170, post)
    tell(0x5B8AE0, srvstep)
    jobsys = sv + 0x39DDF30
    require(
        ptr(jobsys) == sv + 0x3168008
        and ptr(ptr(jobsys) + 48 * 8) == sv + 0x1D41BF0
        and ptr(sv + 0x39D6330) == ptr(base + 0x5B8610),
        "game job scheduling not registered",
    )
    delta = C.c_float.from_address(srv + 0xAC).value
    require(delta == 0.015625, "unexpected tick interval")
    clk = integer(srv + 0x44)
    pending = integer(sv + 0x48167A0)
    if pending or clk < 70:
        invoke(jobsys, 48, B, (P, (C.c_float * 1)(delta)))
    if clk < 76 or not clk % 64:
        match.check()


def spectator_server(match):
    rt, srv = match.rt, match.srv
    ns = rt.host.interfaces["NetworkSystemVersion001"]
    tier, base = rt.modules["tier0"], rt.base
    endpoints = match.endpoints
    match.check()
    require(
        not ptr(base + 0x8B7080)
        and not ptr(base + 0x8B7088)
        and ptr(base + 0x8B4550) == srv,
        "unexpected additional server",
    )
    net = integer(base + 0x5B7618)
    rate = match.settings.refs["tv_snapshotrate"]
    require(
        rate
        and rate[1] == ptr(base + 0x874278)
        and net == 2
        and integer(srv + 64) == 1
        and net < integer(ns + 0x98),
        "unexpected local channels",
    )
    fps = C.c_float.from_address(rate[1] + 0x58).value
    require(fps == 64 and ptr(srv + 0x3A0), "unexpected default network settings")
    mem = P.in_dll(tier, "g_pMemAlloc").value
    obj = invoke(mem, 1, P, (C.c_size_t, 0x2F9CB0))
    require(obj, "memory unavailable")
    tv = F(P, P, I, P, B, I, C.c_float)(base + 0x127930)(
        obj, net, ptr(srv + 0x3A0), False, 0, fps
    )
    require(
        tv == obj
        and ptr(tv) == base + 0x4FFF18
        and ptr(tv + 0x740)
        and ptr(ptr(tv + 0x740) + 0x4F0) == tv,
        "observer creation failed",
    )
    endpoints.check()
    opts = invoke(srv, 46, P)
    check_local(opts)
    F(None, P, P, P)(base + 0xAA4D0)(tv, opts, ptr(srv + 0x170) or base + 0x4D532F)
    check_local(invoke(tv, 46, P))
    endpoints.check()
    require(S(base + 0x4EE758).value == b"SourceTV", "local spectator name")
    idx = I(-1)
    F(P, P, P, S, P)(base + 0xAC330)(srv, C.addressof(idx), b"SourceTV", tv + 0x718)
    require(0 <= idx.value < integer(srv + 0x268), "no room for spectator")
    spectator = ptr(ptr(srv + 0x270) + 8 * idx.value)
    require(spectator and ptr(spectator + 0x50) == srv, "server spectator not present")
    F(None, P, P)(base + 0x127E60)(tv, spectator)
    endpoints.check()
    require(
        integer(tv + 0x38) == 3 and ptr(tv + 0x748) == spectator,
        "local observer failed",
    )
    return tv


def start_recording(match, tv, output: Path):
    rt = match.rt
    host, tier, base = rt.host, rt.modules["tier0"], rt.base
    dest = output / "practice.dem"
    filename = str(dest).encode("ascii")
    require(
        not dest.exists() and dest.absolute() == dest and len(filename) < 248,
        "bad local recording destination",
    )
    for label in (b"MOD", b"DEFAULT_WRITE_PATH", b"GAME"):
        host.invoke(
            "VFileSystem017",
            31,
            None,
            (S, str(output).encode("ascii")),
            (S, label),
            (I, 0),
            (I, 2),
            (I, 0),
        )
    backend = ptr(tv + 0x740)
    rec = backend + 0x1C8
    require(
        ptr(rec) == base + 0x4FFE20 and not invoke(rec, 9, B), "unavailable recorder"
    )
    match.check()
    mem = P.in_dll(tier, "g_pMemAlloc").value
    request = invoke(mem, 1, P, (C.c_size_t, 0x110))
    require(
        request and ptr(base + 0x502870) == base + 0x135C30, "record API unavailable"
    )
    C.memset(request, 0, 0x110)
    P.from_address(request).value = base + 0x502868
    C.memmove(request + 8, filename, len(filename))
    item = P(request)
    F(I, P, P)(base + 0x4D5E0)(backend + 0x550, C.addressof(item))
    return rec, dest


def sample(sv, slots):
    system = ptr(sv + 0x4559388)
    require(system, "Missing entity system")
    actors = []
    for index in slots:
        data = ptr(system + 16 + (index // 512) * 8)
        if not data:
            continue
        ident = data + (index % 512) * 112
        obj = ptr(ident)
        ref = integer(ident + 16) & 0xFFFFFFFF
        if (
            not obj
            or ref & 32767 != index
            or S.from_address(ident + 32).value != b"player"
        ):
            continue
        require(ptr(obj + 16) == ident, "Player identity changed")
        serial = ((ref >> 15) - (integer(ident + 0x30) & 1)) & 0x1FFFF
        body = ptr(obj + 0x30)
        node = body + 0x80 if body else 0
        require(node and ptr(node + 0x30) == obj, "Player pose unavailable")
        model = ptr(node + 0x1C0)
        actors.append(
            {
                "entity": index,
                "serial": serial,
                "team": C.c_ubyte.from_address(obj + 0x348).value,
                "hero_id": integer(obj + 0x1368),
                "alive": integer(obj + 0x2D0) > 0,
                "model_loaded": bool(model and ptr(model)),
                "origin": list(struct.unpack("<fff", C.string_at(node + 0xC8, 12))),
            }
        )
    return actors


def simulate(rt, options, output, seconds, endpoints):
    match = start(rt, options, endpoints)
    tv = spectator_server(match)
    rec, dest = start_recording(match, tv, output)
    srv = match.srv
    first = integer(srv + 0x44) + 1
    count = seconds * 64
    samples = []
    slots = range(16384)
    for step in range(count + 1):
        require(
            ptr(match.nss + 0x150) == srv and integer(srv + 0x38) == 3, "Server stopped"
        )
        match.pump()
        one_tick(match)
        invoke(tv, 19, None)
        tick = integer(srv + 0x44)
        require(tick == first + step, "Server tick skipped")
        if step >= 4 * 64:
            require(
                invoke(rec, 9, B)
                and invoke(rec, 6, I) == step - 1
                and integer(tv + 0x44) == tick - 1,
                "Recorder fell behind",
            )
            rows = sample(match.sv, range(16384) if step % 64 == 0 else slots)
            if step % 64 == 0:
                slots = [a["entity"] for a in rows]
            samples.append({"tick": step, "server_tick": tick, "players": rows})
    match.check()
    invoke(tv, 4, None)
    require(
        not invoke(rec, 9, B) and invoke(rec, 6, I) == count and dest.is_file(),
        "Incomplete recording",
    )
    F(None, P, I)(rt.base + 0x127BC0)(tv, 1)
    endpoints.check()
    match.shutdown()
    return first, samples
