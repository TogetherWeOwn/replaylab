"""Use measured hero camera offsets to plan a local practice shot."""

import json
import math
import subprocess
import sys
import tempfile
from collections import defaultdict
from pathlib import Path

if __name__ == "__main__":
    sys.path.insert(0, str(Path(__file__).resolve().parent))

from client_demo import WARMUP
from client_plan import confirm_pose, read_document
from engine_host import require, sha
from hero_plan import number, vector
from play import write_json
from practice_plan import BEGIN, RATE, load_practice, subject

PRACTICE_FOV = 106.2602


def references(dist, version):
    require(
        dist["schema"] == 1
        and dist["source"] == "camera"
        and 0 < len(dist["examples"]) <= 10000,
        "Use a measured hero-heatmap --captures distribution",
    )
    by_hero = defaultdict(list)
    for s in dist["examples"]:
        require(
            number(s["match"], 1)
            and str(s["match"]) in dist["matches"]
            and number(s["client"], 1)
            and number(s["hero"], 1)
            and number(s["tick"], 1)
            and number(s["entity"], 1, 16384)
            and vector(s["origin"], 3, 65536)
            and vector(s["eye"], 2, 360)
            and vector(s["camera"], 7, 65536),
            "Invalid camera example",
        )
        x, y, z, pitch, yaw, roll, fov = s["camera"]
        if (
            s["client"] == version
            and abs(roll) < 0.05
            and abs(fov - PRACTICE_FOV) < 0.05
            and abs(pitch) <= 89
            and abs(yaw) <= 360
            and 0 < math.dist((x, y, z), s["origin"]) <= 512
        ):
            by_hero[s["hero"]].append(s)
    require(
        by_hero, "No measured cameras with a compatible build, field of view and roll"
    )
    return by_hero


def transfer(ref, origin, eye):
    camera = ref["camera"]
    dx, dy, dz = [v - u for v, u in zip(camera[:3], ref["origin"], strict=True)]
    pitch = math.remainder(eye[0] - ref["eye"][0], 360)
    yaw = math.remainder(eye[1] - ref["eye"][1], 360)
    r = math.radians(yaw)
    return [
        origin[0] + dx * math.cos(r) - dy * math.sin(r),
        origin[1] + dx * math.sin(r) + dy * math.cos(r),
        origin[2] + dz,
        math.remainder(camera[3] + pitch, 360),
        (camera[4] + yaw) % 360,
    ]


def candidates(practice, tick, pawn, eye, ref, players):
    position = pawn["origin"]
    distance = math.dist(position, ref["origin"])
    dp, dy = [
        abs(math.remainder(a - b, 360)) for a, b in zip(eye, ref["eye"], strict=True)
    ]
    if distance > 2400 or abs(position[2] - ref["origin"][2]) > 200 or dp > 18:
        return
    pose = transfer(ref, position, eye)
    if abs(pose[3]) > 89:
        return
    for other in players:
        if not other["alive"] or other["team"] == pawn["team"]:
            continue
        x, y, z = [a - b for a, b in zip(other["origin"], pose[:3], strict=True)]
        gap = math.hypot(x, y)
        pan = abs(math.remainder(math.degrees(math.atan2(y, x)) - pose[4], 360))
        tilt = abs(math.degrees(math.atan2(-z - 44, gap)) - pose[3])
        if pan > 40 or tilt > 24 or not 180 < gap < 1350:
            continue
        ids = [pawn["entity"], other["entity"]]
        try:
            practice.request(tick, ids, pose)
        except ValueError:
            continue
        yield {
            "tick": tick,
            "players": ids,
            "eye": eye,
            "pose": pose,
            "reference": ref,
            "score": distance / 512 + dp / 10 + dy / 180 + pan / 30 + tilt / 20,
        }


