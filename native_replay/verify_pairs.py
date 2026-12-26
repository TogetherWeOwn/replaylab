"""Independent check of exported squares, splits, ID masks and YOLO boxes. No game required."""

import argparse
import binascii
import hashlib
import json
import math
import struct
import sys
import zlib
from array import array
from collections import Counter, defaultdict
from pathlib import Path


def read(path):
    return json.loads(path.read_bytes())


def check(test, why):
    if not test:
        raise ValueError(why)


def sha(path):
    with path.open("rb") as f:
        return hashlib.file_digest(f, "sha256").hexdigest()


def png(path, dims):
    data = path.read_bytes()
    check(data[:8] == b"\x89PNG\r\n\x1a\n", "Not PNG")
    k = 8
    compressed = []
    header = end = False
    while k < len(data):
        length, kind = struct.unpack_from(">I4s", data, k)
        part = k + 8
        k = part + length + 4
        check(
            binascii.crc32(data[part - 4 : k - 4]) == struct.unpack_from(">I", data, k - 4)[0],
            "PNG CRC",
        )
        if kind == b"IHDR":
            check(not header and part == 16 and length == 13, "PNG header")
            header = True
            w, h, d, t, a, b, c = struct.unpack_from(">IIBBBBB", data, part)
            check((w, h) == dims and (a, b, c) == (0, 0, 0), "Unexpected PNG layout")
        elif kind == b"IDAT":
            compressed.append(data[part : k - 4])
        elif kind == b"IEND":
            check(k == len(data), "Extra PNG bytes")
            end = True
            break
    check(header and end and compressed, "Incomplete PNG")
    return d, t, b"".join(compressed)


