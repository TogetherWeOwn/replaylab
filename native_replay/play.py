"""Capture review images through the installed client in a separate process."""

import argparse
import ctypes as C
import hashlib
import json
import os
import shutil
import struct
import subprocess
import sys
import tempfile
import zlib
from contextlib import contextmanager, nullcontext
from dataclasses import asdict
from pathlib import Path

if __name__ == "__main__":
    sys.path.insert(0, str(Path(__file__).resolve().parent))

from client_demo import WARMUP
from client_plan import (
    ViewRejected,
    confirm_loaded,
    confirm_pose,
    confirm_world,
    inspect_recording,
    loaded_modules,
    natural,
    read_document,
    shot_for,
    steam_build,
    supports_extended,
    vector,
)
from engine_host import require, sha

REJECTED_VIEW = 3


def write_capture(file, width, height, rgba):
    require(
        len(rgba) == width * height * 4
        and min(len(set(rgba[c::4])) for c in range(3)) > 1,
        "Blank or incomplete frame",
    )
    import binascii

    def chunk(tag, content):
        return (
            struct.pack(">I", len(content))
            + tag
            + content
            + struct.pack(">I", binascii.crc32(tag + content))
        )

    data = b"".join(
        b"\0" + rgba[n : n + width * 4] for n in range(0, len(rgba), width * 4)
    )
    with file.open("xb") as out:
        out.write(b"\x89PNG\r\n\x1a\n")
        out.write(chunk(b"IHDR", struct.pack(">IIBBBBB", width, height, 8, 6, 0, 0, 0)))
        out.write(chunk(b"IDAT", zlib.compress(data)))
        out.write(chunk(b"IEND", b""))


def game_closed():
    tasklist = Path(os.environ["SystemRoot"]) / "System32" / "tasklist.exe"
    result = subprocess.run(
        [tasklist, "/FI", "IMAGENAME eq deadlock.exe", "/NH", "/FO", "CSV"],
        stdout=subprocess.PIPE,
        check=True,
        timeout=10,
    )
    require(
        b"deadlock.exe" not in result.stdout.lower(),
        "Close Deadlock before offline capture",
    )


@contextmanager
def worker_slot():
    kernel = C.WinDLL("kernel32", use_last_error=True)
    create = kernel.CreateMutexW
    create.argtypes = [C.c_void_p, C.c_int, C.c_wchar_p]
    create.restype = C.c_void_p
    lock = create(None, False, r"Local\ReplayLab.NativeClient")
    error = C.get_last_error()
    require(lock, "Cannot reserve the renderer")
    try:
        require(error != 183, "Another ReplayLab client is active")
        yield
    finally:
        kernel.CloseHandle(C.c_void_p(lock))


def write_json(path, doc):
    with path.open("x", encoding="utf-8") as out:
        json.dump(doc, out, allow_nan=False, indent=2, sort_keys=True)
        out.write("\n")


def camera_indices(options):
    indices = (options.view, *getattr(options, "also", ()))
    if len(indices) > 1:
        require(
            options.measure
            and options.no_spectator_glow
            and options.width == 1280
            and options.rewrite is None
            and len(indices) <= 6
            and len(set(indices)) == len(indices)
            and all(map(natural, indices)),
            "Share a scene only for 2 to 6 distinct measured original cameras",
        )
    return indices


def public_views(options):
    indices = camera_indices(options)
    views = {}
    scene = None
    for index in indices:
        view = shot_for(
            options.plan, index, options.game, options.demo, options.rewrite
        )
        key = (
            view.match,
            view.original,
            view.recording,
            view.version,
            view.build,
            view.tick,
            view.engine_tick,
        )
        require(scene is None or scene == key, "Different recordings, builds or clocks")
        scene = key
        views[str(index) if len(indices) > 1 else "."] = view
    return views


def needs_own_scene(inventory, pose):
    from client_instances import rear_camp

    return any(
        not a.drawable
        and a.model is not None
        and not rear_camp(a.kind, a.token, a.team, a.model, a.origin, pose)
        for a in inventory
    )


