#!/usr/bin/env python3
"""Exercise the compiled Studio with a synthetic offline renderer on Linux."""

import hashlib
import json
import os
from pathlib import Path
import shutil
import struct
import subprocess
import sys
import tempfile
import zlib


def sha(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def save(path, data):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(data))


def read(path):
    return json.loads(path.read_bytes())


def png(path, mid, width, height, rgba=False, pad=0):
    scanline = b"\0" + bytes([mid, 50, 80] + ([255] if rgba else [])) * width
    border = (b"\0" + bytes([114, 114, 114]) * width) * pad
    pixels = border + scanline * (height - 2 * pad) + border
    write_png(path, width, height, 8, 6 if rgba else 2, pixels)


def write_png(path, width, height, depth, color, rows):
    def chunk(tag, data):
        return (
            struct.pack(">I", len(data))
            + tag
            + data
            + struct.pack(">I", zlib.crc32(tag + data))
        )

    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(
        b"\x89PNG\r\n\x1a\n"
        + chunk(
            b"IHDR",
            struct.pack(">IIBBBBB", width, height, depth, color, 0, 0, 0),
        )
        + chunk(b"IDAT", zlib.compress(rows))
        + chunk(b"IEND", b"")
    )


def actor_evidence(capture, review, objects):
    width, height = 1280, 720
    mask = bytearray((width * 2 + 1) * height)
    slots = list(range(1, len(objects) + 1))
    actors = []
    patches = {}
    for slot, obj in zip(slots, objects):
        entity = obj["id"]
        actors.append(dict(entity=entity, drawable=True))
        left, top, right, bottom = obj["bbox"]
        patches[slot] = []
        for y in range(top, bottom):
            i = y * (2 * width + 1) + 1 + left * 2
            mask[i : i + (right-left)*2] = struct.pack(">H", entity) * (right-left)
            patches[slot].append(((y * width + left) * 4, right-left))
    write_png(review / "ids.png", width, height, 16, 0, mask)

    def planes(selected):
        pixels = bytearray(width * height * 4)
        for slot in selected:
            for i, count in patches[slot]:
                pixels[i : i + 4*count] = bytes([5, 0, 0, 0]) * count
        return pixels

    groups = [[], slots]
    for bit in range(len(slots).bit_length()):
        groups.append([k for k in slots if k & (1 << bit)])
        groups.append([k for k in slots if not k & (1 << bit)])
    groups.extend([slots, []])
    depth = capture / "depth"
    depth.mkdir(exist_ok=True)
    passes = []
    for i, group in enumerate(groups):
        raw = planes(set(slots) - set(group))
        delta = planes(group) if i else raw
        path = depth / f"{i}.z"
        path.write_bytes(zlib.compress(delta, 1))
        passes.append(dict(step=72 + 8*i, removed=group, z_sha256=sha(path),
                           d24s8_sha256=hashlib.sha256(raw).hexdigest()))
    proof = capture / "visibility.json"
    save(proof, read(proof) | dict(schema=8, actors=actors, passes=passes))
    frame = capture / "frame.json"
    save(frame, read(frame) | dict(visibility_sha256=sha(proof),
                                   endpoint_checks=4 + 2 * (passes[-1]["step"]+1)))


def measure_event(capture, receipt, mid, identity, render):
    # Real zlib D24S8 pass streams. A single actor owns a 32 x 40 region.
    width, height = 1280, 720
    area = width * height * 4
    blank = bytes(area)
    base = bytearray(blank)
    for y in range(340, 380):
        i = (y * width + 624) * 4
        base[i : i + 128] = bytes([5, 0, 0, 0]) * 32
    depth = capture / "depth"
    depth.mkdir(exist_ok=True)
    passes = []
    for i, removed in enumerate([[], [1], [1], [], [1], []]):
        raw = blank if removed else base
        delta = base if i == 0 or removed else blank
        path = depth / f"{i}.z"
        path.write_bytes(zlib.compress(delta, 1))
        passes.append(
            dict(
                step=72 + 8 * i,
                removed=removed,
                z_sha256=sha(path),
                d24s8_sha256=hashlib.sha256(raw).hexdigest(),
            )
        )
    display = {
        "citadel_player_glow_disabled": True,
        "citadel_trooper_glow_disabled": True,
    }
    save(
        capture / "visibility.json",
        dict(
            schema=8,
            display=display,
            selection=dict(classes=render, excluded=[]),
            actors=[
                dict(
                    entity=12,
                    serial=7,
                    drawable=True,
                    kind="CNecro_HauntingSkullEntity"
                    if identity == "deadhead"
                    else "CItemXP",
                    team=2,
                    token=0,
                    origin=[4.0, 5.0, 6.0],
                    model="models/particle/blend/necro_skull.vmdl"
                    if identity == "deadhead"
                    else None,
                )
            ],
            passes=passes,
            color_patches=[],
        ),
    )
    digest = sha(capture / "visibility.json")
    frame = read(capture / "frame.json")
    pose = [1.0, 2.0, 3.0, 4.0, 5.0, 0.0]
    camera = pose + [106.0]
    subject = dict(
        entity=12,
        serial=7,
        identity=identity,
        scene_origin=[4.0, 5.0, 6.0],
        event_class="C_Necro_HauntingSkullEntity@@"
        if identity == "deadhead"
        else "C_ItemXP@@",
    )
    frame["source"].update(
        pose=pose,
        unit=dict(entity=12, serial=7, identity=identity, tick=2100, engine_tick=2300),
    )
    frame["frame"].update(
        subjects=[{}, subject],
        observer_mode=4,
        clocks=[2300] * 4,
        camera=camera,
        session_camera=camera,
    )
    pixels = bytes([mid, 50, 80, 255]) * width * height
    frame.update(
        width=width,
        height=height,
        rgba_sha256=hashlib.sha256(pixels).hexdigest(),
        visibility_sha256=digest,
        endpoint_checks=230,
    )
    save(capture / "frame.json", frame)
    receipt["runtime"] = subject
    receipt["evidence"]["capture"] = sha(capture / "frame.json")
    receipt["measurement"] = dict(
        entity=12,
        serial=7,
        bbox=[624, 340, 656, 380],
        pixels=1280,
        visibility_sha256=digest,
        visible_actors=1,
    )
    if mid == 30:
        receipt["measurement"]["serial"] = 8


