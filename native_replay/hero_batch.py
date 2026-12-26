"""Count or render native hero spectator frames from one verified local replay."""

import argparse
import hashlib
import json
import math
import os
import subprocess
import sys
import tempfile
import zlib
from collections import Counter
from dataclasses import asdict
from pathlib import Path

if __name__ == "__main__":
    sys.path.insert(0, str(Path(__file__).resolve().parent))

from client_plan import (
    ViewRejected,
    confirm_loaded,
    confirm_world,
    read_document,
    require_view,
)
from engine_host import require, sha
from hero_plan import Sampling, chunks, header, rows, selected
from hero_worker import installation, modes, shots
from play import game_closed, publish, write_json

HERE = Path(__file__).resolve().parent


def validate(result, mode, game, job):
    record = read_document(result / "capture.json")
    confirm_loaded(game, record["modules"])
    confirm_world(record["groups"], practice=False, build=job["installation"]["build"])
    require(
        record["mode"] == mode
        and record["glow"] is False
        and record["endpoint_checks"] >= 2 * len(job["events"])
        and len(record["records"]) == len(job["events"]),
        "Missing follow evidence",
    )
    expected = {"capture.json"}
    for shot, row in zip(shots(job), record["records"], strict=True):
        frame = row["frame"]
        camera = frame["camera"]
        (subject,) = frame["subjects"]
        name = str(shot.tick)
        require(
            frame["observer_mode"] == 2
            and frame["tick"] == shot.tick
            and frame["engine_tick"] == shot.engine_tick
            and frame["clocks"] == [shot.engine_tick] * 4
            and frame["session_camera"] == camera
            and len(camera) == 7
            and all(map(math.isfinite, camera))
            and any(camera[:3])
            and 0 < camera[6] < 179
            and subject["type"] == "player"
            and subject["entity"] == shot.hero.entity
            and subject["serial"] == shot.hero.serial
            and tuple(subject["packet_origin"]) == shot.hero.origin
            and sha(result / (name + ".png")) == row["png"],
            "Follow output changed",
        )
        expected.add(name + ".png")
        if job["visibility"] == "both":
            expected.add(name + ".z")
    require(expected == {p.name for p in result.iterdir()}, "Unexpected follow files")
    return record


def compare_depth(visible, hidden):
    a = memoryview(visible).cast("I")
    b = memoryview(hidden).cast("I")
    changed = 0
    for v, h in zip(a, b, strict=True):
        first = v & 0xFFFFFF
        second = h & 0xFFFFFF
        require_view(first >= second, "A surface moved closer when the hero was hidden")
        changed += first != second
    require_view(changed > 0, "No measurable hero silhouette")
    return changed


def measure_pair(root, results, job):
    changes = []
    for i, e in enumerate(job["events"]):
        visible, hidden = [results[k]["records"][i] for k in ("visible", "hidden")]
        require_view(visible["frame"] == hidden["frame"], "Mismatched paired views")

        def read_depth(mode, record, tick=e["tick"]):
            path = root / mode / (str(tick) + ".z")
            depth = zlib.decompress(path.read_bytes())
            require(
                len(depth) == job["width"] ** 2 * 9 // 4
                and hashlib.sha256(depth).hexdigest() == record["depth"],
                "Bad paired depth",
            )
            return depth

        changes.append(
            compare_depth(read_depth("visible", visible), read_depth("hidden", hidden))
        )
    return changes


def capture(root, game, demo, job):
    request = root / "request.json"
    write_json(request, job)
    results = {}
    visibility = job["visibility"]
    # A visible draw can leave a silhouette in the next hidden image.
    passes = (visibility,) if len(job["events"]) == 1 else modes(visibility)
    for mode in passes:
        args = [
            sys.executable,
            "-I",
            "-B",
            HERE / "hero_worker.py",
            game,
            demo,
            request,
            mode,
        ]
        stage = root / ("worker-" + mode)

        def verify(folder, task=mode):
            expected = modes(task)
            require(
                {p.name for p in folder.iterdir()} == set(expected),
                "Wrong worker outputs",
            )
            return {k: validate(folder / k, k, game, job) for k in expected}

        results.update(
            publish(
                stage,
                game,
                args,
                verify,
                timeout=180 + len(job["events"]) * 30,
            )
        )
        for k in modes(mode):
            (stage / k).rename(root / k)
    paired = measure_pair(root, results, job) if len(results) == 2 else None
    return results, paired


