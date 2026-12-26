"""Advance real client events and read a settled spectator view from its own swap chain."""

import ctypes as C
import re
import struct
from collections import Counter
from contextlib import contextmanager
from dataclasses import dataclass

from engine_host import F, I, P, S, require, rs

from client_demo import WARMUP, World
from client_plan import EventSubject, FollowShot, Shot
from client_start import B, integer, invoke, ptr, shown
from client_view import (
    D,
    Float,
    actor,
    camera_at,
    class_id,
    completed,
    frame_identities,
    free_camera,
    spectator,
)


@contextmanager
def observe_renderer(tier):
    critical = set()
    warnings = Counter()
    missing_assets = set()

    def record(this, ctx, msg):
        if not msg:
            return
        s = msg.decode("ascii", "replace").lower()
        for code in (
            "createtexture2d failed",
            "failed to allocate scratch",
            "failed to create texture",
            "failed to create rendertarget",
            "texture missing",
            "0 resolution",
            "zero sized",
            "invalid texture",
            "create texture failed",
            "invalid size",
            "device removed",
            "device hung",
            "device lost",
            "d3d error",
            "e_invalidarg",
            "invalid dimensions",
            "dxgi_error",
            "failed to create shader",
            "zero width",
            "on-demand compile shader",
            "draw failed",
        ):
            if code in s:
                critical.add(code)
        missing = re.search(
            r"[.]([a-z0-9_]{2,18})' is an unrecognized resource type", s
        )
        if missing:
            warnings["unrecognized_" + missing[1]] += 1
        if "failed loading resource" in s:
            ext = re.search(r"[.]([a-z0-9_]{2,18})_c", s)
            warnings["missing_" + (ext[1] if ext else "resource")] += 1
            path = re.search(
                r'failed loading resource "([a-z0-9_/-]{1,212}[.][a-z0-9_]+_c)"', s
            )
            if path and len(missing_assets) < 1024 and not path[1].startswith("/"):
                missing_assets.add(path[1])

    newlog = F(None, P, P, S)(record)
    noplog = F(P, P)(lambda x: None)
    logtable = (P * 5)(C.cast(newlog, P).value, *([C.cast(noplog, P).value] * 4))
    logobj = P(C.addressof(logtable))
    F(None, P)(("LoggingSystem_RegisterLoggingListener", tier))(C.addressof(logobj))
    try:
        yield critical, warnings, missing_assets
    finally:
        F(None, P)(("LoggingSystem_UnregisterLoggingListener", tier))(
            C.addressof(logobj)
        )


def read_buffer(rt):
    gpu = rt.host.interfaces["RenderDevice003"]
    dx = rt.modules["rendersystemdx11"]._handle
    surface = rt.surface
    width, height = surface.width, surface.height
    parent, chain, hwnd = surface.window, surface.chain, surface.hwnd
    require(chain and chain <= I.from_address(gpu + 0x6D0).value, "invalid owned chain")
    swap = ptr(ptr(gpu + 0x6D8) + (chain - 1) * 16)
    require(
        ptr(swap) == dx + 0x3F5FA8
        and ptr(swap + 8) == parent
        and ptr(swap + 0x10) == hwnd,
        "owner mismatch",
    )
    tex = ptr(swap + 0x40)
    require(tex and ptr(tex), "engine texture not found")
    rect = (I * 4)(0, 0, width, height)
    pitch = 4 * width
    buf = (C.c_ubyte * (pitch * height))()
    C.memset(C.addressof(buf), 0x6D, C.sizeof(buf))
    ok = invoke(
        gpu,
        74,
        B,
        (P, tex),
        (P, C.addressof(rect)),
        (I, 0),
        (I, 0),
        (P, C.addressof(rect)),
        (P, C.addressof(buf)),
        (I, 0),
        (I, pitch),
    )
    require(ok, "backbuffer read failure")
    raw = bytes(buf)
    swap = ptr(ptr(gpu + 0x6D8) + (chain - 1) * 16)
    require(
        ptr(swap) == dx + 0x3F5FA8
        and ptr(swap + 8) == parent
        and ptr(swap + 0x10) == hwnd,
        "owner mismatch",
    )
    tex2d = ptr(swap + 0x188)
    desc2d = (I * 16)()
    invoke(tex2d, 10, None, (P, C.addressof(desc2d)))
    require(tuple(desc2d[:2]) == (width, height), "unexpected texture dimensions")
    return raw