def renderer():
    root = Path(__file__).parent
    source = {"client": 6965, "build": 27678042}
    op, *args = sys.argv[1:]

    def option(key):
        return args[args.index(key) + 1]

    if op == "doctor":
        if (root / "updated-client").exists():
            source = {"client": 6962, "build": 27671643}
        print("Game", root / "game/citadel")
        print(json.dumps(source))
        return
    if op == "roster":
        keys = read(root / "classes.json")
        print(json.dumps(source | {"order": keys, "names": dict(zip(keys, keys))}))
        return
    if op == "index":
        Path(args[1]).mkdir()
        return
    mid = int(
        option("--match-id")
        if op == "event-batch"
        else args[0]
        if op == "offline-plan"
        else Path(args[0]).name.split("-")[0]
    )
    digest = sha(root / f"library/{mid}/{mid}.dem")
    plan = {"source": source, "match_id": mid, "demo": digest}
    legacy = op == "client-batch" and "legacy-capture" in Path(args[0]).parts
    if legacy:
        assert "--render-classes" not in args and "--render-class-file" not in args
        render = read(root / "classes.json")
    elif op in ("event-batch", "client-batch") and "--resume" not in args:
        if "--render-class-file" in args:
            assert "--render-classes" not in args
            render = read(Path(option("--render-class-file")))
        else:
            render = option("--render-classes").split(",")
        assert isinstance(render, list) and render
        assert all(isinstance(key, str) and key for key in render)
        assert len(set(render)) == len(render) and not set(render) & {
            "*",
            "all",
            "everything",
        }
        with (root / "argv.jsonl").open("a") as log:
            print(json.dumps([op, render, "--plan-only" in args]), file=log)
    if op == "event-batch":
        plan["render_classes"] = render
        folder = Path(args[1])
        target = {
            "identity": "orb_window",
            "tick": 2100,
            "engine": 2300,
            "target": 12,
            "serial": 7,
            "mode": "fly",
            "center": [0.5, 0.5],
            "clear": 15,
            "mask": 0,
            "foreground": 0,
            "other_candidates": 0,
            "event": {
                "clock_seconds": 34,
                "launch": {
                    "entity": 12,
                    "serial": 7,
                    "launch": 4,
                    "start": 32,
                    "open": 33,
                    "close": 35,
                    "first_net": 2200,
                    "last_net": 2340,
                },
            },
        }
        key = (
            "deadhead"
            if option("--kind") == "deadhead"
            else ("soul_closed" if "--before" in args else "soul_ready")
        )
        measured = "measured-events" in folder.parts
        if key == "deadhead":
            target["identity"] = "deadhead"
            target["event"] = {
                "state": 2,
                "hp": 20,
                "lifetime": {
                    "entity": 12,
                    "serial": 7,
                    "launch": None,
                    "messages": [
                        {
                            "channel": "damage",
                            "in_stream": True,
                            "attacker_kind": "CCitadelPlayerPawn",
                            "damage_type": 1,
                            "team": 2,
                            "attacker_team": 3,
                            "skull_state": 2,
                            "health_lost": 8,
                            "server_net": 2300,
                            "callback_net": 2300,
                        }
                    ],
                },
            }
        if key == "soul_closed":
            target["identity"] = "orb_closed"
            target["event"]["clock_seconds"] = 32.5
        if measured:
            target.update(position=[1.0, 2.0, 3.0], angles=[4.0, 5.0])
        queue = folder / "event-plan.json"
        save(
            queue,
            plan
            | {
                "options": {"kind": option("--kind"), "before": "--before" in args},
                "rows": [target],
            },
        )
        if "--plan-only" in args:
            return
        view = folder / "view-000000"
        capture = view / "capture"
        png(capture / "frame.png", mid, 1280, 720, measured)
        unit = {"entity": 12, "serial": 7}
        clocks = {"tick": 2100, "engine_tick": 2300}
        save(
            capture / "frame.json",
            {
                "source": clocks
                | {
                    "match": mid,
                    "recording": digest,
                    "original": digest,
                    "view": 0,
                    "unit": unit,
                    "version": 6965,
                    "build": 27678042,
                },
                "frame": clocks | {"subjects": [{}, unit]},
                "png_sha256": sha(capture / "frame.png"),
            },
        )
        receipt = {
            "match_id": mid,
            "demo_sha256": digest,
            "requested": target,
            "reported_demo_tick": 2100,
            "reported_engine_tick": 2300,
            "dimensions": [1280, 720],
            "png_hash": sha(capture / "frame.png"),
            "view": "clean",
            "evidence": {
                "kind": "proposal",
                "queue": sha(queue),
                "capture": sha(capture / "frame.json"),
            },
        }
        if measured:
            measure_event(capture, receipt, mid, target["identity"], render)
        row = {
            "match": mid,
            "tick": 2100,
            "view": 0,
            "status": "proposal",
            "queue": sha(queue),
            "class": key,
            "receipt": receipt,
        }
        if "all-held" in folder.parts or ("part-held" in folder.parts and mid == 10):
            shutil.rmtree(capture)
            del row["receipt"]
            row.update(status="held", reason="Unknown NPC #3267 serial 13")
        save(view / "result.json", row)
        save(
            folder / "summary.json",
            {"matches": [mid], "source": source, "demo": digest, "views": [row]},
        )
        return
    if op == "offline-plan":
        folder = Path(args[1])
        save(folder / "queue.json", plan | {"rows": [{"study_view": 1}]})
        save(
            folder / "views.json",
            [
                {"class": "hero_1", "zone": 1, "tick": t, "rays": [1, 1]}
                for t in (2100, 2250)
            ],
        )
        return
    assert op == "client-batch"
    if (root / "interrupt").exists():
        sys.exit("renderer interrupted")
    batch = Path(args[0])
    if "--resume" in args:
        (batch / "resumed").touch()
        return
    assert option("--views") == "1,0"
    extra = option("--extra-targets").split(",") if "--extra-targets" in args else []
    assert set(extra).issubset(render)
    save(
        batch / "batch.json",
        {
            "producer_sha256": sha(Path(__file__)),
            "client": {
                "views": [1, 0],
                **({} if legacy else {"render_classes": render}),
                "extra_targets": extra,
            },
        },
    )
    rows = []
    for i, tick in ((1, 2250), (0, 2100)):
        folder = batch / str(mid) / f"view-{i:06}"
        review = folder / "review"
        capture = folder / "capture"
        png(capture / "frame.png", mid, 1280, 720)
        save(
            capture / "visibility.json",
            {
                **({} if legacy else {"selection": {"classes": render, "excluded": []}}),
                "color_patches": [],
                "display": {
                    "citadel_player_glow_disabled": True,
                    "citadel_trooper_glow_disabled": True,
                },
            },
        )
        identity = {"match": mid, "view": i, "tick": tick}
        stale = "stale-clock" in batch.parts and mid == 10 and i == 1
        camera = [mid, 0, 0, 0, 0, 0, 106]
        save(
            capture / "frame.json",
            {
                "source": identity
                | {"recording": digest, "build": 27678042, "version": 6965,
                   "pose": camera[:6], "engine_tick": tick + 200},
                "frame": {"camera": camera, "session_camera": camera, "observer_mode": 4,
                          "tick": tick, "engine_tick": tick + 200,
                          "clocks": [tick + 200] * 3 + [tick + (199 if stale else 200)]},
                "png_sha256": sha(capture / "frame.png"),
                "visibility_sha256": sha(capture / "visibility.json"),
            },
        )
        swapped = "wrong-training-image" in batch.parts and mid == 10 and i == 1
        png(review / "frame.640.png", 20 if swapped else mid, 640, 640, pad=140)
        objects = [
            {"id": n+1, "class": k, "pixels": 100, "bbox": [100 + 12*n, 80, 110 + 12*n, 90]}
            for n, k in enumerate(
                [
                    "hero_1",
                    "hero_6",
                    "hero_52",
                    "trooper_medic_sapphire",
                    "trooper_ranged_sapphire",
                ]
            )
            if k in render
        ]
        actor_evidence(capture, review, objects)
        if "incomplete-depth" in batch.parts and mid == 10 and i == 1:
            (capture / "depth/0.z").unlink()
        study = {
            "exclusions": [],
            "group": f"match-{mid}",
            "tick": tick,
            "camera": camera,
            "capture": {"sha256": sha(capture / "frame.json")},
            "image": sha(capture / "frame.png"),
            "practice": None,
            "recording": digest,
            "objects": objects,
            "ivy": [] if i else [[1, 2]],
            "source": [1280, 720],
            "color_patches": [],
        }
        save(
            review / "client.json",
            {
                "study": study,
                "mask": sha(review / "ids.png"),
                "views": ["", sha(review / "frame.640.png")],
            },
        )
        row = identity | {
            "sha256": sha(review / "client.json"),
            "capture_sha256": sha(capture / "frame.json"),
            "status": "awaiting_visual_review",
        }
        rows.append(row)
        save(folder / "result.json", row)
        if "unreadable-training-image" in batch.parts and mid == 10 and i == 1:
            (review / "frame.640.png").rename(review / "saved.png")
    save(batch / "summary.json", {"source": source, "matches": [mid], "views": rows})