def digest(obj):
    return hashlib.sha256(
        json.dumps(obj, sort_keys=True, allow_nan=False).encode()
    ).hexdigest()


def inspect(folder, job):
    require(
        sha(folder / "review.json") == read_document(folder / "seal.json"),
        "Changed review record",
    )
    receipt = read_document(folder / "review.json")
    require(
        receipt["job"] == job and receipt["labels_produced"] == 0,
        "Different batch inputs",
    )
    status = receipt["status"]
    require(status in ("held", "review"), "Unrecognized capture status")
    expected = {"review.json", "seal.json"}
    if status == "review":
        require(len(receipt["frames"]) == len(job["events"]), "Incomplete batch")
        for frame, e in zip(receipt["frames"], job["events"], strict=True):
            for mode in modes(job["visibility"]):
                name = f"{e['tick']}-{mode}.png"
                require(sha(folder / name) == frame["images"][mode], "Image changed")
                expected.add(name)
    else:
        require(len(job["events"]) == 1 and receipt["reason"], "Invalid held view")
    require(
        expected == {p.name for p in folder.iterdir()}
        and not any(p.is_symlink() for p in folder.iterdir()),
        "Unexpected batch files",
    )
    return receipt


def commit(folder, root, job, results=None, paired=None, reason=None):
    target = root / "complete"
    target.mkdir()
    report = dict(job=job, labels_produced=0, status="held" if reason else "review")
    if reason:
        report["reason"] = reason
    else:
        mode = next(iter(results))
        report["warnings"] = {k: r["warnings"] for k, r in results.items()}
        report["missing"] = {k: r["missing"] for k, r in results.items()}
        report["modules"] = results[mode]["modules"]
        report["frames"] = []
        for i, event in enumerate(job["events"]):
            frame = results[mode]["records"][i]["frame"]
            row = dict(frame=frame, images={}, depth={})
            if paired is not None:
                row["revealed_pixels"] = paired[i]
            for k, r in results.items():
                source = root / k / (str(event["tick"]) + ".png")
                source.rename(target / f"{event['tick']}-{k}.png")
                row["images"][k] = r["records"][i]["png"]
                row["depth"][k] = r["records"][i]["depth"]
            report["frames"].append(row)
    write_json(target / "review.json", report)
    write_json(target / "seal.json", sha(target / "review.json"))
    inspect(target, job)
    require(not folder.exists(), "Concurrent output")
    target.rename(folder)


def render(out, game, demo, job):
    events = job["events"]
    first = events[0]
    folder = out / f"{first['entity']}-{first['tick']}-{events[-1]['tick']}"
    require(not folder.is_symlink(), "Unexpected output link")
    if folder.exists():
        yield folder, inspect(folder, job)
        return
    split = out / (folder.name + ".split")
    if not split.exists():
        with tempfile.TemporaryDirectory(dir=out, prefix=".follow-") as tmp:
            root = Path(tmp).resolve()
            try:
                results, paired = capture(root, game, demo, job)
            except ViewRejected as exc:
                if len(events) == 1:
                    commit(folder, root, job, reason=str(exc))
                else:
                    write_json(
                        root / "split", {"digest": digest(job), "reason": str(exc)}
                    )
                    (root / "split").rename(split)
            else:
                commit(folder, root, job, results, paired)
        if folder.exists():
            yield folder, inspect(folder, job)
            return
    failure = read_document(split)
    require(
        len(events) > 1 and failure["digest"] == digest(job) and failure["reason"],
        "Changed split",
    )
    print(folder.name, "retrying individually", failure["reason"], flush=True)
    for event in events:
        yield from render(out, game, demo, job | {"events": [event]})


