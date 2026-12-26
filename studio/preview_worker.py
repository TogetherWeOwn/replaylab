"""One local, offline replay session. Only the Studio process consumes these frames."""

import json
import math
import shutil
import sys
import time
from pathlib import Path

import library as lib
from overlay import identify

sys.path.insert(0, str(lib.HERE.parent / "native_replay"))
import hero_worker as engine
from client_instances import cast, show
from client_plan import Shot, Subject, confirm_pose, require_view
from client_probes import delta, omissions
from engine_host import require
from hero_plan import validate_frame
from play import game_closed, worker_slot, write_capture


class Preview(engine.FollowProbe):
    def __init__(self, shot, lead, layout, mode, check, settle):
        super().__init__(shot, lead, layout, mode, check)
        self.last = lead + settle
        self.objects = None

    def steps(self):
        return range(self.last + 1)

    def sampled(self, step):
        return step == self.last

    def measure(self, p, step, state, rgba):
        self.check()
        require(step == self.last and not self.hidden, "Incomplete preview")
        self.primary = state
        self.image = rgba


class Overlay(Preview):
    """Use one frozen camera and the same depth partitions as client-batch."""

    def __init__(self, shot, lead, layout, mode, check, width):
        super().__init__(shot, lead, layout, mode, check, 64)
        self.width = width
        self.inventory = None
        self.group = []
        self.codes = []

    def steps(self):
        yield from range(self.last + 1)
        for group in list(omissions(len(self.candidates)))[1:]:
            self.group = [self.candidates[i - 1] for i in group]
            self.last += 8
            yield from range(self.last - 7, self.last + 1)
        self.objects = identify(
            self.codes, self.candidates, self.width, self.width * 9 // 16
        )

    def sampled(self, step):
        return step == self.lead + 56 or step == self.last

    def begin(self, p, step):
        if step < max(1, self.lead - 2):
            return
        self.check()
        require(not self.hidden, "Unrestored render components")
        if step == self.last:
            actors = cast(p, self.primary["camera"])
            if self.inventory is None:
                self.inventory = actors
                self.candidates = [
                    a
                    for a in actors
                    if a.drawable
                    and (self.modes[0] == "visible" or a.entity != self.subject.entity)
                ]
            require_view(self.inventory == actors, "Actor list changed before draw")
            self.hidden = list(self.group)
        if self.modes[0] == "hidden":
            self.hidden.append(self.subject)
        if self.hidden:
            show(p, self.hidden, self.layout, False)

    def measure(self, p, step, state, rgba):
        self.check()
        require(not self.hidden and self.sampled(step), "Incomplete overlay")
        if step == self.lead + 56:
            self.primary = state
            return
        require_view(
            state == self.primary and cast(p, state["camera"]) == self.inventory,
            "Camera or actor changed during measurement",
        )
        depth = engine.read_depth(p.runtime)
        if not self.codes:
            self.baseline = depth
            self.image = rgba
        if len(self.codes) == 1:
            self.empty = depth
        elif len(self.codes) > 1 and len(self.group) == len(self.candidates):
            require_view(depth == self.empty, "Empty scene changed")
        words = memoryview(delta(depth, self.baseline)).cast("I")
        self.codes.append({i for i, d in enumerate(words) if d & 0xFFFFFF})


def choose_shot(row, header, build, request):
    validate_frame(row, header, 0)
    require(row["tick"] == request["tick"], "Wrong tick")
    hero = next((p for p in row["heroes"] if p["hero"] == request["hero"]), None)
    if request["pose"] is None:
        require(hero, "This hero is not active on that tick")
        event = dict(hero, tick=row["tick"], engine_tick=row["engine_tick"])
        job = dict(
            events=[event], header=header, installation=build, width=request["width"]
        )
        return next(engine.shots(job))
    pose = tuple(request["pose"])
    require(
        len(pose) == 6
        and all(math.isfinite(x) and abs(x) <= 65536 for x in pose)
        and abs(pose[3]) <= 90
        and abs(pose[4]) <= 360
        and pose[5] == 0,
        "Check camera coordinates and angles",
    )
    require(request["mode"] == "visible", "Use a visible subject in free camera")
    hero = hero or row["heroes"][0]
    other = next((p for p in row["heroes"] if p["entity"] != hero["entity"]), hero)
    a, b = [
        Subject(p["entity"], p["serial"], tuple(p["origin"])) for p in (hero, other)
    ]
    return Shot(
        header["match"],
        None,
        row["tick"],
        row["engine_tick"],
        pose,
        a,
        b,
        header["recording"],
        header["recording"],
        header["client"],
        build["build"],
    )


