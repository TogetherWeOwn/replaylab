"""Automatic free-camera labels. Original game renders and review decisions stay separate."""

import contextlib
import hashlib
import json
import os
import shutil
import subprocess
import tempfile
import time
from collections import Counter, deque
from pathlib import Path

from library import (
    CLASSES,
    ENTITIES,
    EDITOR,
    EXTRA_CLASSES,
    LIB,
    REVIEW,
    SELECTABLE,
    STORE,
    atomic,
    capture_profiles,
    doctor,
    fetch,
    ingest,
    local,
    native,
    read,
    require,
    save,
    sha,
    targets,
)

DEFAULT = {
    "matches": [],
    "files": [],
    "build": "installed",
    "download": False,
    "budget_gib": 48,
    "classes": ["*"],
    "encounters": "all",
    "max_views": 8,
    "study_stride": 1,
    "share_scene": True,
    "min_gap": 64,
    "start": 0,
    "stop": 2**32 - 1,
    "size": 640,
    "validation": [],
    "test": [],
    "views": {},
    "plans": {},
    "reserve_gib": 5,
}


def selected(names):
    if names == ["*"]:
        return list(CLASSES)
    if names == ["all"]:
        return list(SELECTABLE)
    require(
        isinstance(names, list)
        and names
        and len(names) == len(set(names))
        and set(names) <= set(SELECTABLE),
        "Select distinct keys from the classes command",
    )
    return [name for name in SELECTABLE if name in names]


def requested(names):
    if names == ["everything"]:
        return list(ENTITIES)
    if isinstance(names, list) and any(k in REVIEW for k in names):
        require(
            len(names) == len(set(names)) and set(names) <= set(ENTITIES),
            "Select distinct keys from the entities command",
        )
        return [name for name in ENTITIES if name in names]
    return selected(names)


def needs_review(config):
    return any(k in REVIEW for k in requested(config["classes"]))


EVENTS = {"soul_ready": "orb", "deadhead": "deadhead", "soul_closed": "orb"}


def measurement(dir, key):
    result = subprocess.run(
        [EDITOR, "studio", "event-proof", dir, key], capture_output=True, text=True
    )
    require(result.returncode == 0, "Event measurement held: " + result.stderr.strip())
    return json.loads(result.stdout)


def resolved(config):
    keys = config["classes"]
    return requested(keys) if keys in (["*"], ["all"], ["everything"]) else list(keys)


def render_args(c):
    return (
        ["--render-classes", ",".join(c["render_classes"])]
        if c.get("render_classes")
        else []
    )


def check_render(doc, c):
    want = c.get("render_classes")
    actual = doc.get("render_classes", doc.get("options", {}).get("render_classes"))
    require(actual == want, "Renderer selection changed or not acknowledged")


def measured(c):
    return [] if c["classes"] == [] else selected(c["classes"])


def capture_config(config):
    config = config | {"render_classes": resolved(config)}
    if not needs_review(config):
        return config
    keys = requested(config["classes"])
    measured = [k for k in keys if k in SELECTABLE]
    return config | {
        "classes": measured,
        "events": [k for k in keys if k in EVENTS],
        "fight_views": any(k not in EVENTS for k in keys),
    }


def review_keys(job):
    return list(ENTITIES) if job["classes"] == ["everything"] else job["classes"]


def event_batches(mid, c, source, digest, work, plan_only=False, *, holds=None):
    keys = c.get("events", [])
    if not keys:
        return
    index = work / f"index-{mid}"
    if not index.exists():
        native(
            "index",
            LIB / str(mid) / f"{mid}.dem",
            index,
            "--npcs",
            "--event-evidence",
            "--stride",
            8,
            build=c["build"],
            quiet=True,
        )
    for key in keys:
        folder = work / f"{mid}-{key}"
        require(
            shutil.disk_usage(work).free > c["reserve_gib"] * 2**30,
            "Free space below reserve",
        )
        with lock(STORE / "render"):
            native(
                "event-batch",
                index,
                folder,
                "--match-id",
                mid,
                "--kind",
                EVENTS[key],
                *(["--before"] if key == "soul_closed" else []),
                "--start",
                c["start"],
                "--stop",
                c["stop"],
                "--limit",
                min(c["max_views"] or 128, 128),
                *render_args(c),
                *(["--plan-only"] if plan_only else []),
                build=c["build"],
                quiet=True,
            )
        plan = read(folder / "event-plan.json")
        check_render(plan, c)
        require(
            plan["source"] == source
            and plan["demo"] == digest
            and plan["match_id"] == mid
            and plan["options"]["kind"] == EVENTS[key]
            and plan["options"].get("before", False) is (key == "soul_closed"),
            "Event plan belongs to another replay or target",
        )
        print(f"Match {mid} · {len(plan['rows'])} {key} candidates", flush=True)
        if plan_only:
            continue
        doc = read(folder / "summary.json")
        require(
            doc["matches"] == [mid]
            and doc["source"] == source
            and doc["demo"] == digest
            and len(doc["views"]) == len(plan["rows"]),
            "Incomplete event batch",
        )
        for i, row in enumerate(doc["views"]):
            root = folder / f"view-{i:06}"
            require(
                row == read(root / "result.json")
                and row["match"] == mid
                and row["view"] == i
                and row["queue"] == sha(folder / "event-plan.json"),
                "Event result changed",
            )
            if row["status"] == "held":
                if holds is not None:
                    holds.append({**row, "class": key})
                print(key, row["reason"], flush=True)
                continue
            receipt = row["receipt"]
            image = root / "capture/frame.png"
            require(
                row["class"] == key
                and receipt["requested"] == plan["rows"][i]
                and receipt["png_hash"] == sha(image)
                and receipt["evidence"]["capture"] == sha(image.with_suffix(".json")),
                "Event capture changed",
            )
            if receipt.get("measurement") is not None:
                try:
                    measurement(root, key)
                except ValueError as error:
                    if holds is not None:
                        holds.append(
                            {
                                "match": mid,
                                "class": key,
                                "tick": row["tick"],
                                "view": i,
                                "reason": str(error),
                            }
                        )
                    continue
            yield key, i, image, receipt
        if (work.parent / "pause.request").is_file():
            raise RuntimeError("Paused at an event batch boundary")


