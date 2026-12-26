"""Independent coordinate and image audit for Studio output against native ID masks."""

import json
import struct
import sys
import zlib
from collections import Counter
from pathlib import Path

from library import read, require, sha


def decode(path):
    raw = path.read_bytes()
    require(
        raw[:8] == b"\x89PNG\r\n\x1a\n"
        and struct.unpack(">IIBBBBB", raw[16:29]) == (1280, 720, 16, 0, 0, 0, 0),
        "Unexpected mask format",
    )
    start = 8
    compressed = bytearray()
    while start < len(raw):
        n = int.from_bytes(raw[start : start + 4], "big")
        chunk = raw[start + 4 : start + 8 + n]
        require(
            zlib.crc32(chunk)
            == int.from_bytes(raw[start + 8 + n : start + 12 + n], "big"),
            "PNG checksum",
        )
        if chunk[:4] == b"IDAT":
            compressed.extend(chunk[4:])
        start += 12 + n
    data = zlib.decompress(compressed)
    require(len(data) == 2561 * 720, "Wrong mask length")
    previous = bytes(2560)
    boxes = {}
    for y in range(720):
        start = y * 2561
        method = data[start]
        row = bytearray(data[start + 1 : start + 2561])
        require(method <= 4, "Bad PNG predictor")
        if method:
            for j in range(len(row)):
                a = row[j - 2] if j >= 2 else 0
                b = previous[j]
                c = previous[j - 2] if j >= 2 else 0
                if method == 4:
                    pa, pb, pc = abs(b - c), abs(a - c), abs(a + b - 2 * c)
                    predict = a if pa <= pb and pa <= pc else b if pb <= pc else c
                else:
                    predict = (0, a, b, (a + b) // 2)[method]
                row[j] = (row[j] + predict) & 255
        previous = row
        for x, e in enumerate(struct.unpack(">1280H", row)):
            if e:
                box = boxes.setdefault(e, [x, y, x + 1, y + 1, 0])
                box[0] = min(x, box[0])
                box[2] = max(x + 1, box[2])
                box[3] = y + 1
                box[4] += 1
    return boxes


def records(path):
    with path.open("rb") as stream:
        for line in stream:
            yield json.loads(line)


def audit(root):
    dataset = root / "dataset"
    items = read(dataset / "classes.json")
    report = read(dataset / "report.json")
    files = {
        (int(p.parents[2].name), int(p.parents[1].name[5:])): p
        for p in (root / "work").glob("*/*/view-*/review/ids.png")
        if p.parents[3].name[0].isdigit()
    }
    counts = Counter()
    for r in records(dataset / "audit.jsonl"):
        stem, split = r["id"], r["split"]
        path = files[r["match"], r["view"]]
        review = path.with_name("client.json")
        require(sha(path) == r["mask"] and sha(review) == r["review"], "Changed source")
        doc = read(review)
        expected = [o for o in doc["study"]["objects"] if o["class"] in items]
        require(
            doc["mask"] == r["mask"]
            and expected == r["objects"]
            and r["camera"] == doc["study"]["camera"]
            and r["tick"] == doc["study"]["tick"],
            "Missing selected object or incorrect camera",
        )
        masks = decode(path)
        image = dataset / "images" / split / (stem + ".png")
        w, h = struct.unpack(">II", image.read_bytes()[16:24])
        require(
            w == report["size"] and h == (720 if w == 1280 else w),
            "Resolution mismatch",
        )
        text = (dataset / "labels" / split / (stem + ".txt")).read_text().splitlines()
        for o, label in zip(r["objects"], text, strict=True):
            i, cx, cy, bw, bh = map(float, label.split())
            require(
                i.is_integer() and 0 <= i < len(items) and items[int(i)] == o["class"],
                "Class changed",
            )
            scale = w / 1280
            pad = (h - 720 * scale) / 2
            box = [
                (cx - bw / 2) * 1280,
                ((cy - bh / 2) * h - pad) / scale,
                (cx + bw / 2) * 1280,
                ((cy + bh / 2) * h - pad) / scale,
            ]
            expected = masks[o["id"]]
            require(
                expected[-1] == o["pixels"]
                and all(
                    abs(v - b) < 0.00001 for v, b in zip(box, expected[:4], strict=True)
                ),
                f"ID mask mismatch {stem}",
            )
            counts[o["class"]] += 1
        print(stem, len(text), "boxes matched the engine masks")
    require(counts and counts == report["boxes"], "Coverage mismatch")


if __name__ == "__main__":
    audit(Path(sys.argv[1]))
