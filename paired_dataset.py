"""Build or audit both ReplayLab image sizes from the same full-frame reviews."""
import argparse
from collections import Counter
import json
from pathlib import Path
import re
import shutil
import subprocess
import tempfile

from pilot_study import load, require, sha, visual

SIZES = (320, 640)


def indexed(rows, key):
    table = {row[key]: row for row in rows}
    require(len(table) == len(rows), f"duplicate {key}")
    return table


def read_sources(manifest):
    obj = load(manifest)
    batches = [load(manifest.parent / p) for p in obj] if isinstance(obj, list) else [obj]
    samples = indexed([x for batch in batches for x in batch["samples"]], "hash")
    require(samples, "empty list of reviewed samples")
    return samples


def linked_actor_boxes(actors):
    visible = {}
    for actor, row in actors.items():
        key = row["class"]
        state = row["disposition"]
        box = row.get("bbox")
        if state == "not_visible" or (state == "stone_form" and key == "hero_20"):
            require(box is None, "excluded actor has a box")
            continue
        name = visual(key)
        shared = name in ("walker", "base_sentry", "rat") or name.startswith("summon_")
        expected = "visible" if shared or name.startswith(("hero_", "neutral_")) else "visible_team_confirmed"
        require(state == expected and box is not None, f"unresolved actor {actor}")
        visible[actor] = (name, box)
    return visible


def verify_review(sample, row, units):
    key = row["input"]
    clock = row["clock"]
    origin = Path(sample["origin"]["file"])
    require(sha(origin) == sample["origin"]["sha256"] == row["origin_sha256"], "changed decisions")
    decisions = load(origin)
    require(decisions["unit_definition_sha256"] == units["definition_sha256"], "changed NPC definitions")
    require(decisions["demo_sha256"] == clock["demo_sha256"] and
            decisions["match_id"] == clock["match_id"] and
            decisions["split"] == row["split"], "different replay or split")
    review = indexed(decisions["decisions"], "frame_sha256")[key]
    require(review["tick"] == clock["tick"], "different review tick")
    expected = "verified_full_frame" if row["objects"] else "verified_empty_frame"
    require(review["disposition"] == expected, "missing explicit frame decision")
    require(review["reviewed_sizes"] == sample["reviewed_sizes"] and
            sorted(review["reviewed_sizes"]) == list(SIZES), "incomplete size review")
    require(review.get("hud_view") == row.get("hud_view"), "HUD decision changed")
    for field in ("objects", "group", "split", "view", "evidence"):
        require(row[field] == sample[field], f"changed {field}")
    require(row["view"] == "fly" and row["evidence"] == "reviewed" and row["pooled"] is False,
            "expected individually reviewed fly camera captures")
    objects = indexed(row["objects"], "id")
    boxes = {k: (v["class"], v["bbox"]) for k, v in objects.items()}
    actors = indexed(review["actors"], "id")
    require(boxes == linked_actor_boxes(actors), "visible actors or boxes disagree")
    require(len({tuple(box) for _, box in boxes.values()}) == len(boxes), "repeated box")
    require(not sample.get("mask") and not sample.get("mask_hash") and not sample.get("mask_excludes")
            and not row["excluded_mask_ids"] and row["mask_sha256"] is None, "masked source")
    for actor in review["actors"]:
        if actor["id"] in objects and actor["class"].endswith(("_amber", "_sapphire")):
            team = 2 if actor["class"].endswith("_amber") else 3
            require(objects[actor["id"]]["team"] == team, "actor side changed")
    trace = load(origin.with_name("evidence.json"))
    require(trace["source"] == units["game"] and trace["demo"] == clock["demo_sha256"] and
            trace["match_id"] == clock["match_id"], "wrong capture evidence")
    event = indexed(trace["frames"], "frame_sha256")[key]
    require(event["tick"] == clock["tick"] and event["engine"] == clock["engine"] and
            event["dimensions"] == row["source_dimensions"], "review clock or dimensions changed")
    candidates = indexed(event["geometry_only"], "id")
    require(all(i in actors and actors[i]["class"] == v["class"] for i, v in candidates.items()),
            "missing or changed candidate decision")
    require(not objects.keys() & set(event["out_of_stream"]), "missing actor state")
    return event