def capture_worker(options, practice=None):
    from client_demo import playback
    from client_frames import capture, observe_renderer
    from client_start import Endpoints, open_client
    from practice_config import without_spectator_glow

    result = Path("result")
    require(
        result.is_dir() and not any(result.iterdir()),
        "Missing empty worker destination",
    )
    game = options.game
    with worker_slot():
        game_closed()
        endpoints = Endpoints(Path.cwd() / "offline-stop")
        endpoints.check()
        if practice is None:
            views = public_views(options)
            shot = next(iter(views.values()))
        else:
            from practice_plan import audit_summary, check_players, recording_for

            views = practice.views(options)
            shot = next(iter(views.values()))
        require(steam_build(game) == shot.build, "Study needs the matching Steam build")
        require(
            shot.version
            == int(
                dict(
                    line.split("=", 1)
                    for line in (game / "citadel/steam.inf").read_text().splitlines()
                    if "=" in line
                )["ClientVersion"]
            ),
            "Game version changed",
        )
        demo = Path("playback.dem").resolve()
        with options.demo.open("rb") as source, demo.open("xb") as dst:
            shutil.copyfileobj(source, dst, 1 << 20)
        recording = (
            inspect_recording(demo, shot, options.rewrite)
            if practice is None
            else recording_for(demo, practice, shot)
        )
        width = options.width
        height = width * 9 // 16
        pending = []
        held = None
        inventory = None
        public = (
            practice is None
            and supports_extended(shot.build, shot.version)
            and shot.original == shot.recording
            and options.rewrite is None
        )
        no_glow = options.no_spectator_glow
        if no_glow:
            require(
                options.measure and (practice is not None or public),
                "--no-spectator-glow requires --measure and a supported original recording",
            )
        with (
            open_client(game, width, height) as rt,
            observe_renderer(rt.modules["tier0"]) as (critical, warnings, missing),
            playback(rt, demo, recording, shot) as world,
            without_spectator_glow(rt) if no_glow else nullcontext() as check_display,
        ):
            endpoints.check()
            if practice is not None:
                check_players(world.player, practice)
            for name, view in views.items():
                folder = result / name
                if folder != result:
                    folder.mkdir()
                if (
                    public
                    and inventory is not None
                    and needs_own_scene(inventory, view.pose)
                ):
                    write_json(folder / "retry.json", {"view": view.view})
                    continue
                probes = None
                if options.measure:
                    from client_probes import Measurements

                    probes = Measurements(
                        game,
                        folder,
                        check_display,
                        public_camera=view.pose if public else None,
                        practice=practice is not None,
                        selection=read_document(options.render_set)
                        if getattr(options, "render_set", None)
                        else None,
                    )
                start = endpoints.checks
                pixels, frame, held = capture(
                    world, view, critical, endpoints, probes, held
                )
                checks = endpoints.checks - start
                require(not critical, "Renderer reported an error")
                meta = dict(world.player.metadata)
                meta.update(
                    groups=world.groups,
                    signon_packets=recording.signon,
                    last_tick=recording.last_tick,
                )
                if practice is not None:
                    meta["practice"] = audit_summary(practice, view, frame)
                image = folder / "frame.png"
                write_capture(image, width, height, pixels)
                evidence = {}
                if probes:
                    if inventory is None:
                        inventory = probes.inventory
                    require(
                        probes.inventory == inventory,
                        "Actor state changed between cameras",
                    )
                    proof = folder / "visibility.json"
                    write_json(proof, probes.report(width, view.build))
                    evidence["visibility_sha256"] = sha(proof)
                pending.append(
                    (
                        folder,
                        {
                            "source": asdict(view),
                            "frame": frame,
                            "index": meta,
                            "endpoint_checks": checks,
                            "rgba_sha256": hashlib.sha256(pixels).hexdigest(),
                            "png_sha256": sha(image),
                            **evidence,
                        },
                    )
                )
            loaded = loaded_modules(game, rt.modules)
            endpoints.check()
        endpoints.check()
        require(not critical, "Renderer reported an error")
        game_closed()
        require(
            steam_build(game) == shot.build
            and sha(demo) == sha(options.demo) == shot.recording,
            "Replay or Steam build changed during capture",
        )
        shared = endpoints.checks - sum(row["endpoint_checks"] for _, row in pending)
        require(shared == 4, "Missing shared offline checks")
        for folder, row in pending:
            row["endpoint_checks"] += shared
            write_json(
                folder / "frame.json",
                {
                    "schema": 1,
                    "use": "review_only",
                    "loaded_modules": loaded,
                    **row,
                    "labels_produced": False,
                    "width": width,
                    "height": height,
                    "pipeline": "Citadel",
                    "warnings": dict(warnings),
                    "missing_resources": sorted(missing),
                    "client_profile": sha(
                        Path(__file__).with_name("client_modules.json")
                    ),
                    "render_profile": sha(Path(__file__).with_name("profile.json")),
                },
            )


