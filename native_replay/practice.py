"""Record local six-versus-six practice and open the resulting replay for review."""

import argparse
import json
import os
import subprocess
import sys
from pathlib import Path

if __name__ == "__main__":
    sys.path.insert(0, str(Path(__file__).resolve().parent))

from engine_host import require, sha

from client_plan import loaded_modules, supports_extended
from play import (
    capture_worker,
    game_closed,
    publish,
    verify_result,
    worker_slot,
    write_json,
)
from practice_config import CAPTURE, PROFILES, UNAVAILABLE, practice_options
from practice_plan import (
    MAX_SECONDS,
    MIN_SECONDS,
    RATE,
    SOURCE,
    build_identity,
    load_practice,
    recording_for,
    seconds_ok,
)


def record(options):
    from client_start import Endpoints, open_client
    from practice_server import simulate

    game, seconds = options.game, seconds_ok(options.seconds)
    out = Path.cwd() / "result"
    work = Path.cwd() / "observer"
    require(out.is_dir() and not any(out.iterdir()), "Missing empty working directory")
    work.mkdir()
    with worker_slot():
        game_closed()
        build = build_identity(game)
        settings = practice_options(game)
        endpoints = Endpoints(Path.cwd() / "offline-stop")
        endpoints.check()
        with open_client(game, 640, 360, practice=True) as rt:
            try:
                first, samples = simulate(rt, settings, work, seconds, endpoints)
                loaded = loaded_modules(game, rt.modules, practice=True)
            except (
                ValueError,
                OSError,
                RuntimeError,
                LookupError,
                TypeError,
                ArithmeticError,
                MemoryError,
            ) as exc:
                write_json(Path("failure.json"), {"reason": str(exc)[:240]})
                os._exit(38)
        endpoints.check()
        game_closed()
        require(
            build == build_identity(game) and practice_options(game) == settings,
            "Game changed while recording",
        )
        demo = out / "practice.dem"
        (work / demo.name).rename(demo)
        digest = sha(demo)
        audit = out / "audit.json"
        with audit.open("x", encoding="utf-8") as f:
            json.dump(
                {"replay_sha256": digest, "tick_zero": first, "samples": samples},
                f,
                allow_nan=False,
                separators=(",", ":"),
            )
        write_json(
            out / "match.json",
            {
                "schema": 1,
                "source": SOURCE,
                "map": "dl_midtown",
                "engine": build,
                "seconds": seconds,
                "packets": seconds * RATE,
                "tick_rate": RATE,
                "tick_zero": first,
                "settings": settings,
                "profiles": PROFILES,
                "recording_options": CAPTURE,
                "unavailable": sorted(UNAVAILABLE),
                "endpoint_checks": endpoints.checks,
                "loaded_modules": loaded,
                "replay_sha256": digest,
                "audit_sha256": sha(audit),
                "labels_produced": False,
            },
        )