def events(world):
    base = world.player.runtime.base
    hwnd = world.player.runtime.surface.hwnd
    ctx = world.ctx
    dispatcher = world.player.dispatcher

    def fn(rva, result, *types):
        return F(result, *types)(base + rva)

    def dispatch(addr, event, m):
        token = ptr(base + addr)
        name = S.from_address(base + addr + 8).value.decode()
        require(token and name == m, "unregistered engine event " + m)
        ok = fn(0x46B20, B, P, P, P, P)(dispatcher, event, None, token)
        require(ok and not shown(hwnd), "event stopped")

    def event_data(addr, types, args):
        evt = C.create_string_buffer(144)
        require(
            fn(addr, P, P, P, *types)(C.addressof(evt), ctx, *args) == C.addressof(evt),
            "invalid event",
        )
        return evt

    def game_time():
        return Float.from_address(world.player.local + 0xC0).value

    return dispatch, event_data, game_time


def simulate(world, interval, dispatch, event_data):
    p = world.player
    base, host = p.runtime.base, p.runtime.host
    ctx = world.ctx
    local, player, channel = p.local, p.demo, p.channel
    ns = host.interfaces["NetworkClientService_001"]
    p.verify()
    advance = C.create_string_buffer(C.string_at(ctx, 40), 96)
    struct.pack_into("<BB", advance, 40, 1, 1)
    require(
        ptr(base + 0x5BA440) == player
        and invoke(player, 11, B)
        and ptr(local + 0xF0) == channel,
        "not local recording",
    )
    require(ptr(ptr(local) + 75 * 8) == base + 0x67010, "tick binding changed")
    synced = invoke(local, 75, I, (I, integer(local + 0x3A0)), (I, 0))
    require(synced == integer(local + 0x254), "clock mismatch")
    struct.pack_into("<iiii", advance, 48, synced, 0, 1, invoke(ns, 57, I) + 1)
    dispatch(0x5B88B0, advance, "EventClientAdvanceTick_t")
    sim = C.create_string_buffer(C.string_at(ctx, 40), 96)
    struct.pack_into("<BB", sim, 40, 1, 1)
    dispatch(0x5B9410, sim, "EventClientPreSimulate_t")
    dispatch(0x5B9480, sim, "EventClientSimulate_t")
    dispatch(0x5B91E0, sim, "EventClientPostSimulate_t")
    dispatch(0x5B8920, advance, "EventClientPostAdvanceTick_t")
    require(
        ptr(base + 0x62F858) == host.interfaces["Source2ClientPrediction001"],
        "prediction not registered",
    )
    require(
        ptr(ptr(local) + 8 * 25) == base + 0x659D0
        and ptr(base + 0x5BA440) == player
        and invoke(player, 11, B),
        "not playback",
    )
    simulate_frame(interval, dispatch, event_data)
    require(not B.from_address(ns + 0x6A).value, "Pending client change")


def simulate_frame(interval, dispatch, event_data):
    evt = event_data(0x21D660, (Float, Float, B), (interval, 0.0, False))
    dispatch(0x5B8D80, evt, "EventClientFrameSimulate_t")


REPLAY_FRAME_SYSTEMS = frozenset(
    {
        "CCitadelVScriptGameSystem@@",
        "CBodyGameSystem@@",
        "CPhysicsGameSystem@@",
        "CSparseShadowTreeGameSystem@@",
        "CGameJobSystem@@",
        "CSpawnGroupMgrGameSystem@@",
    }
)
OTHER_FRAME_SYSTEMS = frozenset(
    {"C_Peer2PeerInit@@", "CCitadelClientGCSystem@@", "CCitadelSteamInputHandler@@"}
)
FRAME_SLOT = 48