def verify_capture(sample, row, game, event):
    image = Path(sample["image"])
    clock = row["clock"]
    data = load(image.with_name("pending.json"))
    require(sha(image) == data["png_hash"] == row["input"] == clock["frame_sha256"],
            "source image changed")
    receipt_path = image.parent.parent / "receipt.json"
    require(sha(receipt_path) == clock["receipt_sha256"], "receipt changed")
    receipt = load(receipt_path)
    proof = data["clock_proof"]
    require(receipt["state"] == "pending_pixel_review" and
            indexed(receipt["shots"], "source_hash")[proof["source_hash"]] == proof,
            "clock proof differs from the original shot")
    for field in ("match_id", "demo_sha256"):
        require(receipt[field] == clock[field] == data[field], f"capture has wrong {field}")
    require(data["source"] == game and data["view"] == "clean" and
            data["dimensions"] == row["source_dimensions"] == [2560, 1440], "capture source changed")
    require(data["reported_pose"] == event["pose"] and data["from"] == event["from"] and
            data["queue_row"] == event["queue_row"], "changed capture pose or interval")
    camera = data["requested"]
    require(camera["mode"] == "fly" and proof.get("requested", camera) == camera and
            data["queue_row"] == proof["row"], "camera mismatch")
    require(proof["before"]["tick"] == data["from"] == clock["from"] and
            proof["before"]["engine"] == clock["engine_from"] and
            proof["arrived"]["tick"] == data["reported_demo_tick"] == camera["tick"] == clock["tick"] and
            proof["arrived"]["engine"] == data["reported_engine_tick"] == camera["engine"] == clock["engine"],
            "capture clock mismatch")
    require(proof["before_sha256"] == clock["before_sha256"] and
            proof["arrived_sha256"] == clock["arrived_sha256"] and
            proof["source_hash"] == data["source_hash"] == clock["source_sha256"], "capture hash mismatch")
    identity = camera["identity"]
    require(camera.get("research_only", False) is False and camera.get("event") is None and
            identity not in {"background_reference", "deadhead", "pickup"} and not identity.startswith("orb_"),
            "research camera")
    require((identity == "empty_scene") == (not row["objects"]) and
            (row["objects"] or "requested" in proof), "unconfirmed empty camera")


def checked_report(lab, root, side, archive):
    cmd = [lab, "stats", root, "--require-clock-proof"]
    if not archive:
        cmd.append("--require-active-play")
    result = json.loads(subprocess.check_output(cmd))
    require(result["size"] == side, f"expected {side} export")
    if not archive:
        return result
    saved = load(root / "stats.json")
    for field in ("size", "frames", "instances", "empty", "match_splits", "class_map_sha256"):
        require(result[field] == saved[field], f"archive changed {field}")
    return saved


def check_pair(lab, paths, manifest, pin, archive_client=None):
    """Check one source identity per capture, with exactly two output sizes."""
    classes = load(pin)
    targets = set(Path(__file__).with_name("src").joinpath("targets.txt").read_text().splitlines())
    heroes = {key for key in classes if re.fullmatch(r"hero_[1-9]\d*", key)}
    require(heroes and len(classes) == len(set(classes)) and set(classes) == heroes | targets,
            "class pin disagrees with ReplayLab targets")
    samples = read_sources(manifest)
    a, b = paths
    units = load(a / "npc-review.json")
    game = units["game"]
    archive = archive_client is not None
    if archive:
        require(game["client"] == archive_client, "archive client mismatch")
    else:
        require(installed_game(lab) == game, "installed build differs from the captures")
    source_classes = load(a / "classes.json")
    require([key for key in source_classes if key in classes] == classes, "class order changed")
    if not archive:
        require(source_classes == classes, "current class scope changed")
    for name in ("classes.json", "roster.json", "npc-review.json"):
        require(load(a / name) == load(b / name), f"paired {name} differs")
    roster = load(a / "roster.json")
    require(all(roster[k] == game[k] for k in ("client", "build")), "different roster release")
    reports = [checked_report(lab, path, side, archive) for side, path in zip(SIZES, paths)]
    windows = reports[0]["verified_active_play"]
    require(windows == reports[1]["verified_active_play"], "different active play windows")
    plays = indexed(windows, "match_id")
    files = [path / "audit.jsonl" for path in paths]
    rows = [[json.loads(line) for line in p.read_bytes().splitlines()] for p in files]
    inputs = indexed(rows[0], "input")
    rejected = indexed(units["held"], "input")
    require(not inputs.keys() & rejected.keys() and inputs.keys() | rejected.keys() == samples.keys(),
            "export failed to account for every reviewed frame")
    splits = {}
    demos = {}
    counts = Counter()
    held = []
    accepted = 0
    empty = 0
    for left, right in zip(*rows, strict=True):
        frame = left["id"]
        common = ("size", "output", "label_sha256")
        require({k: v for k, v in left.items() if k not in common} ==
                {k: v for k, v in right.items() if k not in common}, f"{frame}: different source records")
        clock = left["clock"]
        match = clock["match_id"]
        demo = clock["demo_sha256"]
        require(splits.setdefault(match, left["split"]) == left["split"] and
                demos.setdefault(demo, match) == match, f"{frame}: replay leakage")
        play = plays[match]["play"]
        require(plays[match]["demo_sha256"] == demo and
                play["start"] <= clock["tick"] < play["end_exclusive"], f"{frame}: inactive replay")
        sample = samples[left["input"]]
        event = verify_review(sample, left, units)
        verify_capture(sample, left, game, event)
        if left.get("hud_view") == "inset_clear":
            for side, row in zip(SIZES, (left, right)):
                preview = Path(sample["image"]).with_name(f"inset-{side}.png")
                require(sha(preview) == row["output"], f"{frame}: changed reviewed inset")
        reasons = []
        if left.get("hud_view") not in {"inset_clear", "full_clear"}:
            reasons.append("hud_unconfirmed")
        if any(o["class"] not in classes for o in left["objects"]):
            reasons.append("outside_target_scope")
        if event.get("active_play") is False:
            reasons.append("inactive_review")
        if reasons:
            held.append(dict(id=frame, input=left["input"], reasons=reasons))
        else:
            accepted += 1
            empty += int(not left["objects"])
            counts.update(o["class"] for o in left["objects"])
    require(set(plays) == set(splits), "unexpected active play windows")
    return {
        "game": game, "clock_check": "saved_play_windows" if archive else "live_library",
        "archive": archive, "coverage_only": True, "class_count": len(classes),
        "source_class_count": len(source_classes), "class_pin_sha256": sha(pin),
        "sources": len(samples), "held_before_export": len(rejected),
        "paired": len(inputs), "accepted": accepted, "held": held,
        "empty_accepted": empty,
        "class_counts": dict(sorted(counts.items())), "match_splits": dict(sorted(splits.items())),
        "audit_sha256": {size: sha(path) for size, path in zip(SIZES, files)},
    }


