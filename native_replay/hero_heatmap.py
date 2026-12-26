"""Aggregate recorded movement or measured spectator cameras, preserving complete samples."""

import argparse
import json
import math
import random
import sys
import tempfile
from collections import Counter, defaultdict
from pathlib import Path

if __name__ == "__main__":
    sys.path.insert(0, str(Path(__file__).resolve().parent))

from engine_host import require
from hero_plan import header, rows

CELL = 512


def signed(angle):
    return (angle + 180) % 360 - 180


def tracks(paths, client, hero, team):
    for path in sorted(paths):
        h = header(path)
        if client and client != h["client"]:
            continue
        samples = []
        for row in rows(path, h):
            for a in row["heroes"]:
                if (not hero or a["hero"] == hero) and (not team or a["team"] == team):
                    samples.append(
                        dict(
                            match=h["match"], client=h["client"], tick=row["tick"], **a
                        )
                    )
        if samples:
            yield h["match"], samples


def captures(paths, client, hero, team):
    from client_plan import read_document
    from hero_batch import inspect
    from hero_plan import validate_header, vector

    batches = defaultdict(list)
    for path in sorted(paths):
        plan = read_document(path / "batch.json")
        h = plan["header"]
        validate_header(h)
        if not client or client == h["client"]:
            batches[h["match"]].append((path, plan))

    for match, sources in sorted(batches.items()):
        group = {}
        original = sources[0][1]["header"]
        for path, plan in sources:
            h = plan["header"]
            require(
                h["recording"] == original["recording"]
                and h["client"] == original["client"],
                "Different recordings share a match ID",
            )
            for folder in sorted(path.iterdir()):
                if not folder.is_dir() or folder.name.startswith(".follow-"):
                    continue
                require(not folder.is_symlink(), "Unexpected batch link")
                job = read_document(folder / "review.json")["job"]
                require(
                    {k: v for k, v in job.items() if k != "events"}
                    == {k: v for k, v in plan.items() if k != "selection"},
                    "Mixed capture batch",
                )
                checked = inspect(folder, job)
                if checked["status"] == "held":
                    continue
                for event, item in zip(job["events"], checked["frames"], strict=True):
                    if (hero and event["hero"] != hero) or (
                        team and event["team"] != team
                    ):
                        continue
                    frame = item["frame"]
                    require(
                        frame["tick"] == event["tick"]
                        and frame["engine_tick"] == event["engine_tick"]
                        and vector(frame["camera"], 7, 65536)
                        and 0 < frame["camera"][6] < 179,
                        "Invalid camera observation",
                    )
                    key = event["tick"], event["entity"]
                    sample = dict(
                        match=match, client=h["client"], camera=frame["camera"], **event
                    )
                    require(
                        group.get(key, sample) == sample, "Conflicting camera samples"
                    )
                    group[key] = sample
        if group:
            yield match, [group[key] for key in sorted(group)]


def aggregate(inputs, source, count, seed):
    require(1 <= count <= 10000, "Choose 1 to 10,000 examples")
    rng = random.Random(seed)
    cells = defaultdict(lambda: [0, 0.0, 0.0, 0.0, 0.0, set()])
    bins = Counter()
    angles = Counter()
    clients = Counter()
    by_match = {}
    reservoirs = []
    for mid, events in inputs:
        require(mid not in by_match and events, "Duplicate or empty match")
        by_match[mid] = len(events)
        clients[events[0]["client"]] += 1
        reservoirs.append(rng.sample(events, min(count, len(events))))
        weight = 1 / len(events)
        for event in events:
            x, y, z = event["origin"]
            pitch, yaw = event["eye"] if source == "eye" else event["camera"][3:5]
            pitch = signed(pitch)
            yaw = yaw % 360
            i, j = math.floor(x / CELL), math.floor(y / CELL)
            a = cells[i, j]
            a[0] += 1
            a[1] += weight
            a[2] += weight * math.cos(math.radians(yaw))
            a[3] += weight * math.sin(math.radians(yaw))
            a[4] += weight * pitch
            a[5].add(mid)
            key = math.floor(yaw / 30), math.floor(pitch / 10)
            bins[i, j, math.floor(z / CELL), *key] += weight
            angles[key] += weight
    n = len(by_match)
    require(n > 0, "No matching observations")
    examples = []
    while reservoirs and len(examples) < count:
        group = rng.choice(reservoirs)
        examples.append(group.pop())
        if not group:
            reservoirs.remove(group)
    result = []
    for (x, y), (samples, w, dx, dy, pitch, matches) in sorted(cells.items()):
        result.append(
            dict(
                x=x,
                y=y,
                n=samples,
                matches=len(matches),
                weight=w / n,
                yaw=math.degrees(math.atan2(dy, dx)) % 360,
                agreement=math.hypot(dx, dy) / w,
                pitch=pitch / w,
            )
        )
    return dict(
        schema=1,
        source=source,
        cell_size=CELL,
        clients=dict(clients),
        matches=by_match,
        samples=sum(by_match.values()),
        seed=seed,
        examples=examples,
        cells=result,
        angle_weights=[[i * 30, j * 10, w / n] for (i, j), w in sorted(angles.items())],
        joint_weights=[
            [i, j, k, a * 30, b * 10, w / n]
            for (i, j, k, a, b), w in sorted(bins.items())
        ],
    )


