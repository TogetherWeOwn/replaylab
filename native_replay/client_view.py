"""Read the current network frame and control Valve's free spectator camera."""

import ctypes as C
import hashlib
import math
import struct

from engine_host import F, I, P, S, require

from client_plan import EventSubject, FollowShot, confirm_pose, require_view
from client_start import B, integer, invoke, ptr, shown

Float = C.c_float
D = C.c_double


def current_members(p):
    tick = p.tick
    frame = F(P, P, I, B)(p.runtime.base + 0x52780)(p.local + 0x2C1460, tick, True)
    require(
        frame
        and ptr(frame) == p.runtime.base + 0x4DD020
        and integer(frame + 8) == tick,
        "Missing current network frame",
    )
    return int.from_bytes(C.string_at(frame + 0x20, 0x800), "little")


def entity(p, index):
    block = ptr(p.entities + 16 + (index // 512) * 8)
    require(block, "Missing entity block")
    identity = block + (index % 512) * 112
    obj = ptr(identity)
    ref = integer(identity + 16) & 0xFFFFFFFF
    require(
        obj and ref & 32767 == index and ptr(obj + 16) == identity,
        "Invalid entity slot",
    )
    flags = integer(identity + 0x30)
    serial = ((ref >> 15) - (flags & 1)) & 0x1FFFF
    name = (S.from_address(identity + 32).value or b"")[:128]
    return obj, serial, name


def actor(p, subject, ready=True):
    transient = isinstance(subject, EventSubject)
    check = require_view if transient else require
    if transient:
        require_view(
            (p.relative, p.tick) == (subject.tick, subject.engine_tick),
            "Event clock mismatch",
        )
    check(
        current_members(p) & (1 << subject.entity),
        f"Subject #{subject.entity} missing in this tick",
    )
    obj, serial, label = entity(p, subject.entity)
    check(
        serial == subject.serial,
        f"Entity #{subject.entity} slot reused, expected {subject.serial}, found {serial}",
    )
    node = ptr(obj + 0x330)
    check(node and ptr(node + 0x30) == obj, f"Missing scene node for #{subject.entity}")
    if not transient:
        rc = ptr(obj + 0x338)
        require(rc, "Missing actor render component")
    if ready and not transient:
        model = ptr(node + 0x1E0)
        require(
            model
            and ptr(model)
            and B.from_address(rc + 0xA8).value
            and B.from_address(rc + 0x58).value
            and not B.from_address(node + 0x103).value
            and not (integer(obj + 0x528) & 0x20),
            "Client has no drawable pose for a subject",
        )
    xyz = struct.unpack("<fff", C.string_at(node + 0xC8, 12))
    require(all(math.isfinite(v) for v in xyz), "Invalid scene coordinates")
    if transient:
        runtime = class_id(p.runtime.modules, obj)
        expected = {
            "orb_window": "CItemXP",
            "orb_closed": "CItemXP",
            "deadhead": "CNecro_HauntingSkullEntity",
        }[subject.identity]
        observed = "unresolved" if " 0x" in runtime else runtime
        require_view(
            runtime in (expected + "@@", "C_" + expected[1:] + "@@"),
            f"Expected {expected} #{subject.entity} serial {serial} class={ascii(observed)[:72]} label={ascii(label)[:72]}",
        )
    return obj, {
        **({"event_class": runtime, "identity": subject.identity} if transient else {}),
        "entity": subject.entity,
        "serial": serial,
        "type": runtime if transient and not label else label.decode("ascii"),
        "scene_origin": xyz,
        "packet_origin": subject.origin,
    }


def frame_identities(p):
    members = current_members(p)
    digest = hashlib.sha256()
    for i in range(members.bit_length()):
        if members & (1 << i):
            _, serial, label = entity(p, i)
            digest.update(struct.pack("<III", i, serial, len(label)))
            digest.update(label)
    return {"entities": members.bit_count(), "identity_sha256": digest.hexdigest()}


def class_id(modules, obj):
    if not obj:
        return None
    vt = ptr(obj)
    for name in (
        "client",
        "engine2",
        "scenesystem",
        "worldrenderer",
        "rendersystemdx11",
        "materialsystem2",
    ):
        lib = modules[name]._handle
        if not (lib < vt < lib + integer(lib + integer(lib + 60) + 80)):
            continue
        col = ptr(vt - 8)
        if col and col > lib and integer(col) == 1 and lib + integer(col + 20) == col:
            return S(lib + integer(col + 12) + 16).value.decode(errors="replace")[4:65]
        return name + " " + hex(vt - lib)
    return "unknown"


def spectator(p, shot):
    modules = p.runtime.modules
    client_api = p.runtime.client
    spectator = F(P, I)(client_api.local_pawn)(0)
    require(
        spectator
        and ptr(spectator) == client_api.observer_pawn_type
        and class_id(modules, spectator) == "C_CitadelObserverPawn@@",
        "no replay observer",
    )
    obs = ptr(spectator + 0xE98)
    require(
        obs
        and ptr(obs) == client_api.observer_services_type
        and ptr(obs + 0x38) == spectator,
        "observer services",
    )
    director = client_api.director
    require(ptr(director + 8), "spectator director unavailable")
    F(None, P, I, B)(client_api.select_director)(director, -1, False)
    require(
        not B.from_address(ptr(director + 8) + 0x58).value, "Automatic camera enabled"
    )
    follow, meta = actor(p, shot.hero, False)
    require(
        meta["type"] == "player"
        and invoke(obs, 41, B, (P, follow))
        and invoke(obs, 35, B, (P, follow))
        and invoke(obs, 32, P) == follow,
        "No initial observer view",
    )
    return spectator, obs


def free_camera(client_api, spectator, obs, request):
    if invoke(obs, 30, I) != 4:
        require(invoke(obs, 38, B, (I, 4)), "observer free view unavailable")
    require(
        invoke(obs, 30, I) == 4 and ptr(spectator) == client_api.observer_pawn_type,
        "mode or spectator missing",
    )
    controller = F(P, P)(client_api.observer_controller)(obs)
    require(
        controller and F(P, P)(client_api.controller_pawn)(controller) == spectator,
        "inactive roaming spectator",
    )
    pos = (Float * 3)(*request[:3])
    ang = (Float * 3)(*request[3:])
    F(None, P, P)(client_api.set_abs_origin)(spectator, C.addressof(pos))
    F(None, P, P)(client_api.set_abs_angles)(spectator, C.addressof(ang))
    slot = (I * 4)(-1)
    require(
        F(P, P, P)(client_api.observer_slot)(spectator, C.addressof(slot))
        == C.addressof(slot)
        and slot[0] == 0,
        "primary slot mismatch",
    )
    input_obj = ptr(client_api.input_service)
    require(input_obj and ptr(input_obj), "camera input service missing")
    F(None, P, I, P)(client_api.set_view_angles)(input_obj, slot[0], C.addressof(ang))
    tracker = F(P, I)(client_api.camera_tracker)(-1)
    cam = F(P, P)(client_api.current_camera)(tracker)
    if cam:
        F(None, P, P, Float)(client_api.set_camera_angles)(cam, C.addressof(ang), 0.0)


def camera_at(world, observer, request):
    p = world.player
    rt = p.runtime
    spectator, obs = observer
    client_api = rt.client
    width, height, hwnd = rt.surface.width, rt.surface.height, rt.surface.hwnd
    owner = ptr(client_api.view_owner)
    require(owner and ptr(owner), "view owner absent")
    setup = invoke(owner, 6, P, (I, -1))
    require(setup and not shown(hwnd), "view unavailable")
    w0, w1, h0, h1 = struct.unpack("<4i", C.string_at(setup + 0x430, 16))
    near, far = struct.unpack("<2f", C.string_at(setup + 0x4C4, 8))
    xyz = struct.unpack("<3f", C.string_at(setup + 0x4A0, 12))
    rot = struct.unpack("<3f", C.string_at(setup + 0x4B8, 12))
    fov = Float.from_address(setup + 0x498).value
    require(
        all(
            math.isfinite(x)
            for x in xyz
            + rot
            + (
                near,
                far,
                fov,
            )
        )
        and 0 < near < far
        and 0 < fov < 179
        and (w0, w1, h0, h1) == (width, width, height, height),
        "invalid clip or viewport",
    )
    mode = invoke(obs, 30, I)
    target = invoke(obs, 32, P)
    confirmed = F(P, I)(client_api.local_pawn)(0) == spectator
    require(
        class_id(rt.modules, spectator) == "C_CitadelObserverPawn@@"
        and confirmed
        and ptr(spectator) == client_api.observer_pawn_type,
        "Inactive replay observer",
    )
    if isinstance(request, FollowShot):
        pawn, meta = actor(p, request.hero, ready=False)
        require_view(
            mode == 2
            and target == pawn
            and meta["type"] == "player"
            and class_id(rt.modules, pawn) == "C_CitadelPlayerPawn@@"
            and integer(pawn + 0x1640) == request.hero_id
            and C.c_ubyte.from_address(pawn + 0x3EF).value == request.team,
            "Observer lost the selected hero",
        )
        require_view(
            any(xyz) and math.dist(xyz, meta["scene_origin"]) < 1024,
            "Unsettled follow camera",
        )
    else:
        require(mode == 4 and not target, "inactive roaming spectator")
        confirm_pose(xyz + rot + (fov,), request)
    require(
        not B.from_address(ptr(client_api.director_state) + 0x58).value,
        "Client changed spectator director",
    )
    require(
        integer(p.local + 0x3A0) == p.tick
        and not B.from_address(ptr(client_api.loop_state) + 0x40).value,
        "Camera still simulating",
    )
    p.verify()
    return xyz + rot + (fov,)


def completed(world, view, interval, *, mode=4):
    player = world.player
    client_api = player.runtime.client
    local, session = player.local, world.session
    target = struct.unpack("<7f", C.string_at(session + 0x1180, 28))
    tick = player.tick
    world_time = D.from_address(session + 0x3360).value
    clocks = [
        integer(local + 0x3A0),
        integer(ptr(client_api.loop_state) + 0x44),
        Float.from_address(local + 0xC0).value / interval,
        world_time / interval,
    ]
    require(
        tuple(view) == target
        and all(t == tick for t in clocks)
        and integer(player.demo + 0x22C) == player.relative,
        "Frame and view disagree",
    )
    return {
        "tick": player.relative,
        "engine_tick": tick,
        "clocks": clocks,
        "camera": view,
        "session_camera": target,
        "observer_mode": mode,
    }