def replay_callbacks(registered):
    names = [name for name, _ in registered]
    require(
        len(names) == len(set(names))
        and set(names) == REPLAY_FRAME_SYSTEMS | OTHER_FRAME_SYSTEMS
        and len({obj for _, obj in registered}) == len(names)
        and all(obj for _, obj in registered),
        "Unrecognized frame listeners",
    )
    return tuple(
        (i, obj)
        for i, (name, obj) in enumerate(registered)
        if name in REPLAY_FRAME_SYSTEMS
    )


def end_frame(rt, interval):
    """Run Valve's replay callbacks in registration order without starting peer services."""
    client = rt.client
    require(
        FRAME_SLOT < integer(client.system_event_count) <= 256
        and integer(client.boundary_index) == FRAME_SLOT,
        "Frame boundary registration changed",
    )
    table = ptr(client.system_event_table)
    require(table, "Client event table unavailable")
    entry = table + FRAME_SLOT * 24
    count, data = integer(entry), ptr(entry + 8)
    require(
        count == len(REPLAY_FRAME_SYSTEMS | OTHER_FRAME_SYSTEMS) and data,
        "Unexpected frame listener count",
    )
    ids = tuple(ptr(data + 8 * i) for i in range(count))
    registered = [(class_id(rt.modules, obj), obj) for obj in ids]
    selected = replay_callbacks(registered)
    dt = (Float * 1)(interval)
    render = rt.host.interfaces["RenderService_001"]
    require(render == rt.base + 0x8B4670, "Unexpected render service")
    client_base = rt.modules["client"]._handle
    image_end = client_base + integer(client_base + integer(client_base + 60) + 80)
    for i, obj in selected:
        require(
            ptr(client.system_event_table) == table
            and integer(entry) == count
            and ptr(entry + 8) == data
            and ptr(data + 8 * i) == obj
            and class_id(rt.modules, obj) == registered[i][0]
            and client_base < ptr(ptr(obj) + 8 * FRAME_SLOT) < image_end,
            "Frame listeners changed",
        )
        invoke(obj, FRAME_SLOT, None, (P, C.addressof(dt)))
    F(None, P, P)(rt.base + 0x1E62F0)(render, C.addressof(dt))


@dataclass(frozen=True)
class HeldView:
    observer: tuple[int, int]
    last_step: int
    identity: str


def subjects_at(p, subjects, hidden=(), *, final=False):
    records = []
    # In a free event view the hero initializes the spectator, not the measurement.
    event_view = any(isinstance(s, EventSubject) for s in subjects)
    for subject in subjects:
        if (
            isinstance(subject, EventSubject)
            and not final
            and p.relative < subject.tick
        ):
            continue
        measuring = any(a.entity == subject.entity for a in hidden)
        records.append(actor(p, subject, ready=not (event_view or measuring))[1])
    return records