def stage_events(c, source, records, work, stage, holds):
    rows = []
    for mid, digest in records.items():
        for key, i, image, receipt in event_batches(
            mid, c, source, digest, work, holds=holds
        ):
            split = split_for(c, mid)
            name = f"m{mid}-{key}-{i}"
            target = stage / "events" / split / (name + ".png")
            target.parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(image, target)
            save(target.with_suffix(".json"), receipt)
            rows.append(
                {
                    "id": name,
                    "match": mid,
                    "split": split,
                    "class": key,
                    "image": receipt["png_hash"],
                    "receipt": sha(target.with_suffix(".json")),
                    "view": i,
                    "recording": digest,
                    **{
                        k: receipt["requested"][k]
                        for k in ("tick", "engine", "target", "serial")
                    },
                }
            )
    save(stage / "events.json", rows)
    return len(rows)


def check(cfg):
    require(
        isinstance(cfg, dict) and set(cfg) <= set(DEFAULT),
        "Unknown configuration field",
    )
    c = DEFAULT | cfg
    require(
        all(type(v) is type(DEFAULT[k]) for k, v in c.items()), "Invalid option type"
    )
    require(c["matches"] or c["files"], "Select replays first")
    require(
        all(
            type(i) is int and 0 < i < 2**32
            for k in ("matches", "validation", "test")
            for i in c[k]
        ),
        "Invalid match ID",
    )
    require(
        0 <= c["start"] < c["stop"] < 2**32
        and c["min_gap"] >= 0
        and c["max_views"] >= 0
        and 1 <= c["study_stride"] <= 65535
        and c["size"] in (320, 640, 1280)
        and c["budget_gib"] > 0
        and c["reserve_gib"] >= 1,
        "Check ticks, storage budget, view limit and size",
    )
    require(
        c["encounters"] in ("all", "neutrals", "summons", "troopers"),
        "Unknown encounter type",
    )
    require(not set(c["validation"]) & set(c["test"]), "Conflicting holdout matches")
    require(all(isinstance(x, str) and x for x in c["files"]), "Enter replay filenames")
    c["files"] = [str(Path(f).resolve()) for f in c["files"]]
    c["plans"] = {
        mid: str(Path(folder).resolve()) for mid, folder in c["plans"].items()
    }
    requested(c["classes"])
    return c


def label(index, bounds, size):
    l, t, r, b = bounds
    require(0 <= l < r <= 1280 and 0 <= t < b <= 720, "Box outside image")
    pad = 0 if size == 1280 else 280
    h = 720 if size == 1280 else 1280
    return f"{index} {(l + r) / 2560:.9f} {(t + b + 2 * pad) / (2 * h):.9f} {(r - l) / 1280:.9f} {(b - t) / h:.9f}"


def hold(study):
    if study["ivy"]:
        return "Ivy form needs visual review"
    boxes = {o["id"]: o["bbox"] for o in study["objects"]}
    for p in study.get("color_patches") or []:
        if p["entity"] not in boxes:
            return "Color only, no confirmed body"
        l, t, r, b = boxes[p["entity"]]
        x, y, u, v = p["bbox"]
        if not (l <= x < u <= r and t <= y < v <= b):
            return "Effect outside the body box"
    return ""