def native_export(lab, manifest, side, dest):
    command = [lab, "export", manifest, dest, "--size", str(side), "--npcs", "--stats",
               "--require-clock-proof", "--require-active-play"]
    if isinstance(load(manifest), list):
        command.append("--manifest-list")
    subprocess.run(command, check=True)


def installed_game(lab):
    text = subprocess.check_output([lab, "doctor"]).decode()
    return json.loads(text[text.index("\n{"):])


def point_yaml(root, target):
    yaml = root / "data.yaml"
    path = json.dumps(target.resolve().as_posix())
    yaml.write_text("path: " + path + "\n" + yaml.read_text(encoding="utf-8").split("\n", 1)[1],
                    encoding="utf-8", newline="\n")


def copy_checked(lab, root, dest, audit_hash):
    for part in ("labels", "images"):
        shutil.copytree(root / part, dest / part, ignore=shutil.ignore_patterns("*.cache"))
    for name in ("audit.jsonl", "classes.json", "data.yaml", "npc-review.json",
                 "roster.json", "stats.json", "stats.csv", "held.json"):
        if (root / name).exists():
            shutil.copyfile(root / name, dest / name)
    require(sha(dest / "audit.jsonl") == audit_hash, "source changed during copy")
    point_yaml(dest, dest)
    subprocess.run([lab, "stats", dest, "--require-clock-proof"], stdout=subprocess.DEVNULL, check=True)


def run(lab, manifest, pin, out, paths=None, archive_client=None):
    """Only publish a complete pair. Keep archives visibly separate."""
    require(not out.exists(), "choose a fresh output directory")
    if archive_client is not None:
        require(paths is not None, "archives require an existing pair")
    out.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=out.parent) as tmp:
        stage = Path(tmp) / "paired"
        stage.mkdir()
        if paths is None:
            current = installed_game(lab)
            for sample in read_sources(manifest).values():
                path = Path(sample["image"]).with_name("pending.json")
                require(load(path)["source"] == current, "different capture build")
            paths = [stage / str(side) for side in SIZES]
            for side, dest in zip(SIZES, paths):
                native_export(lab, manifest, side, dest)
        report = check_pair(lab, paths, manifest, pin, archive_client)
        if report["held"]:
            require(paths[0].parent != stage, "new export contains unreviewed frames")
        else:
            require(report["source_class_count"] == report["class_count"], "wrong export class count")
            for side, root in zip(SIZES, paths):
                folder = str(side) if archive_client is None else f"archive-{archive_client}-{side}"
                dest = stage / folder
                if root != dest:
                    copy_checked(lab, root, dest, report["audit_sha256"][side])
                point_yaml(dest, out / folder)
        if archive_client is None:
            require(installed_game(lab) == report["game"], "game changed during audit")
        (stage / "report.json").write_text(json.dumps(report, indent=2) + "\n",
                                            encoding="utf-8", newline="\n")
        require(not out.exists(), "output already exists")
        stage.rename(out)
    return report


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("manifest", type=Path, help="reviewed.json or a JSON list of reviewed manifests")
    parser.add_argument("out", type=Path, help="new directory for both sizes and report.json")
    parser.add_argument("--replaylab", type=Path, default="replaylab")
    parser.add_argument("--pin", type=Path, required=True, help="small-target-v1-class-order.json")
    parser.add_argument("--existing", nargs=2, type=Path, metavar=("SIZE320", "SIZE640"),
                        help="check these exports instead of creating new ones")
    parser.add_argument("--archive-client", type=int, help="check saved play windows for an older client")
    args = parser.parse_args()
    try:
        report = run(args.replaylab, args.manifest, args.pin, args.out, args.existing, args.archive_client)
    except (OSError, KeyError, AttributeError, TypeError, ValueError, subprocess.CalledProcessError) as err:
        parser.exit(1, f"pair rejected: {err}\n")
    print(f"{report['accepted']}/{report['paired']} reviewed pairs passed. See {args.out / 'report.json'}")
    if report["held"]:
        parser.exit(2, "Unconfirmed frames. Saved report only.\n")