def run(a):
    h = header(a.track)
    settings = Sampling(
        a.every, a.offset, a.start, a.stop, tuple(a.heroes or ()), a.limit, a.chunk
    )
    settings.check_grid(h)

    def batches():
        return chunks(selected(rows(a.track, h), settings), settings)

    count = Counter()
    jobs = 0
    for batch in batches():
        jobs += 1
        count[batch[0]["hero"]] += len(batch)
    require(jobs, "No eligible frames")
    print(
        json.dumps(
            dict(
                match=h["match"],
                hero_samples=sum(count.values()),
                heroes=count,
                images_requested=sum(count.values()) * len(modes(a.visibility)),
                chunks=jobs,
            )
        ),
        flush=True,
    )
    if not a.render:
        return
    require(
        a.game and a.home and a.out and os.name == "nt",
        "Rendering requires Windows, --game, --home and --out",
    )
    game_closed()
    game = a.game.resolve(strict=True)
    out = a.out.resolve()
    require(
        not a.out.is_symlink() and not out.is_relative_to(game) and out.parent.is_dir(),
        "Choose a new output outside the game",
    )
    mid = str(h["match"])
    base = a.home.resolve(strict=True) / "library" / mid
    demo = base / (mid + ".dem")
    receipt = read_document(base / "verified.json")
    require(
        receipt["match_id"] == h["match"]
        and receipt["client"] == h["client"]
        and receipt["sha256"] == h["recording"] == sha(demo),
        "Wrong recording",
    )
    config = dict(
        schema=1,
        header=h,
        installation=installation(game, h),
        width=a.width,
        visibility=a.visibility,
        track=sha(a.track),
        code=digest(
            {
                p.name: sha(p)
                for p in HERE.iterdir()
                if p.suffix in (".py", ".json")
                and not p.name.startswith("test_")
                and p.name != "hero_heatmap.py"
            }
        ),
    )
    plan = config | dict(selection=asdict(settings))
    if a.resume:
        require(
            read_document(out / "batch.json") == json.loads(json.dumps(plan)),
            "Resume with the original inputs and options",
        )
    else:
        with tempfile.TemporaryDirectory(dir=out.parent) as tmp:
            stage = Path(tmp) / "new"
            stage.mkdir()
            write_json(stage / "batch.json", plan)
            require(not out.exists(), "Choose a new output or use --resume")
            stage.rename(out)
    totals = Counter()
    for batch in batches():
        for path, report in render(out, game, demo, config | {"events": batch}):
            totals[report["status"]] += len(report["job"]["events"])
            print(path.name, report["status"], report.get("reason", ""), flush=True)
    require(
        config["track"] == sha(a.track)
        and h["recording"] == sha(demo)
        and config["installation"] == installation(game, h),
        "Source changed during batch",
    )
    print(json.dumps(dict(totals=totals, labels_produced=0)))


def main():
    parser = argparse.ArgumentParser(
        prog="replaylab hero-batch", description=__doc__, allow_abbrev=False
    )
    parser.add_argument("track", type=Path, help="Local hero-track JSON Lines file")
    parser.add_argument(
        "--every",
        type=int,
        default=64,
        help="Step in replay ticks. Default 64 (one second). Use 1 for every eligible tick.",
    )
    parser.add_argument(
        "--offset", type=int, default=0, help="Remainder on the tick grid"
    )
    parser.add_argument(
        "--start", type=int, default=0, help="First allowed replay tick"
    )
    parser.add_argument("--stop", type=int, default=2**32, help="Exclusive tick")
    parser.add_argument("--heroes", type=int, nargs="+", help="Hero IDs. Omit for all.")
    parser.add_argument("--limit", type=int, help="Maximum number of hero samples")
    parser.add_argument(
        "--chunk", type=int, default=8, help="Views per worker, 1 to 32. Default 8."
    )
    parser.add_argument(
        "--visibility",
        choices=["visible", "hidden", "both"],
        default="visible",
        help="Show the followed hero, hide them, or compare both at the same camera.",
    )
    parser.add_argument(
        "--width",
        type=int,
        choices=[640, 1280],
        default=1280,
        help="16:9 image width. Default 1280.",
    )
    parser.add_argument(
        "--game", type=Path, help="Steam game folder. Detected by ReplayLab."
    )
    parser.add_argument(
        "--home",
        type=Path,
        default=os.getenv("REPLAYLAB_HOME"),
        help="Local data folder containing library",
    )
    parser.add_argument(
        "--out", type=Path, help="Directory outside the game for review images"
    )
    parser.add_argument(
        "--render",
        action="store_true",
        help="Render the requested selection. Otherwise only count it.",
    )
    parser.add_argument(
        "--resume",
        action="store_true",
        help="Verify and reuse completed chunks with the original options.",
    )
    args = parser.parse_args()
    require(args.render or not args.resume, "Use --resume with --render")
    run(args)


if __name__ == "__main__":
    try:
        main()
    except (
        ValueError,
        OSError,
        LookupError,
        TypeError,
        subprocess.TimeoutExpired,
    ) as exc:
        sys.exit(str(exc))