def sample(batch, row, source, recording, size):
    mid, view = row["match"], row["view"]
    root = batch / str(mid) / f"view-{view:06}"
    require(read(root / "result.json") == row, "Changed batch result")
    if row["status"] not in ("awaiting_visual_review", "review_color_effects"):
        return None, row.get("reason", row["status"])
    review = root / "review"
    capture = root / "capture"
    require(sha(review / "client.json") == row["sha256"], "Changed review")
    doc = read(review / "client.json")
    s = doc["study"]
    require(
        sha(capture / "frame.json") == row["capture_sha256"] == s["capture"]["sha256"]
        and sha(review / "ids.png") == doc["mask"],
        "Changed capture or mask",
    )
    f = read(capture / "frame.json")
    origin = f["source"]
    require(
        s["source"] == [1280, 720]
        and s["group"] == f"match-{mid}"
        and s["recording"] == recording == origin["recording"]
        and origin["match"] == mid
        and origin["build"] == source["build"]
        and origin["version"] == source["client"]
        and origin["view"] == view
        and origin["tick"] == row["tick"] == s["tick"]
        and s["camera"] == f["frame"]["camera"]
        and s["practice"] is None
        and sha(capture / "frame.png") == s["image"] == f["png_sha256"]
        and sha(capture / "visibility.json") == f["visibility_sha256"],
        "Frame identity changed",
    )
    proof = read(capture / "visibility.json")
    if (batch / "batch.json").is_file() and "render_classes" in read(
        batch / "batch.json"
    )["client"]:
        selection = proof.get("selection", {})
        require(
            selection.get("classes")
            == read(batch / "batch.json")["client"]["render_classes"]
            and isinstance(selection.get("excluded"), list),
            "Changed renderer selection",
        )
        require(
            isinstance(proof.get("color_patches"), list)
            and proof["color_patches"] == s.get("color_patches"),
            "Missing or changed renderer effects",
        )
    require(
        all(
            proof["display"].get(k) is True
            for k in ("citadel_player_glow_disabled", "citadel_trooper_glow_disabled")
        ),
        "Spectator highlights must be off",
    )
    require(
        s["objects"]
        and all(o["class"] in SELECTABLE and o["pixels"] > 0 for o in s["objects"]),
        "Unexpected visible class or empty scene",
    )
    reason = hold(s)
    if reason:
        return None, reason
    image = review / ("frame.png" if size == 1280 else f"frame.{size}.png")
    digest = s["image"] if size == 1280 else doc["views"][[320, 640].index(size)]
    require(sha(image) == digest, "Changed training image")
    return (s, image, digest, doc["mask"]), ""


def choose(views, cfg, mid, queue=()):
    explicit = cfg["views"].get(str(mid))
    if explicit is not None:
        require(
            isinstance(explicit, list)
            and explicit
            and len(set(explicit)) == len(explicit)
            and all(type(i) is int and 0 <= i < len(views) for i in explicit),
            "Invalid explicit view list",
        )
        return explicit
    candidates = [
        i
        for i, v in enumerate(views)
        if cfg["start"] <= v["tick"] < cfg["stop"] and 0 not in v.get("rays", [])
    ]
    preferred = measured(cfg)
    candidates.sort(
        key=lambda i: (views[i]["class"] not in preferred, views[i]["tick"])
    )
    groups = {}
    for i in candidates:
        v = views[i]
        groups.setdefault((v["class"], v["zone"]), deque()).append(i)
    choices = []
    last = {}
    while groups:
        for key in list(groups):
            i = groups[key].popleft()
            if not groups[key]:
                del groups[key]
            t = views[i]["tick"]
            if t - last.get(key, -(2**32)) < cfg["min_gap"]:
                continue
            last[key] = t
            choices.append(i)
    ranked = set(queue)
    choices.sort(key=lambda i: (views[i]["class"] not in preferred, i not in ranked))
    distinct = []
    extra = []
    seen = set()
    for i in choices:
        tick = views[i]["tick"]
        (extra if tick in seen else distinct).append(i)
        seen.add(tick)
    return (distinct + extra)[: cfg["max_views"] or None]


def chunks(ids):
    for i in range(0, len(ids), 32):
        yield ids[i : i + 32]


@contextlib.contextmanager
def lock(path):
    path.mkdir(parents=True, exist_ok=True)
    with (path / ".studio.lock").open("a+b") as f:
        if os.name == "nt":
            import msvcrt

            msvcrt.locking(f.fileno(), msvcrt.LK_NBLCK, 1)
        else:
            import fcntl

            fcntl.flock(f, fcntl.LOCK_EX | fcntl.LOCK_NB)
        yield