def check_retained(run, job):
    view = job / "work/10-00000/10/view-000001"
    depth = view / "capture/depth/0.z"
    evidence = view / "capture/visibility.json"
    frame = view / "capture/frame.json"
    review = view / "review/client.json"
    root = job / "dataset"
    audit = root / "audit.jsonl"
    mapping = root / "id-map.json"
    image = root / "images/train/m10-t2250-v1.png"
    other = root / "images/val/m20-t2250-v1.png"
    other_review = job / "work/20-00000/20/view-000001/review/client.json"
    output = job.parent / "invalid.zip"
    files = (depth, evidence, frame, review, image, other, other_review, audit, mapping)
    saved = {p: p.read_bytes() for p in files}
    for corruption in ("tick", "photo", "raw depth"):
        rows = list(map(json.loads, audit.read_bytes().splitlines()))
        row = next(r for r in rows if r["match"] == 10)
        capture = read(frame)
        doc = read(review)
        if corruption == "tick":
            capture["source"]["tick"] += 1
        elif corruption == "photo":
            image.write_bytes(saved[other])
            other.write_bytes(saved[image])
            doc["views"][1] = row["image"] = sha(image)
            donor = next(r for r in rows if r["match"] == 20)
            second = read(other_review)
            second["views"][1] = donor["image"] = sha(other)
            save(other_review, second)
            donor["review"] = sha(other_review)
        else:
            raw = zlib.decompress(depth.read_bytes())[:-1]
            depth.write_bytes(zlib.compress(raw, 1))
            proof = read(evidence)
            proof["passes"][0].update(
                z_sha256=sha(depth), d24s8_sha256=hashlib.sha256(raw).hexdigest()
            )
            save(evidence, proof)
            capture["visibility_sha256"] = sha(evidence)
        save(frame, capture)
        doc["study"]["capture"]["sha256"] = sha(frame)
        save(review, doc)
        row["review"] = sha(review)
        audit.write_text("".join(json.dumps(r) + "\n" for r in rows))
        save(mapping, read(mapping) | {"audit": sha(audit)})
        run("verify", job)
        run("platform", job, output, valid=False)
        assert not output.exists()
        for path, contents in saved.items():
            path.write_bytes(contents)
    rows = list(map(json.loads, audit.read_bytes().splitlines()))
    row = next(r for r in rows if r["match"] == 10)
    png(image, 199, 640, 640, pad=140)
    row["image"] = sha(image)
    for field in ("mask", "view", "review"):
        del row[field]
    audit.write_text("".join(json.dumps(r) + "\n" for r in rows))
    save(mapping, read(mapping) | {"audit": sha(audit)})
    for source in (job, root):
        run("platform", source, output, valid=False)
        assert not output.exists()
    for path in (image, audit, mapping):
        path.write_bytes(saved[path])
    run("platform", root, job.parent / "retained-restored.zip")
    for extra in (depth.with_name("untracked.z"), root / "labels/train/untracked.txt"):
        extra.write_bytes(b"untracked")
        run("platform", root, output, valid=False)
        extra.unlink()
    replacement = job.parent / "original.z"
    depth.rename(replacement)
    depth.symlink_to(replacement)
    run("platform", root, output, valid=False)
    depth.unlink()
    replacement.rename(depth)
    original = depth.stat()
    damaged = bytearray(saved[depth])
    damaged[-1] ^= 1
    depth.write_bytes(damaged)
    os.utime(depth, ns=(original.st_atime_ns, original.st_mtime_ns))
    run("platform", root, output, valid=False)
    depth.write_bytes(saved[depth])
    assert not output.exists()