def svg(data):
    title = "Recorded aim" if data["source"] == "eye" else "Spectator camera"
    cells = data["cells"]
    extent = max(24, max(max(abs(c["x"]), abs(c["y"])) + 1 for c in cells))
    scale = 352 / extent
    peak = max(c["weight"] for c in cells)
    parts = [
        """<svg xmlns="http://www.w3.org/2000/svg" width="1240" height="970" viewBox="0 0 1240 970" font-family="Segoe UI,DejaVu Sans,sans-serif" fill="#ecf1f5">
<rect width="1240" height="970" rx="18" fill="#101722"/>
<rect x="38" y="146" width="734" height="734" fill="#0b1019" rx="12"/>
<text x="50" y="48" font-size="16" fill="#77dcca" letter-spacing="3">REPLAYLAB  /  MIDTOWN</text>"""
    ]

    def label(x, y, s, size=16, color="#b5c5d5"):
        parts.append(
            f'<text x="{x}" y="{y}" font-size="{size}" fill="{color}">{s}</text>'
        )

    label(48, 100, "Hero positions", 39, "white")
    label(794, 100, title, 34, "white")
    label(
        50,
        130,
        f"{len(data['matches'])} matches   /   {data['samples']:,} samples   /   {len(data['clients'])} client versions",
    )
    for i in range(-extent, extent + 1, 4):
        t = i * scale
        parts.append(
            f'<path d="M53 {513 - t}h704 M{405 + t} 161v704" stroke="#1b3043" fill="none"/>'
        )

    def color(value):
        stops = [
            (28, 52, 84),
            (34, 117, 166),
            (51, 195, 186),
            (205, 239, 177),
            (255, 185, 87),
        ]
        v = max(0, min(value, 1)) * 4
        i = min(3, int(v))
        return "#" + "".join(
            f"{round(a + (b - a) * (v - i)):02x}"
            for a, b in zip(stops[i], stops[i + 1], strict=True)
        )

    for c in cells:
        x = 405 + c["x"] * scale
        y = 513 - (c["y"] + 1) * scale
        v = math.log1p(c["weight"] * 100000) / math.log1p(peak * 100000)
        parts.append(
            f'<rect x="{x:.2f}" y="{y:.2f}" width="{scale - 0.6:.2f}" height="{scale - 0.6:.2f}" fill="{color(v)}"><title>X {c["x"] * CELL}, Y {c["y"] * CELL}. {c["n"]} samples in {c["matches"]} matches. Pitch {c["pitch"]:.1f}°</title></rect>'
        )
        if c["agreement"] >= 0.35 and c["n"] >= 12:
            ink = "#092036" if v > 0.35 else "#dbf4fc"
            parts.append(
                f'<path transform="translate({x + scale / 2:.2f} {y + scale / 2:.2f}) rotate({-c["yaw"]:.1f})" d="M-4 0H4M1 -3L4 0 1 3" fill="none" stroke="{ink}" stroke-width="1.25"/>'
            )
    label(60, 180, "+Y", 13)
    label(722, 866, "+X", 13)
    for i in range(120):
        parts.append(
            f'<rect x="{55 + i * 2}" y="908" width="2.1" height="10" fill="{color(i / 119)}"/>'
        )
    label(55, 941, "Less time", 14)
    label(221, 941, "More time", 14)
    label(345, 920, "Each match carries the same weight.", 16)
    label(345, 943, "Each square spans 512 world units.", 15)
    angle = {(a, b): w for a, b, w in data["angle_weights"]}
    peak = max(angle.values())
    label(794, 165, "Pitch by heading", 22, "white")
    label(794, 195, "Left to right from 0° to 360° yaw", 15)
    for i in range(12):
        for j in range(-9, 9):
            v = angle.get((i * 30, j * 10), 0)
            parts.append(
                f'<rect x="{795 + i * 32}" y="{218 + (8 - j) * 21}" width="30" height="19" fill="{color(math.sqrt(v / peak)) if v else "#1a2738"}"><title>Yaw {i * 30}° to {(i + 1) * 30}°. Pitch {j * 10}° to {(j + 1) * 10}°. {100 * v:.2f}%</title></rect>'
            )
    for i in (0, 90, 180, 270):
        label(795 + i // 30 * 32, 617, f"{i}°", 14)
    for j in [-60, -30, 0, 30, 60]:
        label(1184, 413 - j * 2.1, f"{j}°", 13)
    label(795, 663, "How to read this", 21, "white")
    for i, line in enumerate(
        [
            "Warm cells have more observations.",
            "Arrows show a shared facing direction.",
            "Mixed or sparse cells have no arrow.",
            "Positive pitch points down.",
            "Positions come from the hero's body.",
            "Use the joint samples for camera planning.",
            "Eye angles can differ from spectator angles."
            if data["source"] == "eye"
            else "Pairs count once at each tick.",
        ]
    ):
        label(795, 700 + i * 30, line, 16)
    parts.append("</svg>")
    return "".join(parts)


def main():
    parser = argparse.ArgumentParser(
        prog="replaylab hero-heatmap", description=__doc__, allow_abbrev=False
    )
    parser.add_argument(
        "paths",
        nargs="+",
        type=Path,
        help="Tracks or folders of tracks. With --captures, hero-batch output folders.",
    )
    parser.add_argument(
        "--out",
        required=True,
        type=Path,
        help="New folder for the map, distributions and sampled observations",
    )
    parser.add_argument(
        "--captures",
        action="store_true",
        help="Use verified spectator cameras. Otherwise use recorded eye angles.",
    )
    parser.add_argument("--client", type=int, help="Keep one replay client version")
    parser.add_argument("--hero", type=int, help="Keep one hero ID")
    parser.add_argument("--team", choices=(2, 3), type=int)
    parser.add_argument(
        "--samples",
        type=int,
        default=256,
        help="Maximum examples to draw. Default 256.",
    )
    parser.add_argument(
        "--seed", type=int, default=42, help="Reproducible sample seed. Default 42."
    )
    a = parser.parse_args()
    require(
        not a.out.exists() and not a.out.is_symlink(), "Choose a new heatmap directory"
    )
    paths = (
        a.paths
        if a.captures
        else [
            p
            for path in a.paths
            for p in (path.glob("*.jsonl") if path.is_dir() else [path])
        ]
    )
    groups = (captures if a.captures else tracks)(paths, a.client, a.hero, a.team)
    data = aggregate(groups, "camera" if a.captures else "eye", a.samples, a.seed)
    with tempfile.TemporaryDirectory(dir=a.out.parent) as tmp:
        stage = Path(tmp) / "map"
        stage.mkdir()
        (stage / "heatmap.svg").write_text(svg(data), encoding="utf-8")
        (stage / "examples.json").write_text(
            json.dumps(data["examples"], allow_nan=False)
        )
        (stage / "distribution.json").write_text(json.dumps(data, allow_nan=False))
        stage.rename(a.out)
    print(
        len(data["matches"]),
        "matches,",
        data["samples"],
        "samples,",
        len(data["cells"]),
        "cells",
    )


if __name__ == "__main__":
    try:
        main()
    except (ValueError, TypeError, KeyError, OSError) as exc:
        sys.exit(str(exc))