def resolve(c):
    _, source = doctor(c["build"])
    require(
        capture_profiles().get(source["build"]) == source["client"],
        f"No renderer profile for Steam build {source['build']} and client {source['client']}. "
        "Use builds to find a supported game copy.",
    )
    if any(key in EXTRA_CLASSES for key in measured(c)):
        require(
            (source["build"], source["client"]) == (27678042, 6965),
            "Additional objectives need the verified 6965 build",
        )
    roster = targets(c["build"])
    require(
        (roster["client"], roster["build"]) == (source["client"], source["build"]),
        "The game changed while reading the target catalogue.",
    )
    if c["download"]:
        fetch(c["matches"], c["build"], c["budget_gib"])
    mids = sorted(
        set(c["matches"]) | set(ingest(c["files"], c["build"], c["budget_gib"]))
    )
    require(
        set(c["validation"] + c["test"]) <= set(mids)
        and set(c["plans"]) | set(c["views"]) <= set(map(str, mids)),
        "Extra match in config",
    )
    library = {r["match_id"]: r for r in local()}
    records = {}
    for mid in mids:
        require(
            mid in library, f"Missing replay {mid}. Fetch it or set download to true."
        )
        r = library[mid]
        require(
            r["client"] == source["client"],
            f"Match {mid} needs client {r['client']}, got {source['client']}",
        )
        require(
            sha(LIB / str(mid) / f"{mid}.dem") == r["sha256"], f"Replay {mid} changed"
        )
        records[mid] = r["sha256"]
    return source, records


def plan_for(mid, c, source, digest):
    if str(mid) in c["plans"]:
        folder = Path(c["plans"][str(mid)]).resolve()
    else:
        folder = (
            STORE
            / "plans"
            / str(source["build"])
            / f"{mid}-{c['encounters']}-{digest[:12]}"
        )
        stride = c["study_stride"]
        extra = []
        if stride > 1:
            folder = folder.with_name(folder.name + f"-stride{stride}")
            extra = ["--study-part", f"1/{stride}"]
        folder.parent.mkdir(parents=True, exist_ok=True)
        if not folder.exists():
            print("Planning", mid, flush=True)
            native(
                "offline-plan",
                mid,
                folder,
                "--encounters",
                c["encounters"],
                *extra,
                build=c["build"],
                quiet=True,
            )
    q = read(folder / "queue.json")
    require(
        q["source"] == source and q["demo"] == digest and q["match_id"] == mid,
        "Plan belongs to a different replay or build",
    )
    return folder, choose(
        read(folder / "views.json"), c, mid, [r["study_view"] for r in q["rows"]]
    )


def batches(c, source, records, work):
    if not c.get("fight_views", True):
        return
    extras = [k for k in measured(c) if k in EXTRA_CLASSES]
    for mid, digest in records.items():
        plan, ids = plan_for(mid, c, source, digest)
        planned = read(plan / "views.json")
        camera_file = work / f"cameras-{mid}.json"
        if camera_file.exists():
            prior = read(camera_file)
            require(
                prior["plan"] == sha(plan / "views.json")
                and prior["queue"] == sha(plan / "queue.json")
                and prior.get("render_classes") == c.get("render_classes"),
                "Camera plan changed",
            )
            ids = prior["ids"]
        else:
            if c["share_scene"] and len(ids) > 32:
                ids = sorted(ids, key=lambda i: planned[i]["tick"])
            save(
                camera_file,
                {
                    "ids": ids,
                    "plan": sha(plan / "views.json"),
                    "queue": sha(plan / "queue.json"),
                    **(
                        {"render_classes": c["render_classes"]}
                        if c.get("render_classes")
                        else {}
                    ),
                },
            )
        print(f"Match {mid} · {len(ids)} cameras", flush=True)
        for part, views in enumerate(chunks(ids)):
            require(
                shutil.disk_usage(work).free
                > (c["reserve_gib"] * 2**30 + len(views) * 32 * 2**20),
                "Free space below reserve. Resume after freeing space.",
            )
            folder = work / f"{mid}-{part:05}"
            args = [
                "--plan",
                plan,
                "--views",
                ",".join(map(str, views)),
                "--no-spectator-glow",
                *render_args(c),
            ]
            if extras:
                args.extend(["--extra-targets", ",".join(extras)])
            if c["share_scene"] and len({planned[i]["tick"] for i in views}) < len(
                views
            ):
                args.append("--share-scene")
            if (folder / "batch.json").exists():
                client = read(folder / "batch.json")["client"]
                check_render(client, c)
                require(
                    client["views"] == views
                    and client.get("extra_targets", []) == extras,
                    "Changed view order or objective selection",
                )
                args = ["--resume"]
            elif folder.exists() and any(folder.iterdir()):
                folder.rename(work / f"incomplete-{mid}-{time.time_ns()}")
            print(f"Checking {mid}, batch {part + 1}, views {views}", flush=True)
            with lock(STORE / "render"):
                native("client-batch", folder, *args, build=c["build"], quiet=True)
            doc = read(folder / "summary.json")
            check_render(read(folder / "batch.json")["client"], c)
            require(
                read(folder / "batch.json")["client"].get("extra_targets", []) == extras
                and doc["matches"] == [mid]
                and doc["source"] == source
                and [v["view"] for v in doc["views"]] == views,
                "Incomplete batch",
            )
            yield folder, doc["views"]
            if (work.parent / "pause.request").is_file():
                raise RuntimeError(
                    "Paused at a batch boundary. Resume with the same job."
                )