def capture(
    world: World,
    shot: Shot | FollowShot,
    critical,
    endpoints,
    probes=None,
    held: HeldView | None = None,
    *,
    advance_free=False,
):
    p = world.player
    rt = p.runtime
    client_api = rt.client
    host = rt.host
    tier = host.modules["tier0"]
    dx = host.modules["rendersystemdx11"]._handle
    gpu = host.interfaces["RenderDevice003"]
    rend = host.interfaces["RenderService_001"]
    chain, hwnd = rt.surface.chain, rt.surface.hwnd
    local, session = p.local, world.session
    follow = isinstance(shot, FollowShot)
    subjects = (shot.hero,) if follow else (shot.hero, shot.unit)
    require(
        not advance_free or (held and probes and not follow),
        "Invalid free camera continuation",
    )
    continuing = (follow or advance_free) and held is not None
    lead = shot.tick - p.relative if continuing else WARMUP
    if follow or advance_free:
        require(
            probes and 1 <= lead <= 128 and probes.lead == lead,
            "Invalid replay interval",
        )
    observer = held.observer if held else spectator(p, shot)
    offset = held.last_step if held else 0
    dispatch, event_data, game_time = events(world)
    interval = Float.from_address(local + 0xE4).value
    require(0 < interval < 0.1, "invalid tick interval")
    scene = host.interfaces["SceneSystem_002"]
    scbase = host.modules["scenesystem"]._handle
    require(
        ptr(ptr(scene) + 193 * 8) == scbase + 0x145B90
        and ptr(ptr(scene) + 194 * 8) == scbase + 0x145C50,
        "scene lock interface",
    )
    current_tid = C.windll.kernel32.GetCurrentThreadId()
    require(current_tid > 0, "unknown thread")

    def verify_lock(depth):
        require(
            C.c_ushort.from_address(scene + 0x2B84).value == depth, "scene lock depth"
        )
        require(
            integer(scene + 0x2B88) == (current_tid if depth else 0),
            "scene thread mismatch",
        )

    def scene_enter():
        invoke(scene, 193, None)
        verify_lock(1)

    def scene_leave():
        verify_lock(1)
        invoke(scene, 194, None, (B, True))
        require(integer(scene + 0x2B88) != current_tid, "unbalanced scene lock")

    pool = P.in_dll(tier, "g_pThreadPool").value
    require(
        ptr(client_api.server_engine) == host.interfaces["Source2EngineToServer001"]
        and ptr(client_api.physics) == host.interfaces["VPhysics2_Interface_001"],
        "unset boundary service",
    )
    require(
        pool and ptr(ptr(pool) + 0x90) == tier._handle + 0xA5280, "thread pool mismatch"
    )
    device = ptr(gpu + 0x1F1 * 8)
    require(
        ptr(ptr(gpu) + 16 * 8) == dx + 0x3F780
        and ptr(ptr(gpu) + 17 * 8) == dx + 0x2E790
        and ptr(ptr(gpu) + 18 * 8) == dx + 0x2E840,
        "frame device mismatch",
    )

    def check_dev(m):
        hr = invoke(device, 39, I)
        require(
            hr == 0 and not critical and not shown(hwnd),
            "Graphics check failed at "
            + m
            + " "
            + hex(hr & 0xFFFFFFFF)
            + " "
            + ",".join(sorted(critical)),
        )

    def require_view():
        view = camera_at(world, observer, shot if follow else shot.pose)
        subjects_at(p, subjects, probes.hidden if probes else ())
        return view

    def pre_output(step):
        dispatch(
            0x5B85A0,
            event_data(
                0x21D500,
                (I, D, D, D, D, D, D),
                (step + 1, interval, game_time(), interval, interval, 0.0, 0.0),
            ),
            "EventSetTime_t",
        )
        pre = event_data(
            0x21D590,
            (D, D, D, Float, B),
            (game_time(), interval, interval, interval, False),
        )
        dispatch(0x5B83E0, pre, "EventClientPreOutput_t")
        dispatch(0x5B8290, pre, "EventClientPreOutputParallelWithServer_t")

    require(
        ptr(ptr(gpu) + 74 * 8) == dx + 0x3FA20
        and ptr(ptr(scene) + 26 * 8) == scbase + 0x1018D0,
        "Unexpected render device",
    )
    first_draw = max(1, lead - 2) if follow else (WARMUP + 1 if held else WARMUP - 2)
    pose_start = lead if advance_free else 0
    first_draw += pose_start
    steps = probes.steps() if probes else range(WARMUP + 1)
    for step in steps:
        endpoints.check()
        if held and step == 0:
            require(
                p.relative == shot.tick - (lead if continuing else 0)
                and p.tick == shot.engine_tick - (lead if continuing else 0)
                and frame_identities(p)["identity_sha256"] == held.identity,
                "Replay changed between cameras",
            )
            endpoints.check()
            continue
        scene_enter()
        try:
            check_dev("enter")
            invoke(gpu, 171, None, (I, 6))
            host.invoke(rs, 14, None)
            host.invoke("VMaterialSystem2_001", 20, None)
            if (not held or continuing) and 0 < step <= lead:
                p.deliver(p.read())
            advancing = lead if held and not continuing else min(step, lead)
            require(
                p.relative == shot.tick - lead + advancing
                and p.tick == shot.engine_tick - lead + advancing,
                "Missing client tick",
            )
            if (not held or continuing) and step <= lead:
                simulate(world, interval, dispatch, event_data)
            elif held and not follow and step - pose_start in (4, 5):
                simulate_frame(interval, dispatch, event_data)
            draw = step >= first_draw
            if draw:
                require_view()
                check_dev("preflight")
                require(
                    integer(gpu + 0x20) == offset + step
                    and (step == first_draw or B.from_address(session + 0x32C3).value),
                    "Graphics and loop clocks disagree",
                )
                invoke(rend, 36, None)
                require(
                    invoke(rend, 37, B) and not shown(hwnd),
                    "Hidden frame request failed",
                )
            if probes and draw:
                probes.begin(p, step)
            if step >= 3 or continuing:
                pre_output(offset + step)
            if step - pose_start == 3 and not follow:
                free_camera(client_api, *observer, shot.pose)
            if draw:
                require_view()
                check_dev("pre-output")
                invoke(gpu, 171, None, (I, 1))
                dispatch(
                    0x5B8300, (B * 1)(True), "EventClientSceneSystemThreadStateChange_t"
                )
                dispatch(
                    0x5B8DF0,
                    event_data(
                        0x21D5E0,
                        (Float, Float, Float, B),
                        (game_time(), interval, interval, False),
                    ),
                    "EventClientOutput_t",
                )
                dispatch(
                    0x5B8E60,
                    event_data(
                        0x21D620,
                        (D, Float, Float, B),
                        (game_time(), interval, interval, False),
                    ),
                    "EventClientPostOutput_t",
                )
            else:
                dispatch(0x5B8D10, (I * 1)(0), "EventClientAdvanceNonRenderedFrame_t")
                invoke(scene, 144, None)
                invoke(gpu, 171, None, (I, 1))
            scene_leave()
            invoke(scene, 26, B)
            invoke(pool, 18, B)
            scene_enter()
            if draw:
                dispatch(
                    0x5B8300,
                    (B * 1)(False),
                    "EventClientSceneSystemThreadStateChange_t",
                )
                check_dev("completed scene")
                invoke(gpu, 17, None)
                invoke(gpu, 18, None, (P, chain))
                check_dev("flushed")
                if probes:
                    probes.restore(p)
                view = require_view()
                state = completed(world, view, interval, mode=2 if follow else 4)
                if step <= lead or (
                    probes and not probes.primary and probes.sampled(step)
                ):
                    data = read_buffer(rt)
                if (not probes and step == WARMUP) or (probes and probes.sampled(step)):
                    state.update(frame_identities(p))
                    state["subjects"] = subjects_at(p, subjects, final=True)
                    if probes:
                        rgba = read_buffer(rt) if probes.primary else data
                        probes.measure(p, step, state, rgba)
                    final = state
                check_dev("readback")
            check_dev("leaving")
            before = integer(gpu + 0x20)
            presented = invoke(
                gpu, 16, B, (P, chain if draw else None), (P, None), (I, 0), (I, 0)
            )
            require(integer(gpu + 0x20) == before + 1, "frame clock mismatch")
            check_dev("closed")
            end_frame(rt, interval)
            endpoints.check()
            require(presented == draw, "Unexpected presentation status")
        finally:
            if integer(scene + 0x2B88) == current_tid:
                scene_leave()
    check_dev("finished")
    require(
        final["tick"] == shot.tick and final["engine_tick"] == shot.engine_tick,
        "Mismatched final tick",
    )
    return data, final, HeldView(observer, offset + step, final["identity_sha256"])
