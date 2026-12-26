"""Compare Native ReplayLab captures by match, camera and instance. No game required."""

import argparse
import hashlib
import json
from pathlib import Path


def require(cond, why):
    if not cond:
        raise ValueError(why)


def read_run(root):
    data = json.loads((root / "render.json").read_bytes())
    require(data["schema"] == 1 and data["status"] == "native_review_only", "Unknown evidence type")
    rows = {}
    for frame in data["frames"]:
        n = frame["row"]
        require(type(n) is int and n >= 0 and n not in rows, "Duplicate or invalid row")
        surfaces = [("image", ".png"), ("mask", ".ids.png")]
        if "color_mask" in frame:
            surfaces.append(("color_mask", ".rgb-ids.png"))
        for field, suffix in surfaces:
            name = f"view-{n:04d}" + suffix
            require(frame[field] == name, "Unexpected path")
            require(
                hashlib.sha256((root / name).read_bytes()).hexdigest() == frame[field + "_sha256"],
                "Image or mask changed",
            )
        if "review_views" in frame:
            for size, checksum in frame["review_views"].items():
                require(size in ("320", "640"), "Unexpected review size")
                png = root / f"view-{n:04d}.{size}.png"
                require(
                    hashlib.sha256(png.read_bytes()).hexdigest() == checksum, "Review image changed"
                )
        rows[n] = frame
    require(rows, "No views")
    return data, rows


def compare(first, second):
    a, left = read_run(first)
    b, right = read_run(second)
    fields = (
        "source",
        "demo",
        "match_id",
        "queue_sha256",
        "study_sha256",
        "capture_size",
        "color",
        "profile",
    )
    require(
        all(a[key] == b[key] for key in fields), "Mismatched source, resolution or native profile"
    )
    for name in ("adapter", "lightmaps", "mounted"):
        require(a.get(name) == b.get(name), f"Different {name}")
    require(left.keys() == right.keys(), "Different camera selections")
    summaries = []
    for i, one in sorted(left.items()):
        two = right[i]
        require(one["view"] == two["view"], "Camera changed")

        def actors(row):
            return [
                tuple(
                    o[k]
                    for k in (
                        "instance",
                        "actor",
                        "model",
                        "mesh_group_mask",
                        "source",
                        "class",
                        "team",
                        "pixels",
                        "xyxy",
                    )
                )
                for o in row["actors"]
            ]

        na, nb = one["native"], two["native"]
        require(na.get("breakables") == nb.get("breakables"), "Breakable evidence changed")
        require(na.get("snow") == nb.get("snow"), "Winter surface changed")
        same = {
            k: na[k] == nb[k]
            for k in (
                "depth",
                "ids",
                "background_depth",
                "background_color",
                "color",
                "restored_depth",
                "restored_color",
            )
        }
        for field in ("channels", "restored_channels"):
            if field in na and field in nb:
                require(len(na[field]) == len(nb[field]) == 4, "Missing HDR channel hash")
                for c, letter in enumerate("rgba"):
                    same[field + "_" + letter] = na[field][c] == nb[field][c]
        if all("changed_pixels" in o for r in [one, two] for o in r["actors"]):

            def edges(frame):
                return [(o["changed_pixels"], o["changed_xyxy"]) for o in frame["actors"]]

            same.update(
                visible_edges=edges(one) == edges(two),
                color_outside=one["outside_color"] == two["outside_color"],
            )
        if "color_mask" in one or "color_mask" in two:
            require(
                "color_mask" in one and "color_mask" in two, "Missing independent color evidence"
            )
            same.update(
                color_mask=one["color_mask_sha256"] == two["color_mask_sha256"],
                independent_color=na["color_ids"] == nb["color_ids"],
                ambiguity=na["ambiguous_color"] == nb["ambiguous_color"],
                omitted_edges=[(o["omitted_pixels"], o["omitted_xyxy"]) for o in one["actors"]]
                == [(o["omitted_pixels"], o["omitted_xyxy"]) for o in two["actors"]],
                wrong_owner=one["wrong_owner"] == two["wrong_owner"],
            )
        same.update(
            review_views=one.get("review_views") == two.get("review_views"),
            holds=one["holds"] == two["holds"],
            actors=actors(one) == actors(two),
            mask=one["mask_sha256"] == two["mask_sha256"],
            rgb=one["image_sha256"] == two["image_sha256"],
        )
        bad = [k for k, v in same.items() if not v]
        summaries.append(
            dict(
                row=i,
                differences=bad,
                passes=[na["passes"], nb["passes"]],
                held=[one["holds"], two["holds"]],
                actors=len(one["actors"]),
                foreground=na["check"]["foreground"],
            )
        )
    return dict(
        match=a["match_id"],
        views=len(summaries),
        passes=[sum(r["passes"][n] for r in summaries) for n in (0, 1)],
        different=[r["row"] for r in summaries if r["differences"]],
        frames=summaries,
    )


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("first", type=Path)
    parser.add_argument("second", type=Path)
    args = parser.parse_args()
    result = compare(args.first, args.second)
    print(json.dumps(result, sort_keys=True))
    return int(bool(result["different"]))


if __name__ == "__main__":
    raise SystemExit(main())