def split_for(c, mid):
    return "val" if mid in c["validation"] else "test" if mid in c["test"] else "train"


def write_yaml(out, counts, names):
    yaml = [
        f"{k}: images/{k}" if counts[k] else f"{k}: null"
        for k in ("train", "val", "test")
    ]
    yaml += ["names:"] + [f"  {v}: {k}" for k, v in names.items()]
    (out / "data.yaml").write_text("\n".join(yaml) + "\n", encoding="utf-8")


def export(c, source, records, streams, out):
    classes = measured(c)
    names = {k: i for i, k in enumerate(classes)}
    size = c["size"]
    seen = set()
    counts = Counter()
    reasons = Counter()
    totals = Counter()
    save(out / "classes.json", classes)
    with (
        (out / "audit.jsonl").open("w", encoding="utf-8") as audit,
        (out / "held.jsonl").open("w", encoding="utf-8") as holds,
    ):
        for folder, rows in streams:
            for row in rows:
                mid = row["match"]
                split = split_for(c, mid)
                item, why = sample(folder, row, source, records[mid], size)
                if item:
                    s, image, digest, mask = item
                    if c.get("render_classes"):
                        require(
                            all(o["class"] in names for o in s["objects"]),
                            "Renderer returned a deselected measured actor",
                        )
                    objects = [o for o in s["objects"] if o["class"] in names]
                    key = (tuple(s["camera"]), mask)
                    if not objects:
                        why = "No selected class"
                    elif key in seen or digest in seen:
                        why = "Repeated frame or mask"
                if why:
                    reasons[why] += 1
                    print(
                        json.dumps(
                            {
                                "match": mid,
                                "tick": row["tick"],
                                "view": row["view"],
                                "reason": why,
                            }
                        ),
                        file=holds,
                    )
                    continue
                seen.update([key, digest])
                stem = f"m{mid}-t{s['tick']}-v{row['view']}"
                target = out / "images" / split / (stem + ".png")
                labels = out / "labels" / split / (stem + ".txt")
                for path in (target, labels):
                    path.parent.mkdir(parents=True, exist_ok=True)
                    require(not path.exists(), "Duplicate frame name")
                shutil.copyfile(image, target)
                require(sha(target) == digest, "Image copy failed")
                lines = [label(names[o["class"]], o["bbox"], size) for o in objects]
                labels.write_bytes(("\n".join(lines) + "\n").encode())
                counts[split] += 1
                totals.update(o["class"] for o in objects)
                print(
                    json.dumps(
                        {
                            "id": stem,
                            "match": mid,
                            "split": split,
                            "tick": s["tick"],
                            "view": row["view"],
                            "camera": s["camera"],
                            "objects": objects,
                            "recording": records[mid],
                            "image": digest,
                            "mask": mask,
                            "labels": sha(labels),
                            "review": row["sha256"],
                            "patches": s["color_patches"],
                        }
                    ),
                    file=audit,
                )
            print(
                f"Exported {sum(counts.values())} images, held or skipped {sum(reasons.values())}",
                flush=True,
            )
    write_yaml(out, counts, names)
    report = {
        "source": source,
        "mode": "automatic_free_camera",
        "size": size,
        "images": dict(counts),
        "boxes": dict(totals),
        "skipped": dict(reasons),
        "reviewed_by_person": False,
    }
    save(out / "report.json", report)
    write_map(out)
    return report


class ReviewIndex:
    """Keep row summaries and offsets in memory. Read full object lists on demand."""

    def __init__(self, dataset):
        self.path = dataset / "audit.jsonl"
        self.entries = []

    def add(self, row, offset, raw):
        title = (
            f"  #{row['view']}  ·  {row['match']}  ·  {row['tick']}  ·  {row['split']}"
        )
        self.entries.append((title, offset, hashlib.sha256(raw).digest()))

    def __len__(self):
        return len(self.entries)

    def __getitem__(self, index):
        _, offset, digest = self.entries[index]
        with self.path.open("rb") as stream:
            stream.seek(offset)
            raw = stream.readline()
        require(
            hashlib.sha256(raw).digest() == digest,
            "Review changed. Open the dataset again.",
        )
        return json.loads(raw)


