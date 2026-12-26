"""Run a 6965 smoke test using the two recordings in example.json on Windows."""

import argparse
import time
from dataclasses import replace
from pathlib import Path

import library as lib
from player import Session, View, move


def verify(player, view, root, name):
    start = time.perf_counter()
    meta, image = player.draw(view)
    lib.require(meta["tick"] == view.tick and meta["checks"] > 0, "Incorrect timeline")
    lib.atomic(root / f"{name}.png", image)
    lib.save(root / f"{name}.json", meta)
    print(
        "FRAME",
        name,
        meta["tick"],
        meta["sequence"],
        meta["camera"][:5],
        len(meta["objects"] or []),
        round(time.perf_counter() - start, 3),
        flush=True,
    )
    return meta


def exercise(root, tests):
    session = Session()
    root.mkdir(parents=True)
    try:
        if "roam" in tests:
            base = View(
                160831735,
                23685,
                52,
                boxes=False,
                pose=(-7570.125, -989.53125, 286.375, 27.5625, 157.5, 0),
            )
            changed = move(base.pose, "d")
            for i, v in enumerate(
                [
                    base,
                    replace(base, pose=changed),
                    replace(base, pose=move(changed, "Right")),
                    replace(base, pose=move(changed, "Right"), tick=23693),
                    replace(base, pose=changed, tick=23701),
                    replace(base, pose=changed, tick=23701, boxes=True),
                ]
            ):
                meta = verify(session, v, root, f"free-{i}")
                lib.require(meta["sequence"] == i + 1, "Camera restarted")
            step = replace(base, pose=move(changed, "w"), tick=23702)
            meta = verify(session, step, root, "single-step")
            lib.require(meta["camera"][:3] != list(base.pose[:3]), "Position was reset")
        if "follow" in tests:
            base = View(160831735, 23680, 15, boxes=True)
            for i in range(3):
                meta = verify(
                    session, replace(base, tick=base.tick + i), root, f"follow-{i}"
                )
                lib.require(
                    meta["sequence"] == i + 1
                    and any(o["class"] == "hero_15" for o in meta["objects"]),
                    "Missing followed hero",
                )
        if "watcher" in tests:
            meta = verify(
                session,
                View(160831926, 37120, 76, mode="hidden", width=1280),
                root,
                "library",
            )
            mapping = {o["id"]: o for o in meta["objects"]}
            lib.require(
                set(mapping) == {3296, 3299, 3300, 3301}
                and mapping[3296]["class"] == "neutral_library_watcher"
                and mapping[3296]["bbox"] == [586, 326, 628, 394]
                and mapping[3296]["pixels"] == 811
                and all(
                    mapping[i]["class"] == "neutral_bookmoth"
                    for i in (3299, 3300, 3301)
                ),
                "Library visibility changed",
            )
    finally:
        session.close()
    print("PASS", tests, flush=True)


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("out", type=Path)
    p.add_argument("tests", choices=("roam", "follow", "watcher"), nargs="+")
    args = p.parse_args()
    exercise(args.out, args.tests)