def ids(path):
    w, h = 2560, 1440
    d, t, stream = png(path, (w, h))
    check((d, t) == (16, 0), "Expected 16-bit ownership image")
    stride = 1 + 2 * w
    raw = zlib.decompress(stream)
    check(len(raw) == stride * h, "Unexpected row count")
    rows = array("H")
    prev = bytearray(stride + 1)
    blank = bytes(2 * w)
    for i in range(0, len(raw), stride):
        method = raw[i]
        check(method <= 4, "Unsupported filter")
        body = raw[i + 1 : i + stride]
        if body == blank and method in [2, 4]:
            rows.frombytes(prev[2:])
            continue
        row = bytearray(b"\0\0" + body)
        if method == 1:
            for j in range(2, len(row)):
                row[j] = (row[j] + row[j - 2]) & 255
        elif method == 2:
            for j in range(2, len(row)):
                row[j] = (row[j] + prev[j]) & 255
        elif method == 3:
            for j in range(2, len(row)):
                row[j] = (row[j] + (row[j - 2] + prev[j]) // 2) & 255
        elif method == 4:
            for j in range(2, len(row)):
                left, up, corner = row[j - 2], prev[j], prev[j - 2]
                if not (left or up or corner):
                    continue
                q = left + up - corner
                dl, du, dc = abs(q - left), abs(q - up), abs(q - corner)
                pred = left if dl <= du and dl <= dc else up if du <= dc else corner
                row[j] = (row[j] + pred) & 255
        prev = row
        rows.frombytes(prev[2:])
    if sys.byteorder == "little":
        rows.byteswap()
    check(len(rows) == w * h, "Pixel count")
    return rows


def bounds(pixels):
    boxes = {}
    for i, ident in enumerate(pixels):
        if ident:
            y, x = divmod(i, 2560)
            b = boxes.setdefault(ident, [x, y, x + 1, y + 1, 0])
            b[0] = min(b[0], x)
            b[1] = min(b[1], y)
            b[2] = max(b[2], x + 1)
            b[3] = y + 1
            b[4] += 1
    return boxes


def check_confirmation(frame, requested, visibility):
    repeat = frame.get("confirmation")
    check(isinstance(repeat, dict) == requested, "Confirmation receipt")
    original = frame["native"]
    # Archived hosts predate the winter surface.
    snow = original.get("snow")
    if snow is not None and snow != {"state": "inactive"}:
        check(snow.get("state") == "active" and snow.get("stable") is True, "Snow depth changed")
        fields = ["depth_sha256"]
        if visibility == 3:
            fields.append("surface_sha256")
        for field in fields:
            digest = snow.get(field, "")
            check(
                isinstance(digest, str) and len(digest) == 64
                and all(c in "0123456789abcdef" for c in digest),
                f"Invalid snow digest {field}",
            )
    if not requested:
        return
    check(repeat.get("snow") == snow, "Snow depth differs on confirmation")
    count = len(frame["actors"])
    check(
        repeat["omission_codes"] == []
        and repeat["passes"] == count + 3
        and len(repeat["omission_colors"]) == count,
        "Expected an individual omission for each actor",
    )
    for key in (
        "index", "breakables", "ids", "color_ids", "channels", "restored_channels",
        "color", "background_color", "depth", "background_depth",
        "restored_color", "restored_depth", "check", "ambiguous_color", "nonfinite_omissions",
    ):
        check(repeat[key] == original[key], f"Independent render differs on {key}")
    check(
        repeat["color"] == repeat["restored_color"]
        and repeat["depth"] == repeat["restored_depth"]
        and not repeat["nonfinite_omissions"]
        and not repeat["ambiguous_color"],
        "Unstable confirmation",
    )
    if not original["omission_codes"]:
        check(repeat["omission_colors"] == original["omission_colors"], "Changed omissions")


def check_cast(frame):
    props = frame["native"]["breakables"]
    ids = {tuple(pair) for pair in props["vault_actors"]}
    actors = {tuple(a["actor"]) for a in frame["actors"]}
    check(
        len(ids) == len(props["vault_actors"]) == props["vaults"] <= props["active"]
        and all(len(key) == 2 and key[0] > 0 for key in ids)
        and not {key[0] for key in ids}.intersection(key[0] for key in actors)
        and len({key[0] for key in ids}) == len(ids),
        "Invalid vault identities",
    )
    for person in frame["view"]["comparison"]["bystanders"]:
        key = tuple(person["actor"])
        check(person["transitioning"] is False, "Unresolved respawn")
        if person["class_in_scope"] is True:
            check(key in actors, "Actor omitted from the camera")
        else:
            check(
                person["class_in_scope"] is False
                and person["class"] == "neutral_sinners_sacrifice"
                and key in ids,
                "Unverified obstruction",
            )


def check_visibility(frame):
    check(frame["native"].get("snow") is not None, "Missing season evidence")
    repeat = frame.get("confirmation")
    for index, actor in enumerate(frame["actors"]):
        proof = actor.get("visibility")
        if repeat is None or not actor["pixels"]:
            check(proof is None, "Unexpected response measurement")
            continue
        check(isinstance(proof, dict), "Missing training-size response")
        omitted = proof["omitted"]
        check(
            len(omitted) == 64
            and all(c in "0123456789abcdef" for c in omitted)
            and omitted == repeat["omission_colors"][index]
            and omitted != repeat["color"],
            "Wrong actor omission",
        )
        l, t, r, b = actor["xyxy"]
        for size in (320, 640):
            row = proof[f"at_{size}"]
            n, peak, total = row["changed"], row["peak"], row["total"]
            width = math.ceil(r * size / 2560) - math.floor(l * size / 2560)
            height = math.ceil(b * size / 2560) - math.floor(t * size / 2560)
            check(
                all(type(v) is int for v in (n, peak, total))
                and 0 < n <= width * height
                and 0 < peak <= 255
                and peak + n - 1 <= total <= peak * n,
                "No valid response at training size",
            )


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("paired", type=Path)
    parser.add_argument("--preview", action="store_true")
    parser.add_argument("--require-confirmation", action="store_true")
    args = parser.parse_args()
    base = args.paired.resolve(strict=True)
    paired = read(base / "paired.json")
    if args.require_confirmation:
        check(paired.get("required_confirmation") is True, "Export did not require confirmation")
    visibility = paired.get("visibility_schema")
    check(visibility is None or type(visibility) is int and visibility in (1, 2, 3), "Unknown visibility format")
    approval = read(base / "approved.json")
    samples = approval["samples"]
    classes = approval["classes"]
    check(
        paired["evidence"] == "engine_mask"
        and paired["clock_receipts"] == 0
        and paired["sizes"] == [320, 640],
        "Incorrect export kind",
    )
    check(
        len(samples) == paired["images_per_size"] > 0
        and len(classes) == paired["classes"] == len(set(classes)),
        "Missing images or classes",
    )
    shared_classes = sha(base / "320/classes.json")
    counts = Counter()
    appearances = defaultdict(set)
    groups = defaultdict(set)
    split_by_group = {}
    source_hashes = set()
    approved = {}
    summaries = []
    for i, sample in enumerate(samples):
        image = Path(sample["image"])
        path = Path(sample["mask"])
        origin = Path(sample["origin"]["file"])
        check(
            sha(origin) == paired["review_sha256"] == sample["origin"]["sha256"], "Review changed"
        )
        check(sha(image) == sample["hash"] and sha(path) == sample["mask_hash"], "Input changed")
        check(sample["hash"] not in source_hashes, "Reused image")
        source_hashes.add(sample["hash"])
        check(png(image, (2560, 1440))[:2] == (8, 2), "Original RGB")
        group, split = sample["group"], sample["split"]
        check(
            split in ("train", "val", "test") and split_by_group.setdefault(group, split) == split,
            "Split leakage",
        )
        check(
            sample["view"] == "fly"
            and sample["reviewed_sizes"] == [320, 640]
            and sample["evidence"] == "engine_mask",
            "Source type",
        )
        if not approved:
            review = read(origin)
            check(review["schema"] == 1 and review["reviewed_sizes"] == [320, 640], "Review sizes")
            for run in review["runs"]:
                rp = origin.parent / run["render"]
                check(sha(rp) == run["sha256"], "Render digest")
                manifest = read(rp)
                check(manifest.get("visibility_schema") == visibility, "Visibility format changed")
                check(
                    manifest["active_play"]
                    and manifest["capture_size"] == [2560, 1440]
                    and manifest["labels_produced"] == 0
                    and manifest["status"] == "native_review_only",
                    "Render type",
                )
                requested = manifest.get("confirmation_requested", False)
                check(type(requested) is bool, "Invalid confirmation mode")
                if paired.get("required_confirmation"):
                    check(requested, "Missing independent run")
                ordinary = set()
                for n in run["accepted"]:
                    frames = [f for f in manifest["frames"] if f["row"] == n]
                    check(len(frames) == 1 and not frames[0]["holds"], "Failed approval")
                    frame = frames[0]
                    check_confirmation(frame, requested, visibility)
                    if visibility:
                        check_visibility(frame)
                    if visibility in (2, 3):
                        check_cast(frame)
                    check(frame["image_sha256"] not in approved, "Repeated approval")
                    ordinary.update(
                        (n, tuple(a["actor"]))
                        for a in frame["actors"]
                        if a["pixels"] and a["source"] == "hero_20"
                    )
                    approved[frame["image_sha256"]] = (
                        frame,
                        "match-" + str(manifest["match_id"]),
                        run["split"],
                    )
                checked = run.get("ordinary_ivy", [])
                check(
                    len(checked) == len(ordinary)
                    and ordinary == {(e["row"], tuple(e["actor"])) for e in checked},
                    "Ordinary Ivy review",
                )
        frame, pg, ps = approved[sample["hash"]]
        check(
            (pg, ps) == (group, split)
            and frame["view"]["mode"] == "fly"
            and frame["mask_sha256"] == sample["mask_hash"],
            "Approval mismatch",
        )
        depth = ids(path)
        boxes = bounds(depth)
        check(
            boxes == {x["id"]: x["bbox"] + [x["pixels"]] for x in sample["objects"]} and boxes,
            "Depth coverage",
        )
        actor_map = {a["instance"]: a for a in frame["actors"] if a["pixels"]}
        check(
            set(boxes) == set(actor_map) and len(actor_map) == len(sample["objects"]),
            "Actor list changed",
        )
        check(
            all(
                a["xyxy"] == boxes[k][:4] and a["pixels"] == boxes[k][4]
                for k, a in actor_map.items()
            ),
            "Reported bounds",
        )
        for role in ["hero", "unit"]:
            check(
                any(a["actor"] == frame["view"]["comparison"][role] for a in actor_map.values()),
                "Missing participant",
            )
        chroma = image.parent / frame["color_mask"]
        check(sha(chroma) == frame["color_mask_sha256"], "Color mask changed")
        colors = ids(chroma)
        check(all(d == c for d, c in zip(depth, colors) if c), "Ownership changed")
        color_boxes = bounds(colors)
        check(
            {i: b[:4] for i, b in boxes.items()} == {i: b[:4] for i, b in color_boxes.items()},
            "Color edges",
        )
        check(
            all(actor_map[i]["omitted_pixels"] == b[4] for i, b in color_boxes.items()),
            "Color counts",
        )
        color_count = sum(b[4] for b in color_boxes.values())
        for obj in sample["objects"]:
            key = split, obj["class"]
            check(obj["class"] == actor_map[obj["id"]]["class"], "Identity changed")
            counts[key] += 1
            appearances[key].add(i)
            groups[key].add(group)
        summaries.append(
            dict(
                row=frame["row"],
                tick=frame["view"]["tick"],
                group=group,
                split=split,
                objects=len(boxes),
                depth_pixels=sum(b[-1] for b in boxes.values()),
                color_pixels=color_count,
            )
        )
    check(
        source_hashes == approved.keys() and sum(counts.values()) == paired["objects_per_size"],
        "Missing reviewed example",
    )
    max_error = 0
    labels = {}
    for size in (320, 640):
        side = base / str(size)
        yaml = (side / "data.yaml").read_text()
        check(
            Path(json.loads(yaml.splitlines()[0].split(": ", 1)[1])).samefile(side),
            "Incorrect YAML target",
        )
        check(
            read(side / "classes.json") == classes and sha(side / "classes.json") == shared_classes,
            "Class order",
        )
        for idx, key in enumerate(classes):
            check(f"  {idx}: {key}" in yaml.splitlines(), "Incorrect YAML label order")
        stats = read(side / "stats.json")
        check(
            not stats["scale_authorized"] and stats["class_map_sha256"] == shared_classes,
            "Misleading stats",
        )
        check(len(stats["classes"]) == len(classes), "Stats classes")
        for index, info in enumerate(stats["classes"]):
            check(info["class"] == classes[index] and info["id"] == index, "Stats identity")
            for split in ("train", "val", "test"):
                key = split, info["class"]
                actual = info["split"][split]
                check(
                    (actual["instances"], actual["images"], actual["distinct_groups"])
                    == (counts[key], len(appearances[key]), len(groups[key])),
                    "Coverage count",
                )
                check(
                    actual["clock_instances"] == actual["reviewed_images"] == 0, "Screenshot credit"
                )
        audit = [json.loads(line) for line in (side / "audit.jsonl").read_text().splitlines()]
        check(len(audit) == len(samples), "Incomplete audit")
        for part, ext in (("images", "png"), ("labels", "txt"), ("previews", "png")):
            check(
                len(list((side / part).glob("*/*." + ext)))
                == (0 if part == "previews" and not args.preview else len(samples)),
                "Unexpected files in " + part,
            )
        for row, sample in zip(audit, samples):
            ident, split = row["id"], row["split"]
            check(
                row["objects"] == sample["objects"]
                and split == sample["split"]
                and row["input"] == sample["hash"],
                "Unapproved sample",
            )
            im = side / "images" / split / (ident + ".png")
            txt = side / "labels" / split / (ident + ".txt")
            check(
                row["output"] == sha(im) == approved[row["input"]][0]["review_views"][str(size)],
                "Reviewed image differs",
            )
            check(png(im, (size, size))[:2] == (8, 2), "Training shape")
            check(
                sha(txt) == row["label_sha256"] == labels.setdefault(ident, sha(txt)),
                "Labels differ across sizes",
            )
            if args.preview:
                preview = side / "previews" / split / (ident + ".png")
                check(
                    png(preview, (size, size))[:2] == (8, 2) and sha(preview) != sha(im),
                    "Overlay missing",
                )
            values = txt.read_text().splitlines()
            check(len(values) == len(row["objects"]), "Missing boxes")
            for line, obj in zip(values, row["objects"]):
                cls, x, y, w, h = line.split()
                check(classes[int(cls)] == obj["class"] and int(cls) >= 0, "YOLO class")
                x, y, w, h = map(float, (x, y, w, h))
                check(
                    all(math.isfinite(v) and 0 < v <= 1 for v in (x, y, w, h)), "YOLO coordinates"
                )
                # Invert the centered square letterbox, then compare in original source pixels.
                recovered = [
                    (x - w / 2) * 2560,
                    (y - h / 2) * 2560 - 560,
                    (x + w / 2) * 2560,
                    (y + h / 2) * 2560 - 560,
                ]
                max_error = max(max_error, max(abs(u - v) for u, v in zip(recovered, obj["bbox"])))
    check(max_error < 0.000002, "Bounding box round trip")
    print(
        json.dumps(
            dict(
                samples=summaries,
                classes=len(classes),
                seen_classes=len({k for (s, k), n in counts.items() if n}),
                objects=sum(counts.values()),
                max_source_pixel_error=max_error,
                preview=args.preview,
                independent_color=True,
                required_confirmation=paired.get("required_confirmation", False),
                visibility_schema=visibility,
            ),
            sort_keys=True,
        )
    )


if __name__ == "__main__":
    main()