def verify_event(job, out, row, path, recordings):
    config = check(read(job / "job.json"))
    work = job / "work"
    inputs = read(work / "inputs.json")
    mid, key = row["match"], row["class"]
    digest = inputs["recordings"][str(mid)]
    demo = LIB / str(mid) / f"{mid}.dem"
    if mid not in recordings and demo.is_file():
        recordings[mid] = sha(demo)
    require(recordings.get(mid, digest) == digest, "Local replay changed")
    selected_keys = read(out / "review-classes.json")
    receipt = read(path.with_suffix(".json"))
    request = receipt["requested"]
    view = int(row["id"].rsplit("-", 1)[-1])
    batch = work / f"{mid}-{key}"
    plan = read(batch / "event-plan.json")
    check_render(plan, inputs)
    folder = batch / f"view-{view:06}"
    result = read(folder / "result.json")
    capture = folder / "capture"
    frame = read(capture / "frame.json")
    source = frame["source"]
    tick, engine = request["tick"], request["engine"]
    if receipt.get("measurement") is not None:
        require(
            inputs.get("render_classes") == selected_keys
            and plan["options"]["kind"] == EVENTS[key]
            and source["version"] == 6965
            and source["build"] == 27678042,
            "Missing measurement selection",
        )
        measurement(folder, key)
    require(
        selected_keys == review_keys(config) == read(work / "review-targets.json")
        and key in selected_keys
        and row["id"] == f"m{mid}-{key}-{view}"
        and row["split"] == split_for(config, mid)
        and config["start"] <= tick < config["stop"]
        and request["identity"]
        == {
            "soul_ready": "orb_window",
            "deadhead": "deadhead",
            "soul_closed": "orb_closed",
        }[key]
        and plan["options"].get("before", False) is (key == "soul_closed")
        and plan["source"] == inputs["source"]
        and plan["demo"] == receipt["demo_sha256"] == digest
        and plan["match_id"] == receipt["match_id"] == result["match"] == mid
        and plan["rows"][view] == request
        and result["receipt"] == receipt
        and result["class"] == key
        and result["view"] == view
        and (
            result["status"] == "proposal"
            or (
                result["status"] == "measured"
                and receipt.get("measurement") is not None
            )
        )
        and receipt["evidence"]["kind"] == "proposal"
        and receipt["evidence"]["queue"]
        == result["queue"]
        == sha(batch / "event-plan.json")
        and receipt["evidence"]["capture"] == sha(capture / "frame.json")
        and receipt["png_hash"]
        == row["image"]
        == frame["png_sha256"]
        == sha(capture / "frame.png")
        and source["match"] == mid
        and source["view"] == view
        and source["original"] == source["recording"] == digest
        and source["version"] == inputs["source"]["client"]
        and source["build"] == inputs["source"]["build"]
        and source["tick"]
        == frame["frame"]["tick"]
        == result["tick"]
        == receipt["reported_demo_tick"]
        == tick
        and source["engine_tick"]
        == frame["frame"]["engine_tick"]
        == receipt["reported_engine_tick"]
        == engine
        and all(
            (s["entity"], s["serial"]) == (request["target"], request["serial"])
            for s in (source["unit"], frame["frame"]["subjects"][1])
        )
        and all(
            row.get(k) == v
            or (
                "render_classes" not in inputs
                and "event_schema" not in read(out / "report.json")
                and set(row).isdisjoint(
                    {"view", "recording", "tick", "engine", "target", "serial"}
                )
            )
            for k, v in dict(
                view=view,
                recording=digest,
                tick=tick,
                engine=engine,
                target=request["target"],
                serial=request["serial"],
            ).items()
        ),
        "Event does not match the original recording, plan, capture or selection",
    )


def current(root):
    pointer = root / "active.json"
    if pointer.exists():
        revision = read(pointer)["revision"]
        require(
            len(revision) == 64 and all(c in "0123456789abcdef" for c in revision),
            "Invalid dataset pointer",
        )
        active = root / "revisions" / revision
        require(sha(active / "id-map.json") == revision, "Dataset revision changed")
        return active
    if (root / "for-review/review-classes.json").is_file():
        return root / "for-review"
    return root / "dataset" if (root / "dataset/classes.json").exists() else root


def write_map(out):
    save(
        out / "id-map.json",
        {
            "version": 1,
            "keys": read(out / "classes.json"),
            "audit": sha(out / "audit.jsonl"),
            "review_required": False,
        },
    )