def verify_match(out, options):
    source = load_practice(out, options.game, options.seconds)
    shot = source.request(source.last - RATE + RATE // 4, None, None)
    index = recording_for(out / "practice.dem", source, shot)
    return {
        "recording": str(options.output / "practice.dem"),
        "engine": source.build["version"],
        "sha256": source.digest,
        "packets": index.last_tick,
        "server_samples": len(source.samples),
        "example_tick": shot.tick,
        "players": [shot.hero.entity, shot.unit.entity],
    }


def verify_views(path, options, current, views):
    if len(views) > 1:
        require(
            {d.name for d in path.iterdir()} == set(views),
            "Unexpected view folders",
        )
    seen = {}
    results = {}
    for name, requested in views.items():
        report = verify_result(path / name, options, current, requested)
        if len(views) > 1:
            digest = report["visibility_sha256"]
            require(
                seen.setdefault(requested.pose, digest) == digest,
                "Repeated camera produced different visibility evidence",
            )
        results[name] = report
    return results


def render_source(options):
    require(
        options.pick is not None or (options.side == "suggested" and not options.tilt),
        "Use --pick with --side or --tilt",
    )
    require(options.side != "both" or options.measure, "Both sides require --measure")
    source = load_practice(options.match, options.game)
    if options.no_spectator_glow:
        require(
            options.measure
            and supports_extended(source.build["build"], source.build["version"]),
            "--no-spectator-glow requires --measure and a verified practice build",
        )
    return source


def run(options):
    args = [
        sys.executable,
        "-I",
        "-B",
        Path(__file__).resolve(),
        options.command,
        "--worker",
        "--game",
        options.game,
        "--output",
        options.output,
    ]
    if options.command == "record":
        seconds = seconds_ok(options.seconds)
        args += ["--seconds", str(seconds)]
        return publish(
            options.output,
            options.game,
            args,
            lambda path: verify_match(path, options),
            timeout=max(240, 2 * seconds),
        )
    source = render_source(options)
    if options.pick is None:
        views = source.views(options)
    else:
        from practice_angles import ranked_views

        require(
            not (options.players or options.camera or options.also_view),
            "Use --tick for manual players, cameras or additional views",
        )
        views = ranked_views(source, options.pick, options.side, options.tilt)
    shot, *additional = views.values()
    recording_for(options.demo, source, shot)
    args += [
        "--match",
        options.match,
        "--tick",
        str(shot.tick),
        "--width",
        str(options.width),
    ]
    if options.measure:
        args.append("--measure")
    if options.no_spectator_glow:
        args.append("--no-spectator-glow")
    args += [
        "--players",
        str(shot.hero.entity),
        str(shot.unit.entity),
        "--camera",
        *map(str, shot.pose[:5]),
    ]

    for view in additional:
        args += [
            "--also-view",
            str(view.hero.entity),
            str(view.unit.entity),
            *map(str, view.pose[:5]),
        ]

    def verify(path):
        current = render_source(options)
        require(
            current.receipt_hash == source.receipt_hash,
            "Practice data changed while drawing",
        )
        return verify_views(path, options, current, views)

    reports = publish(
        options.output, options.game, args, verify, timeout=180 * len(views)
    )
    if additional:
        return {
            "frames": [str(options.output / name / "frame.png") for name in reports],
            "color_patches": {name: r["color_patches"] for name, r in reports.items()},
            "tick": shot.tick,
            "use": "review_only",
        }
    result = reports["."]
    return {
        "frame": str(options.output / "frame.png"),
        "tick": result["frame"]["tick"],
        "use": result["use"],
        "color_patches": result.get("color_patches"),
        "check": result["index"]["practice"],
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    record_parser = commands.add_parser(
        "record", help="Simulate a local match and save the built-in recorder output"
    )
    draw_parser = commands.add_parser(
        "render", help="Read a practice recording using the installed game client"
    )
    for sub in (record_parser, draw_parser):
        sub.add_argument(
            "--game", type=Path, required=True, help="Installed Deadlock game directory"
        )
        sub.add_argument(
            "--output",
            type=Path,
            required=True,
            help="New local folder outside the game",
        )
        sub.add_argument("--worker", action="store_true", help=argparse.SUPPRESS)
    record_parser.add_argument(
        "--seconds",
        type=int,
        default=24,
        help=f"Simulation length in whole seconds ({MIN_SECONDS} to {MAX_SECONDS})",
    )
    draw_parser.add_argument(
        "--match", type=Path, required=True, help="Folder produced by record"
    )
    selection = draw_parser.add_mutually_exclusive_group(required=True)
    selection.add_argument(
        "--pick",
        type=int,
        help="Select a suggested tick, player pair and free camera by rank, starting at 1",
    )
    selection.add_argument(
        "--tick",
        type=int,
        help="Replay tick at 64 Hz, from 264 through the penultimate packet",
    )
    draw_parser.add_argument(
        "--side",
        choices=("suggested", "reverse", "both"),
        default="suggested",
        help="With --pick, use the suggested camera, its reverse, or both in that order",
    )
    draw_parser.add_argument(
        "--tilt",
        type=float,
        default=0.0,
        metavar="DEGREES",
        help="Adjust pitch for a ranked camera. Negative looks up, positive looks down",
    )
    draw_parser.add_argument(
        "--players",
        type=int,
        nargs=2,
        metavar=("A", "B"),
        help="Two player entity slots from audit.json",
    )
    draw_parser.add_argument(
        "--camera",
        type=float,
        nargs=5,
        metavar=("X", "Y", "Z", "PITCH", "YAW"),
        help="World position and angles in degrees. Default frames a pair side-on",
    )
    draw_parser.add_argument(
        "--measure",
        action="store_true",
        help="Save separate scene-depth checks for client label review",
    )
    draw_parser.add_argument(
        "--no-spectator-glow",
        action="store_true",
        help="Disable the replay viewer's player and trooper glow during measured practice captures on a verified build",
    )
    draw_parser.add_argument(
        "--also-view",
        action="append",
        nargs=7,
        default=[],
        metavar=("A", "B", "X", "Y", "Z", "PITCH", "YAW"),
        help="Add another measured free camera on this tick. Repeat for more views.",
    )
    draw_parser.add_argument("--width", type=int, choices=(640, 1280), default=640)
    options = parser.parse_args()
    require(
        os.name == "nt" and sys.version_info >= (3, 11) and sys.maxsize > 2**32,
        "64-bit Windows with Python 3.11+ required",
    )
    require(not options.output.is_symlink(), "Output cannot be a symbolic link")
    options.game = options.game.resolve(strict=True)
    options.output = options.output.resolve()
    require(
        len(options.output.drive) == 2 and len(options.game.drive) == 2,
        "Use a local game and output folder",
    )
    if options.command == "render":
        options.match = options.match.resolve(strict=True)
        require(
            len(options.match.drive) == 2
            and not options.output.is_relative_to(options.match),
            "Keep the practice recording separate",
        )
        options.demo = options.match / "practice.dem"
    if options.worker:
        require(
            Path.cwd().name.startswith(".client-")
            and Path.cwd().parent == options.output.parent
            and not Path.cwd().is_relative_to(options.game),
            "Invalid worker directory",
        )
        try:
            if options.command == "record":
                record(options)
            else:
                capture_worker(options, render_source(options))
        except (
            ValueError,
            OSError,
            RuntimeError,
            LookupError,
            TypeError,
            subprocess.SubprocessError,
        ) as exc:
            write_json(Path("failure.json"), {"reason": str(exc)[:240]})
            return 1
    else:
        print(json.dumps(run(options)))
    return 0


if __name__ == "__main__":
    try:
        sys.exit(main())
    except (
        ValueError,
        OSError,
        RuntimeError,
        LookupError,
        TypeError,
        subprocess.SubprocessError,
    ) as exc:
        print(str(exc)[:240], file=sys.stderr)
        sys.exit(1)