def check():
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        native = root / "annotate"
        shutil.copy2(sys.argv[1], native)
        helper = root / "replaylab.exe"
        shutil.copy2(__file__, helper)
        helper.chmod(0o700)
        for legacy in (
            "replaylab-batch.exe",
            "replaylab-entities.exe",
            "replaylab-studio.exe",
        ):
            path = root / legacy
            path.write_text("#!/bin/sh\nexit 9\n")
            path.chmod(0o700)
        (root / "game/citadel").mkdir(parents=True)
        shutil.copyfile(Path(__file__).with_name("classes.json"), root / "classes.json")
        for mid in [10, 20, 30]:
            demo = root / f"library/{mid}/{mid}.dem"
            demo.parent.mkdir(parents=True)
            data = b"\x0a\x08PBDEMS2\0\x32\x15citadel_v6965/citadel"
            demo.write_bytes(
                b"PBDEMS2\0" + bytes(8) + bytes([1, 0, len(data)]) + data + bytes([mid])
            )
            save(
                demo.parent / "verified.json",
                {
                    "match_id": mid,
                    "sha256": sha(demo),
                    "bytes": demo.stat().st_size,
                    "client": 6965,
                },
            )

        cache = root / "local-cache"
        cache.mkdir()

        def run(*args, valid=True):
            result = subprocess.run(
                [native, "studio", *args],
                env=dict(os.environ, REPLAYLAB_HOME=tmp, XDG_CACHE_HOME=str(cache)),
                capture_output=True,
                text=True,
            )
            if (result.returncode == 0) != valid:
                raise RuntimeError(f"{args} {result.stdout} {result.stderr}")

            return result.stdout

        profile = root / "profile.json"
        job = {
            "classes": ["hero_52", "hero_1"],
            "matches": [10, 20, 30],
            "validation": [20],
            "test": [30],
            "reserve_gib": 1,
        }
        save(profile, job)
        run("download", "10", "20")
        run("collect", "0", valid=False)
        run("browse", "--limit", "0", valid=False)
        run("plan", profile)
        dest = root / "job"
        run("run", profile, dest)
        import dataset

        output = dest / "dataset"
        report = dataset.verify(output)
        assert report["images"] == {"train": 1, "val": 1, "test": 1} and report[
            "skipped"
        ] == {"Ivy form needs visual review": 3}
        assert report["boxes"] == {"hero_1": 3, "hero_52": 3}
        original = output / "images/train/m10-t2250-v1.png"
        assert (
            original.read_bytes()
            != (output / "previews/train-m10-t2250-v1.png").read_bytes()
        )
        run("platform", dest, root / "train.zip")
        check_retained(run, dest)
        run("verify", dest, "--masks")
        incomplete = root / "incomplete-depth"
        run("run", profile, incomplete, valid=False)
        assert not (incomplete / "dataset").exists()
        proof = dest / "work/10-00000/10/view-000001/capture/depth/0.z"
        original_proof = proof.read_bytes()
        proof.write_bytes(b"interrupted")
        run("verify", dest, "--masks", valid=False)
        run("run", profile, dest, valid=False)
        run("platform", dest, root / "job.zip", valid=False)
        run("platform", output, root / "direct.zip", valid=False)
        run("filter", output, root / "partial", "hero_52", valid=False)
        for candidate in ("job.zip", "direct.zip", "partial"):
            assert not (root / candidate).exists()
        proof.write_bytes(original_proof)
        run("run", profile, dest)
        run("platform", output, root / "direct.zip")
        active = root / "active"
        shutil.copytree(dest, active)
        expanded_profile = root / "expanded.json"
        save(expanded_profile, job | {"classes": job["classes"] + ["hero_6"]})
        run("expand", expanded_profile, active)
        revision = dataset.current(active)
        for name in ("classes.json", "id-map.json", "revision.json"):
            (revision / name).rename(root / "removed")
            run("run", profile, active, valid=False)
            (root / "removed").rename(revision / name)
        retained = active / proof.relative_to(dest)
        retained.unlink()
        run("run", expanded_profile, active, valid=False)
        run("expand", profile, active, valid=False)
        retained.write_bytes(b"interrupted")
        run("run", profile, active, valid=False)
        larger_profile = root / "larger.json"
        save(larger_profile, job | {"classes": ["all"]})
        run("expand", larger_profile, active, valid=False)
        assert dataset.current(active) == revision
        assert list((active / "revisions").iterdir()) == [revision]
        assert read(active / "active-classes.json") == read(expanded_profile)["classes"]
        (active / "active.json").unlink()
        run("expand", expanded_profile, active, valid=False)
        assert not (active / "active.json").exists()
        retained.write_bytes(original_proof)
        run("run", expanded_profile, active)
        assert dataset.current(active) == revision
        run("platform", revision, root / "restored.zip")

        legacy = root / "legacy-capture"
        save(legacy / "job.json", read(dest / "job.json"))
        inputs = read(dest / "work/inputs.json")
        del inputs["render_classes"]
        save(legacy / "work/inputs.json", inputs)
        (root / "replaylab-studio.exe").rename(root / "disabled")
        run("run", profile, legacy)
        (root / "disabled").rename(root / "replaylab-studio.exe")
        seed = legacy / "dataset"
        (seed / "id-map.json").unlink()
        run("verify", legacy, "--masks")
        incomplete = root / "lost-label"
        shutil.copytree(legacy, incomplete)
        source = incomplete / "dataset"
        audit = source / "audit.jsonl"
        rows = [json.loads(line) for line in audit.read_text().splitlines()]
        row = rows[0]
        labels = source / "labels" / row["split"] / (row["id"] + ".txt")
        labels.write_text(labels.read_text().splitlines(keepends=True)[0])
        row["labels"] = sha(labels)
        dropped = row["objects"].pop()
        audit.write_text("".join(json.dumps(r) + "\n" for r in rows))
        counts = read(source / "report.json")
        counts["boxes"][dropped["class"]] -= 1
        save(source / "report.json", counts)
        run("verify", incomplete)
        run("expand", expanded_profile, incomplete, valid=False)
        assert not (incomplete / "active.json").exists()
        assert not (incomplete / "active-classes.json").exists()

        run("expand", expanded_profile, legacy)
        revision = dataset.current(legacy)
        assert read(revision / "classes.json") == ["hero_1", "hero_52", "hero_6"]
        assert (revision / "audit.jsonl").read_bytes() == (seed / "audit.jsonl").read_bytes()
        run("run", expanded_profile, legacy)
        checked = json.loads(run("verify", legacy, "--masks"))
        assert checked["review_required"] and checked["masks"]["boxes"] == 6
        assert checked["masks"]["depth_frames"] == 3
        capture = (legacy / proof.relative_to(dest)).parent.parent
        capture.rename(root / "removed-capture")
        run("run", expanded_profile, legacy, valid=False)
        run("verify", legacy, "--masks", valid=False)
        (root / "removed-capture").rename(capture)
        run("run", larger_profile, legacy)
        revision = dataset.current(legacy)
        assert read(revision / "classes.json")[:3] == ["hero_1", "hero_52", "hero_6"]
        assert dataset.verify(legacy)["review_required"]
        run("platform", legacy, root / "held.zip", valid=False)
        run("filter", revision, root / "held-subset", "hero_1", valid=False)
        assert not (root / "held.zip").exists() and not (root / "held-subset").exists()

        mixed = root / "wrong-training-image"
        run("run", profile, mixed)
        filtered = mixed / "dataset"
        assert not (filtered / "images/train/m10-t2250-v1.png").exists()
        assert not (filtered / "labels/train/m10-t2250-v1.txt").exists()
        assert (filtered / "images/val/m20-t2250-v1.png").is_file()
        assert "Training pixels differ" in (filtered / "held.jsonl").read_text()
        retry = root / "unreadable-training-image"
        run("run", profile, retry, valid=False)
        assert not (retry / "dataset").exists()
        [saved] = (retry / "work").rglob("review/saved.png")
        saved.rename(saved.with_name("frame.640.png"))
        run("run", profile, retry)
        assert dataset.verify(retry / "dataset")["images"] == report["images"]
        run("verify", dest)
        run("filter", output, root / "subset", "hero_52")
        assert dataset.verify(root / "subset")["boxes"] == {"hero_52": 3}
        run("run", profile, root / "stale-clock")
        filtered = root / "stale-clock/dataset"
        bad = "m10-t2250-v1"
        assert not (filtered / f"images/train/{bad}.png").exists()
        assert not (filtered / f"labels/train/{bad}.txt").exists()
        assert (filtered / "images/val/m20-t2250-v1.png").is_file()
        held = [json.loads(line) for line in (filtered / "held.jsonl").read_text().splitlines()]
        assert any(row["match"] == 10 and row["view"] == 1
                   and "times disagree" in row["reason"] for row in held)
        recovery = root / "interrupted"
        save(profile, job | {"matches": [10], "validation": [], "test": []})
        (root / "interrupt").touch()
        resume = [
            "collect", profile, recovery, "--continuous",
            "--positives", "1", "--instances", "1",
        ]
        run(*resume, valid=False)
        checkpoint = recovery / "collection.json"
        assert read(checkpoint)["pending"] == {"10": "capture"}
        assert (recovery / "waves/10/job.json").is_file()
        (root / "interrupt").unlink()
        (root / "updated-client").touch()
        before = sha(checkpoint)
        run(*resume, valid=False)
        assert sha(checkpoint) == before
        (root / "updated-client").unlink()
        save(profile, read(profile) | {"budget_gib": 70, "reserve_gib": 2})
        run(*resume)
        assert read(checkpoint)["done"] == [10]
        assert read(recovery / "waves/10/job.json")["budget_gib"] == 70
        assert read(recovery / "waves/10/job.json")["reserve_gib"] == 2
        active = recovery / "active.json"
        published = (sha(checkpoint), sha(active))
        for _ in range(2):
            assert json.loads(run(*resume))["reason"] == "complete"
        frame = recovery / "waves/10/work/10-00000/10/view-000001/capture/frame.png"
        original_frame = frame.read_bytes()
        original_times = frame.stat()
        frame.unlink()
        run(*resume, valid=False)
        assert (sha(checkpoint), sha(active)) == published
        other_frame = dest / "work/20-00000/20/view-000001/capture/frame.png"
        frame.write_bytes(other_frame.read_bytes())
        os.utime(frame, ns=(original_times.st_atime_ns, original_times.st_mtime_ns))
        run(*resume, valid=False)
        assert (sha(checkpoint), sha(active)) == published
        frame.write_bytes(original_frame)
        assert json.loads(run(*resume))["reason"] == "complete"
        assert (sha(checkpoint), sha(active)) == published
        wrong = root / "library/22/22.dem"
        wrong.parent.mkdir()
        wrong.write_bytes((root / "library/20/20.dem").read_bytes().replace(b"6965", b"6962"))
        save(wrong.parent / "verified.json", {
            "match_id": 22, "client": 6962, "bytes": wrong.stat().st_size, "sha256": sha(wrong)
        })
        resume[-1] = "2"
        save(profile, read(profile) | {"matches": [10, 22]})
        run(*resume, valid=False)
        assert "wrong version" in read(checkpoint)["capture_error"]["message"]
        save(profile, read(profile) | {"matches": [10, 20]})
        run(*resume)
        assert read(checkpoint)["done"] == [10, 20]
        assert "22" not in read(checkpoint)["pending"]
        assert not json.loads(run("coverage", recovery))["review_required"]
        multi = root / "two-failures"
        resume[2] = multi
        checkpoint = multi / "collection.json"
        save(profile, read(profile) | {"matches": [10]})
        resume[-1] = "1"
        run(*resume)
        resume[-1] = "2"
        save(profile, read(profile) | {"matches": [10, 20]})
        (root / "interrupt").touch()
        run(*resume, valid=False)
        (root / "interrupt").unlink()
        assert read(checkpoint)["pending"] == {"20": "capture"}
        save(profile, read(profile) | {"matches": [10, 22, 20]})
        run(*resume, valid=False)
        failed = read(checkpoint)
        assert failed["pending"] == {"20": "capture", "22": "capture"}
        assert failed["capture_clients"] == {"20": 6965, "22": 6962}
        assert failed["capture_error"]["match"] == 22
        assert "wrong version" in failed["capture_error"]["message"]
        save(profile, read(profile) | {"matches": [10, 20]})
        run(*resume)
        assert read(checkpoint)["done"] == [10, 20]
        assert read(checkpoint)["pending"] == {}
        save(profile, job)
        collection = root / "collect"
        goals = ["--positives", "1", "--instances", "2"]
        run("collect", profile, collection, *goals)
        state = collection / "collection.json"
        assert read(state)["done"] == [10] and read(state)["reason"] == "wave limit"
        # Replay a crash after publishing the revision but before committing the checkpoint.
        save(state, read(state) | {"done": []})
        run("collect", profile, collection, *goals)
        assert read(state)["done"] == [10]
        (collection / "pause.request").touch()
        run("collect", profile, collection, *goals)
        assert read(state)["reason"] == "paused"
        (collection / "pause.request").unlink()
        run("collect", profile, collection, "--max-matches", "3", *goals)
        assert (
            read(state)["done"] == [10, 20, 30] and read(state)["reason"] == "exhausted"
        )
        stats = json.loads(run("coverage", collection, *goals))
        assert not stats["complete"] and all(
            r["positives"] == r["instances"] == r["instance_deficit"] == 1
            for r in stats["classes"]
        )
        run("collect", profile, collection, "--positives", "1", "--instances", "1")
        assert read(state)["reason"] == "complete"
        save(profile, job | {"classes": ["hero_1", "hero_6", "hero_52"]})
        run("expand", profile, collection)
        assert json.loads(run("coverage", collection))["classes"][1]["positives"] == 0
        save(profile, job)
        first = root / "first-copy"
        pair = ["trooper_medic_sapphire", "trooper_ranged_sapphire"]
        save(profile, job | {"classes": pair})
        run("run", profile, first)
        seed = first / "dataset"
        assert read(seed / "classes.json") == pair
        original_files = {
            p.relative_to(seed): sha(p) for p in seed.rglob("*") if p.is_file()
        }
        for names in [
            pair + ["hero_6"],
            pair,
            ["hero_6"],
            pair + ["hero_6"],
            ["all"],
            ["all"],
        ]:
            save(profile, job | {"classes": names})
            run("run", profile, first)
            current = dataset.current(first)
            assert read(current / "classes.json")[:3] == pair + ["hero_6"]
            assert all(sha(seed / p) == h for p, h in original_files.items())
            for p, h in original_files.items():
                if p.parts[0] in ("images", "labels"):
                    assert sha(current / p) == h
            dataset.verify(current)
        assert len(read(current / "classes.json")) == 70
        run("platform", first, root / "expanded.zip")
        all_keys = json.loads(run("states", "--preset", "everything"))["classes"]
        assert len(all_keys) == len(set(all_keys)) and "soul_expired" in all_keys
        assert "net_cnecro_hauntingskullentity__m_eskullstate_2" in all_keys
        manual = root / "every state"
        save(profile, {"classes": ["everything"], "matches": [10], "reserve_gib": 1})
        run("run", profile, manual)
        assert read(manual / "work/render-classes.json") == all_keys
        assert read(manual / "for-review/review-classes.json") == all_keys
        for op in ("client-batch", "event-batch"):
            assert any(
                json.loads(line) == [op, all_keys, False]
                for line in (root / "argv.jsonl").read_text().splitlines()
            )
        original_keys = read(current / "classes.json")
        save(profile, job | {"classes": ["everything"]})
        run("expand", profile, first)
        revision = dataset.current(first)
        expanded = read(revision / "classes.json")
        assert expanded[: len(original_keys)] == original_keys
        assert set(expanded) == set(all_keys)
        for path, digest in original_files.items():
            if path.parts[0] in ("images", "labels"):
                assert sha(revision / path) == digest
        run("expand", profile, first)
        assert dataset.current(first) == revision
        run("verify", first)
        save(profile, job | {"classes": ["all"]})
        legacy = root / "legacy"
        shutil.copytree(seed, legacy)
        (legacy / "id-map.json").unlink()
        report = read(legacy / "report.json")
        del report["render_classes"]
        save(legacy / "report.json", report)
        run("expand", profile, legacy)
        assert dataset.verify(legacy)["review_required"]
        run("platform", legacy, root / "unreviewed.zip", valid=False)
        pointer = (legacy / "active.json").read_bytes()
        (legacy / "active.json").unlink()
        for _ in range(2):
            run("expand", profile, legacy)
            assert (legacy / "active.json").read_bytes() == pointer
        save(profile, job)
        output.rename(root / "first")
        run("run", profile, dest)
        assert (dest / "work/10-00000/resumed").is_file()
        original.write_bytes(b"changed")
        run("run", profile, dest, valid=False)
        save(profile, job | {"classes": ["soul_ready"]})
        run("plan", profile)
        run("run", profile, root / "orbs")
        save(profile, job | {"classes": ["soul_ready", "soul_closed"]})
        run("plan", profile)
        run("run", profile, root / "both-shells")
        closed = root / "both-shells/work/10-soul_closed/event-plan.json"
        assert (
            read(closed)["options"]["before"]
            and not read(root / "both-shells/work/10-soul_ready/event-plan.json")[
                "options"
            ]["before"]
        )
        shutil.copyfile(root / "both-shells/work/10-soul_ready/event-plan.json", closed)
        run("run", profile, root / "both-shells", valid=False)
        save(profile, job | {"classes": ["deadhead"]})
        measured = root / "measured-events"
        run("run", profile, measured)
        dataset.EDITOR = native
        assert dataset.verify(measured / "for-review")["proposals"] == 2
        assert "measurement held" in (measured / "for-review/held.jsonl").read_text()
        run("run", profile, measured)
        accepted = root / "accepted"
        assert json.loads(run("coverage", measured))["classes"][0]["instances"] == 1
        run("export", measured, accepted)
        assert read(accepted / "classes.json") == ["deadhead"]
        assert (accepted / "labels/train/m10-deadhead-0.txt").read_text().split() == [
            "0",
            "0.5000000000",
            "0.5000000000",
            "0.0250000000",
            "0.0312500000",
        ]
        assert json.loads(run("coverage", accepted))["classes"][0]["instances"] == 1
        run("platform", accepted, root / "accepted.zip")
        view = measured / "work/10-deadhead/view-000000"
        for file in (
            "capture/depth/4.z",
            "capture/visibility.json",
            "capture/frame.json",
            "capture/frame.png",
            "result.json",
        ):
            path = view / file
            original = path.read_bytes()
            path.unlink()
            run("verify", measured, valid=False)
            if file == "capture/depth/4.z":
                run("platform", accepted, root / "missing-original.zip", valid=False)
                run("coverage", accepted, valid=False)
                assert not (root / "missing-original.zip").exists()
            path.write_bytes(original)
        for field, bad in [
            ("serial", 99),
            ("pixels", 1279),
            ("visible_actors", 2),
            ("bbox", [624, 340, 655, 380]),
            ("visibility_sha256", "a" * 64),
        ]:
            path = view / "result.json"
            original = path.read_bytes()
            result = read(path)
            result["receipt"]["measurement"][field] = bad
            save(path, result)
            run("event-proof", view, "deadhead", valid=False)
            path.write_bytes(original)
        # Re-hash modified originals so the evidence itself has to be checked.
        visibility = view / "capture/visibility.json"
        frame = view / "capture/frame.json"
        original_proof = {
            p: p.read_bytes() for p in (visibility, frame, view / "result.json")
        }
        run("event-proof", view, "deadhead")
        for section, field, bad in [
            ("source", "tick", 2101),
            ("source", "engine_tick", 2301),
            ("frame", "tick", 2101),
            ("frame", "engine_tick", 2301),
            ("frame", "clocks", [2300] * 3 + [2299]),
            ("frame", "session_camera", [2, 2, 3, 4, 5, 0, 106]),
            ("source", "recording", "1" * 64),
            ("source", "original", "1" * 64),
            ("source", "match", 20),
            ("source", "view", 1),
            ("source", "build", 27678043),
            ("source", "version", 6966),
        ]:
            changed = read(frame)
            changed[section][field] = bad
            save(frame, changed)
            result = read(view / "result.json")
            result["receipt"]["evidence"]["capture"] = sha(frame)
            save(view / "result.json", result)
            run("event-proof", view, "deadhead", valid=False)
            for path, data in original_proof.items():
                path.write_bytes(data)
        run("event-proof", view, "deadhead")
        for field in (
            "color_patches",
            "display",
            "passes",
            "actors",
            "selection",
            "excluded",
            "model",
            "team",
            "effects",
            "serial",
        ):
            proof = read(visibility)
            if field == "effects":
                proof[field] = ["trail"]
            elif field == "excluded":
                proof["selection"]["excluded"] = [12]
            elif field == "model":
                proof["actors"][0]["model"] = "other.vmdl"
            elif field == "team":
                proof["actors"][0]["team"] = 3
            elif field == "serial":
                proof["actors"][0]["serial"] += 1
            else:
                del proof[field]
            save(visibility, proof)
            save(frame, read(frame) | {"visibility_sha256": sha(visibility)})
            result = read(view / "result.json")
            result["receipt"]["measurement"]["visibility_sha256"] = sha(visibility)
            result["receipt"]["evidence"]["capture"] = sha(frame)
            save(view / "result.json", result)
            run("event-proof", view, "deadhead", valid=False)
            for p, b in original_proof.items():
                p.write_bytes(b)
        before = read(view / "result.json")
        for field in ("hp", "state", "damage"):
            altered = read(view / "result.json")
            event = altered["receipt"]["requested"]["event"]
            if field == "damage":
                event["lifetime"]["messages"][0]["health_lost"] = 0
            else:
                event[field] = 0
            save(view / "result.json", altered)
            run("event-proof", view, "deadhead", valid=False)
            save(view / "result.json", before)
        save(profile, job | {"classes": ["deadhead"], "matches": [10, 20]})
        waves = measured / "collection-test"
        run("collect", profile, waves, "--max-matches", "3")
        assert read(waves / "collection.json")["done"] == [10, 20]
        assert json.loads(run("coverage", waves))["classes"][0]["instances"] == 1
        run("platform", waves, root / "events-waves.zip")
        both = measured / "grouped"
        save(profile, job | {"classes": ["deadhead", "hero_1"], "matches": [10, 20]})
        args = [
            "collect",
            profile,
            both,
            "--continuous",
            "--max-matches",
            "2",
            "--positives",
            "1",
            "--instances",
            "2",
        ]
        for _ in range(2):
            run(*args, valid=False)
            result = read(both / "collection.json")
            assert result["done"] == [10, 20] and result["reason"] == "wave limit", (
                result
            )
            assert result["coverage"]["review_required"] is False
            assert [
                (r["key"], r["positives"], r["instances"])
                for r in result["coverage"]["classes"]
            ] == [("deadhead", 1, 1), ("hero_1", 1, 1)]
        run(*args[:-1], "1")
        run("platform", both, root / "combined.zip")
        unconfirmed = root / "grouped-proposals"
        run("collect", profile, unconfirmed, "--continuous", valid=False)
        hold = read(unconfirmed / "collection.json")
        assert hold["reason"] == "review" and hold["done"] == []
        assert hold["pending"] == {"10": "confirm in Annotate", "20": "confirm in Annotate"}
        queue = json.loads(run("reviews", unconfirmed))
        assert [Path(path).parent.name for path in queue] == ["10", "20"]
        run("collect", profile, unconfirmed, "--continuous", valid=False)
        assert json.loads(run("reviews", unconfirmed)) == queue
        run("platform", unconfirmed, root / "pending.zip", valid=False)
        assert not (root / "pending.zip").exists()
        assert json.loads(run("coverage", unconfirmed))["review_required"]
        assert not (unconfirmed / "active.json").exists()
        small = json.loads(run("states", "--preset", "shootable-small"))["classes"]
        assert json.loads(run("states", "--preset", "shootable-small-with-souls"))[
            "classes"
        ] == small + ["soul_ready"]
        save(profile, job | {"classes": ["neutral_midboss"]})
        run("collect", profile, root / "manual", "--continuous", valid=False)
        manual = read(root / "manual/collection.json")
        assert (
            manual["reason"] == "manual classes require review"
            and not manual["coverage"]["complete"]
        )
        save(profile, job | {"classes": ["soul_ready"]})
        blocked = root / "all-held"
        for _ in range(2):
            run("run", profile, blocked, valid=False)
            holds = [
                json.loads(line)
                for line in (blocked / "held.jsonl").read_text().splitlines()
            ]
            assert [r["match"] for r in holds] == [10, 20, 30]
            assert all("#3267 serial 13" in r["reason"] for r in holds)
            assert not (blocked / "for-review").exists()
        run("run", profile, root / "part-held")
        partial = root / "part-held/for-review"
        assert dataset.verify(partial)["proposals"] == 2
        assert read(partial / "held.jsonl")["match"] == 10
        review = root / "orbs/for-review"
        assert dataset.verify(review)["proposals"] == 3
        held_stats = json.loads(run("coverage", review))
        assert (
            held_stats["review_required"] and held_stats["classes"][0]["positives"] == 0
        )
        assert not list((root / "orbs/work").glob("cameras-*"))
        run("run", profile, root / "orbs")
        save(profile, job | {"classes": ["soul_ready", "hero_1"]})
        run("run", profile, root / "mixed")
        mixed = root / "mixed/for-review"
        assert dataset.verify(mixed)["boxes"] == {"hero_1": 3}
        assert read(mixed / "review-classes.json") == ["soul_ready", "hero_1"]
        run("filter", mixed, root / "discarded", "hero_1", valid=False)
        assert not (root / "discarded").exists()
        run("platform", mixed, root / "unconfirmed.zip", valid=False)
        assert not (root / "unconfirmed.zip").exists()
        pending = json.loads(
            run("coverage", mixed.parent, "--positives", "1", "--instances", "1")
        )
        assert pending["review_required"] and not pending["complete"]
        assert [r["key"] for r in pending["classes"]] == ["soul_ready", "hero_1"]
        assert (
            pending["classes"][0]["instances"] == 0
            and pending["classes"][0]["instance_deficit"] == 1
        )
        assert (
            pending["classes"][1]["positive_deficit"]
            == pending["classes"][1]["instance_deficit"]
            == 0
        )
        report_path = mixed / "report.json"
        event_path = mixed / "events.json"
        first = read(event_path)[0]
        png = mixed / "events" / first["split"] / (first["id"] + ".png")

        def rejected():
            run("verify", mixed, valid=False)
            run("run", profile, mixed.parent, valid=False)
            try:
                dataset.verify(mixed)
            except ValueError:
                return
            raise AssertionError("Python accepted an inconsistent event inventory")

        original = {f: f.read_bytes() for f in (report_path, event_path, png)}
        stripped = read(report_path)
        assert stripped["event_schema"] == 2
        for field in ("event_holds", "proposals"):
            stripped.pop(field, None)
        save(report_path, stripped)
        event_path.unlink()
        (mixed / "events").rename(root / "hidden-events")
        rejected()
        run("coverage", mixed.parent, valid=False)
        run("platform", mixed.parent, root / "stripped.zip", valid=False)
        # Without the obvious review marker, event_schema alone must block the ZIP too.
        (mixed / "review-classes.json").rename(root / "hidden-selection.json")
        run("platform", mixed, root / "stripped.zip", valid=False)
        assert not (root / "stripped.zip").exists()
        (root / "hidden-selection.json").rename(mixed / "review-classes.json")
        (root / "hidden-events").rename(mixed / "events")
        for path, blob in original.items():
            path.write_bytes(blob)
        # A pre-render-selector job used the six original manifest fields.
        legacy_job = root / "legacy-review"
        shutil.copytree(mixed.parent, legacy_job)
        legacy_dir = legacy_job / "for-review"
        work = legacy_job / "work"
        (work / "render-classes.json").unlink()
        (legacy_dir / "id-map.json").unlink()
        for path in (work / "inputs.json", legacy_dir / "report.json"):
            old = read(path)
            del old["render_classes"]
            old.pop("event_schema", None)
            save(path, old)
        rows = read(legacy_dir / "events.json")
        for entry in rows:
            folder = work / f"{entry['match']}-soul_ready"
            queue = folder / "event-plan.json"
            plan = read(queue)
            del plan["render_classes"]
            save(queue, plan)
            path = folder / "view-000000/result.json"
            result = read(path)
            result["queue"] = result["receipt"]["evidence"]["queue"] = sha(queue)
            save(path, result)
            save(
                folder / "summary.json",
                read(folder / "summary.json") | {"views": [result]},
            )
            copy = legacy_dir / "events" / entry["split"] / (entry["id"] + ".json")
            save(copy, result["receipt"])
            entry["receipt"] = sha(copy)
            for field in ("view", "recording", "tick", "engine", "target", "serial"):
                del entry[field]
        save(legacy_dir / "events.json", rows)
        run("verify", legacy_job)
        run("run", profile, legacy_job)
        dataset.verify(legacy_dir)
        rows[0]["serial"] = 8
        save(legacy_dir / "events.json", rows)
        run("verify", legacy_job, valid=False)
        # Check the prior unversioned report while retaining its bound event pairs.
        legacy_report = read(report_path)
        del legacy_report["event_schema"]
        save(report_path, legacy_report)
        run("verify", mixed)
        dataset.verify(mixed)
        report_path.write_bytes(original[report_path])
        for problem in ("count", "missing", "extra", "partial", "legacy"):
            extra = png.with_name("untracked.json")
            if problem == "count":
                png.write_bytes(b"corrupt")
                report = read(report_path)
                del report["proposals"]
                save(report_path, report)
            elif problem == "missing":
                event_path.unlink()
            elif problem == "extra":
                extra.write_text("{}")
            else:
                rows = read(event_path)
                del rows[0]["view"]
                rows[0]["serial"] += 1
                save(event_path, rows)
                if problem == "legacy":
                    report = read(report_path)
                    report.pop("event_schema", None)
                    save(report_path, report)
            rejected()
            extra.unlink(missing_ok=True)
            for path, blob in original.items():
                path.write_bytes(blob)
        for path, field in [
            (mixed / "events.json", "serial"),
            (mixed / "events.json", "tick"),
            (mixed.parent / "work/inputs.json", "recordings"),
        ]:
            original_bytes = path.read_bytes()
            data = read(path)
            if field == "recordings":
                data[field]["10"] = "d" * 64
            else:
                data[0][field] += 1
            save(path, data)
            run("verify", mixed, valid=False)
            run("run", profile, mixed.parent, valid=False)
            try:
                dataset.verify(mixed)
            except ValueError:
                pass
            else:
                raise AssertionError("Python accepted changed event")
            path.write_bytes(original_bytes)
        run("verify", mixed)
        demo = root / "library/10/10.dem"
        prior = demo.read_bytes()
        demo.write_bytes(b"synthetic replacement")
        run("verify", mixed, valid=False)
        demo.write_bytes(prior)
        run("verify", mixed)
        run("run", profile, root / "orbs", valid=False)
        calls = [
            json.loads(line) for line in (root / "argv.jsonl").read_text().splitlines()
        ]
        for expected in [
            ["client-batch", ["hero_52", "hero_1"], False],
            ["event-batch", ["soul_ready"], True],
            ["event-batch", ["soul_ready"], False],
            ["event-batch", ["soul_ready", "hero_1"], False],
            ["client-batch", ["soul_ready", "hero_1"], False],
        ]:
            assert expected in calls, (expected, calls)
        import library
        from unittest.mock import patch

        with (
            patch.multiple(library, BIN=helper, HOME=root),
            patch.multiple(dataset, STORE=root / "Studio", LIB=root / "library"),
        ):
            keys = ["deadhead", "hero_1", "soul_ready"]
            cfg = dataset.capture_config(
                dataset.check({"classes": keys, "matches": [10], "reserve_gib": 1})
            )
            source = {"client": 6965, "build": 27678042}
            work = root / "python"
            work.mkdir()
            digest = sha(demo)
            list(dataset.event_batches(10, cfg, source, digest, work, plan_only=True))
            list(dataset.batches(cfg, source, {10: digest}, work))
            calls = [
                json.loads(line)
                for line in (root / "argv.jsonl").read_text().splitlines()
            ]
            assert calls[-3:] == [
                ["event-batch", keys, True],
                ["event-batch", keys, True],
                ["client-batch", keys, False],
            ]
            batch = work / "10-00000/batch.json"
            wrong = read(batch)
            wrong["client"]["render_classes"].reverse()
            save(batch, wrong)
            try:
                list(dataset.batches(cfg, source, {10: digest}, work))
            except ValueError as exc:
                assert "selection" in str(exc)
            else:
                raise AssertionError("Changed render selection accepted")
        print(
            "Verified synthetic batches, exact filtering, holdouts, resume, reviews, previews and ZIP"
        )


if __name__ == "__main__":
    if Path(__file__).name == "replaylab.exe":
        renderer()
    else:
        check()