def verify(out, index=None, *, job_root=None):
    out = current(out)
    classes = read(out / "classes.json")
    permanent = (out / "id-map.json").is_file()
    report = read(out / "report.json")
    if permanent:
        binding = read(out / "id-map.json")
        require(
            binding
            == {
                "version": 1,
                "keys": classes,
                "audit": sha(out / "audit.jsonl"),
                "review_required": report.get("review_required", False),
            }
            and len(set(classes)) == len(classes)
            and set(classes) <= set(ENTITIES),
            "Dataset map or audit changed",
        )
    else:
        require(not (out / "revision.json").exists(), "Lost permanent map")
    require(
        (not classes and (out / "review-classes.json").exists())
        or (classes and permanent)
        or classes == selected(classes),
        "Incorrect class order",
    )
    mids = {}
    ids = set()
    counts = Counter()
    boxes = Counter()
    expected = [
        f"{k}: images/{k}" if report["images"].get(k) else f"{k}: null"
        for k in ("train", "val", "test")
    ]
    expected += ["names:"] + [f"  {v}: {k}" for v, k in enumerate(classes)]
    require(
        (out / "data.yaml").read_text().splitlines() == expected,
        "Incorrect class mapping or split",
    )
    offset = 0
    with (out / "audit.jsonl").open("rb") as audit:
        for line in audit:
            r = json.loads(line)
            stem, split = r["id"], r["split"]
            require(
                all(type(r[k]) is int and r[k] >= 0 for k in ("match", "tick", "view"))
                and stem == f"m{r['match']}-t{r['tick']}-v{r['view']}"
                and stem not in ids
                and split in ("train", "val", "test")
                and mids.setdefault(r["match"], split) == split,
                "Repeated frame or match across splits",
            )
            ids.add(stem)
            img = out / "images" / split / (stem + ".png")
            txt = out / "labels" / split / (stem + ".txt")
            require(
                sha(img) == r["image"] and sha(txt) == r["labels"],
                f"Changed pair {stem}",
            )
            expected = [
                label(classes.index(o["class"]), o["bbox"], report["size"])
                for o in r["objects"]
            ]
            require(
                expected and txt.read_text().splitlines() == expected,
                "Incorrect bounding boxes",
            )
            counts[split] += 1
            boxes.update(o["class"] for o in r["objects"])
            if index is not None:
                index.add(r, offset, line)
            offset += len(line)
    events_dir = out / "events"
    present = (out / "events.json").exists()
    require(
        present == ("proposals" in report)
        and (
            present
            or (
                not events_dir.exists()
                and "event_holds" not in report
                and "event_schema" not in report
            )
        ),
        "Event inventory changed",
    )
    if present:
        recordings = {}
        rows = read(out / "events.json")
        require(
            isinstance(rows, list)
            and type(report["proposals"]) is int
            and len(rows) == report["proposals"],
            "Missing proposals",
        )
        files = list(events_dir.rglob("*"))
        require(
            not events_dir.is_symlink()
            and all(
                not f.is_symlink()
                and (
                    f.is_file()
                    or (f.parent == events_dir and f.name in ("train", "val", "test"))
                )
                for f in files
            )
            and sum(f.is_file() for f in files) == 2 * len(rows),
            "Untracked event file",
        )
        for row in rows:
            split, mid, key = row["split"], row["match"], row["class"]
            require(
                split in ("train", "val", "test")
                and mids.setdefault(mid, split) == split
                and key in EVENTS
                and row["id"].isascii()
                and row["id"].replace("-", "").replace("_", "").isalnum()
                and row["id"] not in ids,
                "Invalid proposal or mixed split",
            )
            path = out / "events" / split / (row["id"] + ".png")
            require(
                sha(path) == row["image"]
                and sha(path.with_suffix(".json")) == row["receipt"],
                "Changed event pair",
            )
            verify_event(job_root or out.parent, out, row, path, recordings)
            ids.add(row["id"])
    for kind in ("labels", "images"):
        require(
            sum(p.is_file() for p in (out / kind).rglob("*")) == sum(counts.values()),
            "Untracked dataset file",
        )
    require(
        dict(counts) == report["images"] and dict(boxes) == report["boxes"],
        "Incorrect counts",
    )
    return report