def stream(channel):
    while True:
        try:
            request = json.loads(channel.recv_bytes(4096))
        except EOFError:
            return
        if request is None:
            return
        require(
            type(request["boxes"]) is bool
            and request["mode"] in ("visible", "hidden")
            and request["width"] in (640, 1280),
            "Invalid preview request",
        )
        yield request


def receipt(channel, result):
    channel.send_bytes(json.dumps(result, allow_nan=False).encode())


def worker(mid, build_id, channel):
    requests = stream(channel)
    request = next(requests)
    width = request["width"]
    height = width * 9 // 16
    game, source = lib.doctor(build_id)
    rec = lib.read(lib.LIB / str(mid) / "verified.json")
    original = lib.LIB / str(mid) / f"{mid}.dem"
    require(
        rec["match_id"] == mid
        and rec["client"] == source["client"] == lib.header(original),
        f"Match {mid} needs client {rec['client']}. Selected client is {source['client']}.",
    )
    from player import track

    header, row_at = track(mid, rec)
    install = engine.installation(game, header)
    shot = choose_shot(row_at(request["tick"]), header, install, request)
    game_closed()
    endpoints = engine.Endpoints(Path.cwd() / "offline-stop")
    endpoints.check()
    demo = Path("playback.dem").resolve()
    with original.open("rb") as src, demo.open("xb") as dst:
        shutil.copyfileobj(src, dst, 1 << 20)
    require(lib.sha(demo) == header["recording"], "Changed recording")
    recording = engine.inspect_recording(demo, shot)
    layout = engine.measurement_layout(game)
    held = None
    with (
        engine.open_client(game, width, height) as rt,
        engine.observe_renderer(rt.modules["tier0"]) as (critical, warnings, missing),
        engine.playback(rt, demo, recording, shot) as world,
        engine.without_spectator_glow(rt) as display,
    ):
        engine.loaded_modules(game, rt.modules)
        seq = 0
        while request:
            started = time.monotonic()
            endpoints.check()
            require(
                request["width"] == width and shot.tick <= recording.last_tick,
                "Invalid seek or size",
            )
            free = isinstance(shot, Shot)
            moving = bool(free and held and world.player.relative < shot.tick)
            lead = (
                engine.WARMUP
                if free and not moving
                else shot.tick - world.player.relative
            )
            require(
                1 <= lead <= 128 and (held or lead == engine.WARMUP),
                "Invalid replay clock",
            )
            if request["boxes"]:
                probe = Overlay(shot, lead, layout, request["mode"], display, width)
            else:
                settle = 12 if moving else (4 if free or not held else 0)
                probe = Preview(shot, lead, layout, request["mode"], display, settle)
            _, state, held = engine.capture(
                world, shot, critical, endpoints, probe, held, advance_free=moving
            )
            require(not critical and probe.primary == state, "Unsettled camera")
            if free:
                confirm_pose(state["camera"], shot.pose)
            endpoints.check()
            seq += 1
            path = Path(f"{seq}.png")
            write_capture(path, width, height, probe.image)
            receipt(
                channel,
                dict(
                    tick=shot.tick,
                    match=mid,
                    engine_tick=shot.engine_tick,
                    camera=state["camera"],
                    hero=request["hero"],
                    mode=request["mode"],
                    objects=probe.objects,
                    width=width,
                    height=height,
                    png=lib.sha(path),
                    sequence=seq,
                    client=header["client"],
                    build=install["build"],
                    recording=header["recording"],
                    draw_seconds=round(time.monotonic() - started, 4),
                    checks=endpoints.checks,
                ),
            )
            request = next(requests, None)
            if request:
                previous = shot
                shot = choose_shot(row_at(request["tick"]), header, install, request)
                require(
                    free == isinstance(shot, Shot)
                    and (
                        (free and 0 <= shot.tick - previous.tick <= 128)
                        or (
                            not free
                            and (previous.hero.entity, previous.hero.serial)
                            == (shot.hero.entity, shot.hero.serial)
                        )
                    ),
                    "Restart the preview to change the camera or subject",
                )
        endpoints.check()
    game_closed()
    require(
        not critical and engine.installation(game, header) == install, "Client changed"
    )


def run(mid, build_id, channel):
    try:
        with worker_slot():
            worker(mid, build_id, channel)
    except Exception as error:
        receipt(channel, {"error": str(error) or type(error).__name__})
        sys.exit(1)
    finally:
        channel.close()