def verify_result(output, options, practice=None, requested=None):
    receipt = read_document(output / "frame.json")
    confirm_loaded(options.game, receipt.get("loaded_modules"))
    frame = receipt["frame"]
    shot = receipt["source"]
    width = options.width
    require(
        receipt["schema"] == 1
        and receipt["pipeline"] == "Citadel"
        and receipt["client_profile"]
        == sha(Path(__file__).with_name("client_modules.json"))
        and receipt["render_profile"] == sha(Path(__file__).with_name("profile.json"))
        and natural(receipt["endpoint_checks"])
        and receipt["endpoint_checks"] >= 4 + 2 * (1 + WARMUP)
        and receipt["use"] == "review_only"
        and receipt["labels_produced"] is False,
        "Unrecognized capture type",
    )
    confirm_world(
        receipt["index"]["groups"], practice=practice is not None, build=shot["build"]
    )
    if practice is None:
        requested = shot_for(
            options.plan, options.view, options.game, options.demo, options.rewrite
        )
    else:
        from practice_plan import audit_summary

        require(
            receipt["index"]["practice"] == audit_summary(practice, requested, frame)
            and receipt["index"]["last_tick"] == practice.last
            and all(s["type"] == "player" for s in frame["subjects"]),
            "Mismatched practice capture",
        )
    require(
        json.dumps(shot, sort_keys=True)
        == json.dumps(asdict(requested), sort_keys=True),
        "Wrong recording or camera",
    )
    confirm_pose(frame["camera"], requested.pose)
    require(
        frame["observer_mode"] == 4
        and frame["camera"] == frame["session_camera"]
        and len(frame["camera"]) == 7,
        "Camera disagreement",
    )
    require(
        natural(frame["engine_tick"])
        and natural(frame["tick"])
        and frame["engine_tick"] == shot["engine_tick"]
        and frame["tick"] == shot["tick"]
        and frame["clocks"] == [shot["engine_tick"]] * 4,
        "Mismatched clocks",
    )
    require(
        natural(frame["entities"])
        and 2 <= frame["entities"] <= 16384
        and len(frame["subjects"]) == 2
        and all(
            natural(r["entity"])
            and natural(r["serial"])
            and r["type"]
            and (r["entity"], r["serial"], vector(r["packet_origin"], 3))
            == (s.entity, s.serial, s.origin)
            and vector(r["scene_origin"], 3)
            for r, s in zip(frame["subjects"], (requested.hero, requested.unit))
        ),
        "Mismatched identities",
    )
    require(
        receipt["width"] == width
        and receipt["height"] == width * 9 // 16
        and receipt["png_sha256"] == sha(output / "frame.png"),
        "Wrong frame",
    )
    expected = {"frame.json", "frame.png"}
    if options.measure:
        from client_probes import verify_probe

        proof = verify_probe(output, receipt, no_glow=options.no_spectator_glow)
        if getattr(options, "render_set", None):
            require(
                proof["selection"]["classes"]
                == read_document(options.render_set)["classes"],
                "Capture selection changed",
            )
        else:
            require("selection" not in proof, "Unexpected capture selection")
        receipt["color_patches"] = proof["color_patches"]
        expected.update(f"glass-{row['entity']}.rgba" for row in proof.get("glass", []))
        expected.update({"visibility.json", "depth"})
    else:
        require("visibility_sha256" not in receipt, "Unexpected depth reference")
    require(
        {p.name for p in output.iterdir()} == expected,
        "Unexpected output files",
    )
    return receipt


def publish(out, game, args, verify, timeout=180):
    require(not out.exists() and not out.is_symlink(), "Output already exists")
    require(
        out.parent.is_dir() and not out.is_relative_to(game),
        "Output must have an existing parent outside the game",
    )
    with tempfile.TemporaryDirectory(prefix=".client-", dir=out.parent) as tmp:
        stage = Path(tmp) / "result"
        stage.mkdir()
        proc = subprocess.run(
            args,
            cwd=tmp,
            check=False,
            stdin=subprocess.DEVNULL,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            timeout=timeout,
        )
        if proc.returncode == 51 or (Path(tmp) / "offline-stop").exists():
            raise ValueError(
                "Offline check stopped the worker after a network endpoint was observed"
            )
        if proc.returncode:
            error = Path(tmp) / "failure.json"
            reason = (
                read_document(error)["reason"]
                if error.is_file()
                else f"Worker stopped ({proc.returncode})"
            )
            if proc.returncode == REJECTED_VIEW and error.is_file():
                raise ViewRejected(reason)
            raise ValueError(reason)
        report = verify(stage)
        require(not out.exists(), "Destination taken during capture")
        stage.rename(out)
    return report