def generate(config, root):
    started = time.perf_counter()
    job = check(config)
    review = needs_review(job)
    c = capture_config(job)
    root = Path(root).resolve()
    work = root / "work"
    dest = root / ("for-review" if review else "dataset")
    if (root / "job.json").exists() and (root / "dataset/classes.json").exists():
        prior = check(read(root / "job.json"))
        if prior["classes"] != job["classes"] or (root / "active.json").exists():
            require(
                (prior | {"classes": job["classes"]}) == job,
                "Only class selection can change in an existing job",
            )
            with tempfile.TemporaryDirectory() as tmp:
                profile = Path(tmp) / "profile.json"
                save(profile, job)
                code = subprocess.run(
                    [EDITOR, "studio", "expand", profile, root]
                ).returncode
                require(code == 0, "Expansion failed. Original dataset preserved.")
            return verify(current(root))
    with lock(root):
        if (root / "job.json").exists():
            require(
                check(read(root / "job.json")) == job,
                "Options changed. Choose a new output folder.",
            )
        else:
            require(not work.exists() and not dest.exists(), "Choose a new folder")
            save(root / "job.json", job)
        legacy = (
            review
            and (work / "inputs.json").exists()
            and not (work / "review-targets.json").exists()
        )
        selection = work / "render-classes.json"
        stamp = work / "inputs.json"
        old = stamp.exists() and "render_classes" not in read(stamp)
        if old:
            require(not selection.exists(), "Legacy renderer selection changed")
            c.pop("render_classes", None)
            if not c["classes"]:
                c["classes"] = ["*"]
        elif selection.exists() or stamp.exists():
            require(
                selection.is_file() and read(selection) == resolved(job),
                "Changed renderer selection",
            )
        else:
            save(selection, resolved(job))
        if legacy:
            c = job | {"classes": ["all"]}
        if dest.exists():
            if review:
                require(
                    read(dest / "review-classes.json")
                    == (requested(job["classes"]) if legacy else review_keys(job)),
                    "Review selection changed",
                )
            report = verify(dest)
            check_render(report, c)
            require(
                report["size"] == c["size"]
                and read(dest / "classes.json") == measured(c),
                "This export belongs to a different profile",
            )
            return report
        work.mkdir(exist_ok=True)
        if review and not legacy:
            save(work / "review-targets.json", review_keys(job))
        (root / "pause.request").unlink(missing_ok=True)
        if c["build"] != "installed":
            from library import verify_build

            verify_build(c["build"])
        source, records = resolve(c)
        identity = {
            "source": source,
            "recordings": {str(k): v for k, v in records.items()},
            **({"render_classes": resolved(job)} if not old else {}),
        }
        stamp = work / "inputs.json"
        if stamp.exists():
            require(read(stamp) == identity, "Game or replays changed")
        else:
            save(stamp, identity)
        with tempfile.TemporaryDirectory(dir=root) as tmp:
            stage = Path(tmp) / "dataset"
            stage.mkdir()
            event_holds = []
            proposals = (
                stage_events(c, source, records, work, stage, event_holds)
                if c.get("events")
                else 0
            )
            report = export(
                c, source, records, batches(c, source, records, work), stage
            )
            if not old:
                report["render_classes"] = resolved(job)
                save(stage / "report.json", report)
            if c.get("events"):
                with (stage / "held.jsonl").open("a", encoding="utf-8") as log:
                    for hold in event_holds:
                        print(json.dumps(hold), file=log)
                report["event_holds"] = len(event_holds)
                report["event_schema"] = 2
                report["proposals"] = proposals
                save(stage / "report.json", report)
            require(doctor(c["build"])[1] == source, "Game updated during export")
            if review:
                save(
                    stage / "review-classes.json",
                    requested(job["classes"]) if legacy else review_keys(job),
                )
            verify(stage, job_root=root)
            if not report["images"] and not report.get("proposals"):
                save(root / "no-frames.json", report)
                atomic(root / "held.jsonl", (stage / "held.jsonl").read_bytes())
                if c.get("events"):
                    raise ValueError(
                        f"No eligible captures. Inspect {work} for event plans, bullet evidence and held views."
                    )
                raise ValueError(f"No training images. See {root / 'held.jsonl'}")
            stage.rename(dest)
        print(
            f"Completed in {time.perf_counter() - started:.1f} s including native capture and verification."
        )
        return report


def refilter(root, output, names):
    root, output = current(Path(root).resolve()), Path(output).resolve()
    require(
        not output.exists() and not output.is_relative_to(root),
        "Select a new output outside the original dataset",
    )
    if (root / "review-classes.json").exists():
        discarded = [
            key for key in read(root / "review-classes.json") if key not in SELECTABLE
        ]
        raise ValueError(
            "Filtering would discard review classes "
            + ", ".join(discarded)
            + ". Open the job in Annotate and export confirmed frames."
        )
    require(
        not (root / "events.json").exists(),
        "Unresolved event manifest. Open in Annotate.",
    )
    report = verify(root)
    require(not report.get("review_required"), "Review legacy images before filtering")
    available = read(root / "classes.json")
    classes = selected(names)
    require(set(classes) <= set(available), "This dataset lacks the requested classes")
    indices = {k: i for i, k in enumerate(classes)}
    output.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=output.parent) as tmp:
        stage = Path(tmp) / "filtered"
        stage.mkdir()
        counts = Counter()
        totals = Counter()
        ignored = 0
        with (
            (root / "audit.jsonl").open(encoding="utf-8") as rows,
            (stage / "audit.jsonl").open("w", encoding="utf-8") as audit,
        ):
            for line in rows:
                row = json.loads(line)
                stem, split = row["id"], row["split"]
                objects = [o for o in row["objects"] if o["class"] in indices]
                if not objects:
                    ignored += 1
                    continue
                image = Path("images") / split / (stem + ".png")
                dest = stage / "labels" / split / (stem + ".txt")
                (stage / image).parent.mkdir(parents=True, exist_ok=True)
                dest.parent.mkdir(parents=True, exist_ok=True)
                shutil.copyfile(root / image, stage / image)
                dest.write_bytes(
                    "".join(
                        label(indices[o["class"]], o["bbox"], report["size"]) + "\n"
                        for o in objects
                    ).encode()
                )
                row.update(objects=objects, labels=sha(dest))
                print(json.dumps(row), file=audit)
                totals.update(o["class"] for o in objects)
                counts[split] += 1
        require(counts, "No images contain the requested classes")
        save(stage / "classes.json", classes)
        write_yaml(stage, counts, indices)
        report.update(
            images=dict(counts),
            boxes=dict(totals),
            filtered_out=ignored,
            parent=sha(root / "audit.jsonl"),
        )
        save(stage / "report.json", report)
        write_map(stage)
        shutil.copyfile(root / "held.jsonl", stage / "held.jsonl")
        verify(stage)
        stage.rename(output)
        return report
