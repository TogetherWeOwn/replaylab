"""Keep native color samples for visible Specimen glass on verified builds."""

from client_plan import extended_builds
from engine_host import require, sha

SCHEMA = 6
MODEL = "models/npc_units/neutral_specimens/neutral_specimen_01.vmdl"
WEAK = 377425891
NORMAL = 1747206880


def windows(record, width, height, *, include_normal=True):
    eligible = {
        a["entity"]
        for a in record["actors"]
        if a["drawable"]
        and a["kind"] == "CNPC_TrooperNeutral"
        and a["team"] == 4
        and (a["token"] == WEAK or (include_normal and a["token"] == NORMAL))
        and a["model"] == MODEL
    }
    pad = width // 320
    for patch in record["color_patches"]:
        entity = patch["entity"]
        if entity not in eligible:
            continue
        x0, y0, x1, y1 = patch["bbox"]
        require(
            type(entity) is int
            and 0 < entity < 16384
            and 0 <= x0 < x1 <= width
            and 0 <= y0 < y1 <= height,
            "Invalid glass sample",
        )
        left, right = max(0, x0 - pad), min(width, x1 + pad)
        top, bottom = max(0, y0 - pad), min(height, y1 + pad)
        yield entity, (left, top, right, bottom)


def save(folder, record, width, frames):
    height = len(frames[0]) // (4 * width)
    samples = []
    for entity, (left, top, right, bottom) in windows(record, width, height):
        path = folder / f"glass-{entity}.rgba"
        with path.open("xb") as out:
            for frame in frames:
                for y in range(top, bottom):
                    out.write(frame[4 * (y * width + left) : 4 * (y * width + right)])
        samples.append({"entity": entity, "sha256": sha(path)})
    if samples:
        record.update(schema=SCHEMA, glass=samples)


def verify(folder, record, receipt):
    glass = record.get("glass")
    require(
        receipt["source"]["build"] in extended_builds()
        and isinstance(glass, list)
        and glass,
        "Missing glass evidence or unsupported build",
    )
    width, height = receipt["width"], receipt["height"]
    clips = list(windows(record, width, height))
    if len(clips) != len(glass):
        clips = windows(record, width, height, include_normal=False)
    expected = set()
    for sample, (entity, (x0, y0, x1, y1)) in zip(glass, clips, strict=True):
        path = folder / f"glass-{entity}.rgba"
        expected.add(path)
        require(
            not path.is_symlink()
            and path.is_file()
            and path.stat().st_size == (x1 - x0) * (y1 - y0) * 4 * len(record["passes"])
            and sample == {"entity": entity, "sha256": sha(path)},
            "Mismatched glass evidence",
        )
    require(expected == set(folder.glob("glass-*.rgba")), "Extra glass sample")