def run(options):
    out = options.output
    require(not out.exists() and not out.is_symlink(), "Output already exists")
    require(
        options.demo.suffix.lower() == ".dem" and options.demo.is_file(),
        "Expected a local .dem file",
    )
    require(
        options.game.is_dir() and options.plan.is_dir(), "Missing game or camera plan"
    )
    program = Path(__file__).resolve()
    args = [
        sys.executable,
        "-I",
        "-B",
        program,
        "--worker",
        "--game",
        options.game,
        "--plan",
        options.plan,
        "--view",
        str(options.view),
        "--demo",
        options.demo,
        "--output",
        out,
        "--width",
        str(options.width),
    ]
    if options.measure:
        args.append("--measure")
    if options.no_spectator_glow:
        require(
            options.measure and options.rewrite is None,
            "--no-spectator-glow requires --measure and an original recording",
        )
        args.append("--no-spectator-glow")
    if options.rewrite:
        args += ["--rewrite", options.rewrite]
    if getattr(options, "render_set", None):
        require(
            options.no_spectator_glow, "Selection requires measured display controls"
        )
        args += ["--render-set", options.render_set]
    indices = camera_indices(options)
    if len(indices) > 1:
        args += ["--also", *map(str, indices[1:])]

        def verify_group(stage):
            require(
                {p.name for p in stage.iterdir()} == set(map(str, indices)),
                "Incomplete camera group",
            )
            for index in indices:
                folder = stage / str(index)
                retry = folder / "retry.json"
                if retry.exists():
                    require(
                        index != indices[0]
                        and list(folder.iterdir()) == [retry]
                        and read_document(retry) == {"view": index},
                        "Unexpected standalone camera request",
                    )
                    continue
                one = argparse.Namespace(
                    **(vars(options) | {"view": index, "also": []})
                )
                verify_result(folder, one)

        publish(
            out, options.game, args, verify_group, timeout=180 + 60 * (len(indices) - 1)
        )
        print(json.dumps({"views": indices, "use": "review_only"}))
        return
    report = publish(
        out, options.game, args, lambda stage: verify_result(stage, options)
    )
    print(
        json.dumps(
            {
                "frame": str(out / "frame.png"),
                "tick": report["frame"]["tick"],
                "warnings": report["warnings"],
                "color_patches": report.get("color_patches"),
                "use": report["use"],
            }
        )
    )


def main():
    parser = argparse.ArgumentParser(
        description="Review one free-camera image from a local Deadlock recording. Close the game and leave Steam running."
    )
    parser.add_argument(
        "--game",
        required=True,
        type=Path,
        help="Deadlock game folder with bin, citadel and core",
    )
    parser.add_argument(
        "--demo", required=True, type=Path, help="Trusted .dem from the local library"
    )
    parser.add_argument(
        "--plan",
        required=True,
        type=Path,
        help="Folder with motion.json and views.json",
    )
    parser.add_argument(
        "--view", required=True, type=int, help="Zero-based view in views.json"
    )
    parser.add_argument(
        "--also", type=int, nargs="+", default=[], help=argparse.SUPPRESS
    )
    parser.add_argument("--output", required=True, type=Path, help="New review folder")
    parser.add_argument(
        "--rewrite",
        type=Path,
        help="Receipt from replay_roundtrip for an equivalent recording",
    )
    parser.add_argument("--width", type=int, choices=(640, 1280), default=640)
    parser.add_argument(
        "--measure",
        action="store_true",
        help="Save separate scene-depth checks for client label review",
    )
    parser.add_argument(
        "--no-spectator-glow",
        action="store_true",
        help="Disable replay player and trooper highlights for a measured original recording on a verified build",
    )
    parser.add_argument("--worker", action="store_true", help=argparse.SUPPRESS)
    parser.add_argument("--render-set", type=Path, help=argparse.SUPPRESS)
    options = parser.parse_args()
    require(
        os.name == "nt" and sys.version_info >= (3, 11),
        "Windows x64 and Python 3.11+ required",
    )
    require(not options.output.is_symlink(), "Output cannot be a symbolic link")
    for key in ("game", "demo", "plan", "output", "rewrite", "render_set"):
        path = getattr(options, key)
        if path is not None:
            setattr(options, key, path.resolve())
    if options.worker:
        try:
            capture_worker(options)
        except (
            ValueError,
            OSError,
            RuntimeError,
            LookupError,
            TypeError,
            subprocess.SubprocessError,
        ) as exc:
            write_json(Path("failure.json"), {"reason": str(exc)[:240]})
            return REJECTED_VIEW if isinstance(exc, ViewRejected) else 1
    else:
        run(options)
    return 0


if __name__ == "__main__":
    try:
        sys.exit(main())
    except ViewRejected as exc:
        print(json.dumps({"status": "held", "reason": str(exc)}))
        print(str(exc), file=sys.stderr)
        sys.exit(REJECTED_VIEW)
    except (ValueError, OSError, subprocess.TimeoutExpired) as exc:
        sys.exit(str(exc))
