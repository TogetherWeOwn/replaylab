"""Follow one hero through a local replay. Only a frozen final view can change visibility."""

import hashlib
import shutil
import sys
import zlib
from pathlib import Path

if __name__ == "__main__":
    sys.path.insert(0, str(Path(__file__).resolve().parent))

from client_demo import WARMUP, playback
from client_depth import read_depth
from client_frames import capture, observe_renderer
from client_instances import measurement_layout, show
from client_plan import (
    FollowShot,
    Subject,
    ViewRejected,
    inspect_recording,
    loaded_modules,
    read_document,
    require_view,
    steam_build,
    supports_extended,
)
from client_start import Endpoints, open_client
from engine_host import require, sha
from hero_plan import validate_frame, validate_header
from play import REJECTED_VIEW, game_closed, worker_slot, write_capture, write_json
from practice_config import without_spectator_glow

PACKAGES = (
    "steam.inf",
    "pak01_dir.vpk",
    "shaders_pc_dir.vpk",
    "shaders_vulkan_dir.vpk",
    "maps/dl_midtown.vpk",
)


def installation(game, h):
    build = steam_build(game)
    settings = dict(
        line.split("=", 1)
        for line in (game / "citadel/steam.inf").read_text().splitlines()
        if "=" in line
    )
    require(
        int(settings["ClientVersion"]) == h["client"]
        and supports_extended(build, h["client"]),
        "This recording requires another client. Use the track for analysis only.",
    )
    return dict(build=build, packages={k: sha(game / "citadel" / k) for k in PACKAGES})


def shots(job):
    h = job["header"]
    validate_header(h)
    require(
        job["width"] in (640, 1280) and 1 <= len(job["events"]) <= 32,
        "Unsupported follow batch",
    )
    previous = 0
    target = None
    for e in job["events"]:
        validate_frame(
            dict(tick=e["tick"], engine_tick=e["engine_tick"], heroes=[e]), h, previous
        )
        key = (e["entity"], e["serial"], e["hero"], e["team"])
        require(
            target is None or (target == key and e["tick"] - previous <= 128),
            "Follow target or interval changed",
        )
        target = key
        previous = e["tick"]
        yield FollowShot(
            h["match"],
            e["tick"],
            e["engine_tick"],
            Subject(e["entity"], e["serial"], tuple(e["origin"])),
            e["hero"],
            e["team"],
            tuple(e["eye"]),
            h["recording"],
            h["client"],
            job["installation"]["build"],
        )


def modes(mode):
    return ("hidden", "visible") if mode == "both" else (mode,)


class FollowProbe:
    """Start hidden for a pair. The replay clock stays fixed until both draws repeat."""

    def __init__(self, shot, lead, layout, mode, display):
        self.subject = shot.hero
        self.lead = lead
        self.modes = modes(mode)
        self.layout = layout
        self.check = display
        self.hidden = []
        self.primary = None
        self.captures = {}

    def steps(self):
        return range(self.lead + 16 * len(self.modes) + 1)

    def sampled(self, step):
        return (
            self.lead < step <= self.lead + 16 * len(self.modes)
            and (step - self.lead) % 8 == 0
        )

    def phase(self, step):
        return self.modes[0 if step <= self.lead + 16 else 1]

    def begin(self, p, step):
        if step >= max(1, self.lead - 2):
            self.check()
            if self.phase(step) == "hidden":
                self.hidden = [self.subject]
                show(p, self.hidden, self.layout, False)

    def restore(self, p):
        if self.hidden:
            show(p, self.hidden, self.layout, True)
            self.hidden = []

    def measure(self, p, step, state, rgba):
        self.check()
        require(self.sampled(step) and not self.hidden, "Unfinished hero draw")
        depth = read_depth(p.runtime)
        if self.primary is None:
            self.primary = state
        require_view(
            self.primary == state, "Camera or subject changed during the repeat"
        )
        mode = self.phase(step)
        if mode not in self.captures:
            self.captures[mode] = (rgba, depth)
        else:
            require_view(
                self.captures[mode][1] == depth, "Depth changed during the repeat"
            )


def worker(game, demo_path, job, mode):
    result = Path("result")
    require(
        result.is_dir() and not any(result.iterdir()),
        "Missing empty worker destination",
    )
    require(
        mode in ("visible", "hidden", "both")
        and mode in (job["visibility"], *modes(job["visibility"]))
        and (mode != "both" or len(job["events"]) == 1),
        "Unsupported visibility sequence",
    )
    game_closed()
    endpoints = Endpoints(Path.cwd() / "offline-stop")
    endpoints.check()
    require(
        installation(game, job["header"]) == job["installation"],
        "Changed game packages",
    )
    views = list(shots(job))
    demo = Path("playback.dem").resolve()
    with demo_path.open("rb") as src, demo.open("xb") as dst:
        shutil.copyfileobj(src, dst, 1 << 20)
    recording = inspect_recording(demo, views[0])
    require(recording.last_tick >= views[-1].tick, "Follow tick outside replay")
    width = job["width"]
    height = width * 9 // 16
    layout = measurement_layout(game)
    records = {k: [] for k in modes(mode)}
    for k in records:
        (result / k).mkdir()
    held = None
    with (
        open_client(game, width, height) as rt,
        observe_renderer(rt.modules["tier0"]) as (critical, warnings, missing),
        playback(rt, demo, recording, views[0]) as world,
        without_spectator_glow(rt) as display,
    ):
        for shot in views:
            endpoints.check()
            lead = shot.tick - world.player.relative
            require(
                1 <= lead <= 128 and (held or lead == WARMUP), "Invalid follow clock"
            )
            probe = FollowProbe(shot, lead, layout, mode, display)
            _, state, held = capture(world, shot, critical, endpoints, probe, held)
            require(
                not critical and probe.primary == state, "Failed to settle the replay"
            )
            name = str(shot.tick)
            for k, entries in records.items():
                image, depth = probe.captures[k]
                file = result / k / (name + ".png")
                write_capture(file, width, height, image)
                if job["visibility"] == "both":
                    (result / k / (name + ".z")).write_bytes(zlib.compress(depth, 1))
                entries.append(
                    dict(
                        frame=state,
                        png=sha(file),
                        depth=hashlib.sha256(depth).hexdigest(),
                    )
                )
        loaded = loaded_modules(game, rt.modules)
        endpoints.check()
    endpoints.check()
    game_closed()
    require(
        not critical and installation(game, job["header"]) == job["installation"],
        "Installation or renderer changed",
    )
    for k, entries in records.items():
        write_json(
            result / k / "capture.json",
            dict(
                mode=k,
                records=entries,
                modules=loaded,
                endpoint_checks=endpoints.checks,
                groups=world.groups,
                warnings=dict(warnings),
                missing=sorted(missing),
                glow=False,
            ),
        )


def main():
    try:
        game, demo, spec, mode = sys.argv[1:]
        with worker_slot():
            worker(Path(game), Path(demo), read_document(Path(spec)), mode)
    except (ValueError, OSError, RuntimeError, LookupError, TypeError) as exc:
        write_json(Path("failure.json"), {"reason": str(exc)[:240]})
        return REJECTED_VIEW if isinstance(exc, ViewRejected) else 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