def plan(practice, aim, dist):
    require(aim["recording"] == practice.digest, "Wrong practice recording")
    choices = references(dist, practice.build["version"])
    best = {}
    for frame in aim["frames"]:
        tick = frame["tick"]
        if not BEGIN + WARMUP <= tick < practice.last:
            continue
        row = practice.sample(tick)
        require(row["server_tick"] == frame["engine_tick"], "Wrong practice clock")
        players = {p["entity"]: p for p in row["players"]}
        for actor in frame["heroes"]:
            refs = choices.get(actor["hero"])
            if not refs:
                continue
            pawn = players[actor["entity"]]
            require(
                pawn["hero_id"] == actor["hero"]
                and pawn["team"] == actor["team"]
                and subject(pawn).serial == actor["serial"]
                and vector(actor["eye"], 2, 360),
                "Practice aim and server identity disagree",
            )
            if not pawn["alive"] or not pawn["model_loaded"]:
                continue
            for ref in refs:
                for view in candidates(
                    practice, tick, pawn, actor["eye"], ref, players.values()
                ):
                    second = tick // RATE
                    if second not in best or view["score"] < best[second]["score"]:
                        best[second] = view
    return sorted(best.values(), key=lambda v: (v["score"], v["tick"]))


def verify_pair(reports, view):
    require(
        len(reports) == 2
        and reports[0]["visibility_sha256"] == reports[1]["visibility_sha256"],
        "Visibility evidence did not repeat",
    )
    for report in reports:
        frame = report["frame"]
        confirm_pose(frame["camera"], [*view["pose"], 0])
        require(
            report["labels_produced"] is False
            and frame["tick"] == view["tick"]
            and abs(frame["camera"][6] - view["reference"]["camera"][6]) < 0.05,
            "Unexpected practice tick, field of view or labels",
        )


def render(game, practice_dir, root, view):
    players = list(map(str, view["players"]))
    pose = list(map(str, view["pose"]))
    subprocess.run(
        [
            sys.executable,
            "-I",
            "-B",
            Path(__file__).with_name("practice.py"),
            "render",
            "--game",
            game,
            "--match",
            practice_dir,
            "--tick",
            str(view["tick"]),
            "--players",
            *players,
            "--camera",
            *pose,
            "--also-view",
            *players,
            *pose,
            "--width",
            "1280",
            "--measure",
            "--no-spectator-glow",
            "--output",
            root,
        ],
        check=True,
        stdout=subprocess.DEVNULL,
        timeout=420,
    )
    reports = [read_document(root / f"view-{n:03}" / "frame.json") for n in range(2)]
    verify_pair(reports, view)
    return reports[0]["visibility_sha256"]


def main():
    game, practice_dir, map_dir, aim, out = map(Path, sys.argv[1:6])
    rank = int(sys.argv[6])
    require(
        not out.exists()
        and not out.is_symlink()
        and out.parent.is_dir()
        and all(
            not out.resolve().is_relative_to(p.resolve())
            for p in (game, practice_dir, map_dir)
        ),
        "Choose a new output directory outside the game, recording and heatmap",
    )
    distribution = map_dir / "distribution.json"
    digest = sha(distribution)
    practice = load_practice(practice_dir, game)
    views = plan(practice, read_document(aim), read_document(distribution))
    require(0 <= rank <= len(views), f"Choose a rank from 1 to {len(views)}")
    record = {
        "schema": 1,
        "source": "measured_spectator_transfer",
        "practice_sha256": practice.digest,
        "distribution_sha256": digest,
        "views": views,
        "labels_produced": 0,
        "use": "review_only",
    }
    with tempfile.TemporaryDirectory(dir=out.parent) as tmp:
        stage = Path(tmp).resolve() / "result"
        stage.mkdir()
        if rank:
            record["rank"] = rank
            record["visibility_sha256"] = render(
                game, practice_dir.resolve(), stage / "capture", views[rank - 1]
            )
        require(
            sha(distribution) == digest
            and load_practice(practice_dir, game).receipt_hash == practice.receipt_hash,
            "Practice or camera evidence changed",
        )
        write_json(stage / "plan.json", record)
        stage.rename(out)
    print(
        json.dumps(
            {
                "candidates": len(views),
                "rendered_rank": rank or None,
                "plan": str(out / "plan.json"),
            }
        )
    )


if __name__ == "__main__":
    try:
        main()
    except (
        ValueError,
        OSError,
        RuntimeError,
        LookupError,
        TypeError,
        subprocess.SubprocessError,
    ) as exc:
        sys.exit(str(exc)[:240])
