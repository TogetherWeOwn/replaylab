"""Client-independent checks of preview geometry, camera requests and the replay timeline."""

import json
import tempfile
import unittest
from dataclasses import replace
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

import library as lib
from overlay import category, identify, unit_token
from player import View, move, track


def actor(n, team=4, hero=None, token=None):
    return SimpleNamespace(entity=n, team=team, hero=hero, token=token, model=None)


class OverlayTests(unittest.TestCase):
    def setUp(self):
        self.actors = [
            actor(3296, token=3994354271),
            actor(5, team=3, hero=52),
            actor(3295, token=unit_token("neutral_library_weak")),
        ]
        self.a = {2, 12}
        self.b = {20, 21, 24}
        all_pixels = self.a | self.b
        self.codes = [
            set(),
            all_pixels,
            self.a,
            self.b,
            self.b,
            self.a,
            all_pixels,
            set(),
        ]

    def test_native_tokens(self):
        self.assertEqual(unit_token("trooper_normal"), 1773848083)
        self.assertEqual(category(self.actors[0]), "neutral_library_watcher")
        self.assertEqual(category(self.actors[2]), "neutral_bookmoth")
        self.assertEqual(
            category(actor(9, 3, token=1773848083)), "trooper_ranged_sapphire"
        )
        self.assertIsNone(category(actor(9, 4, token=1773848083)))
        self.assertIsNone(category(actor(1, token=17)))

    def test_only_visible_bodies(self):
        records = identify(self.codes, self.actors, 10, 3)
        self.assertEqual(
            [(o["id"], o["bbox"], o["pixels"]) for o in records],
            [(3296, [2, 0, 3, 2], 2), (5, [0, 2, 5, 3], 3)],
        )

    def test_corrupted_codes(self):
        for index, bad in (
            (0, {3}),
            (1, {2}),
            (2, self.a | {21}),
            (4, set()),
            (6, set()),
            (7, self.b),
        ):
            changed = list(self.codes)
            changed[index] = bad
            with self.subTest(index=index), self.assertRaises(ValueError):
                identify(changed, self.actors, 10, 3)
        with self.assertRaises(ValueError):
            identify(self.codes, self.actors, 10, 2)


class PlayerTests(unittest.TestCase):
    def test_reuse(self):
        v = View(20, 99, 15)
        self.assertTrue(replace(v, tick=100).follows(v))
        self.assertTrue(replace(v, tick=227).follows(v))
        for change in (
            {"tick": 98},
            {"tick": 99},
            {"tick": 228},
            {"tick": 100, "hero": 5},
            {"tick": 100, "build": "777"},
            {"tick": 100, "width": 1280},
            {"tick": 100, "match": 8},
            {"pose": (1.0, 2.0, 3.0, 4.0, 5.0, 0.0)},
        ):
            self.assertFalse(replace(v, **change).follows(v))
        v = replace(v, pose=(1.0, 2.0, 3.0, 4.0, 5.0, 0.0))
        self.assertTrue(replace(v, pose=move(v.pose, "a")).follows(v))
        self.assertTrue(replace(v, tick=100).follows(v))
        self.assertFalse(replace(v, tick=98).follows(v))

    def test_free_camera(self):
        pose = (0.0, 0.0, 0.0, 0.0, 0.0, 0.0)
        for direction, undo in (
            ("w", "s"),
            ("a", "d"),
            ("e", "q"),
            ("Left", "Right"),
            ("Up", "Down"),
        ):
            moved = move(pose, direction)
            self.assertNotEqual(pose, moved)
            self.assertEqual(pose, move(moved, undo))
        self.assertEqual(move(pose, "w")[:3], (40.0, 0.0, 0.0))
        self.assertEqual(move((1, 2, 3, 88, 179, 0), "Down")[3], 89)
        self.assertEqual(move((1, 2, 3, 88, 179, 0), "Left")[4], -176)

    def test_tick_gaps(self):
        with (
            tempfile.TemporaryDirectory() as tmp,
            patch.object(lib, "STORE", Path(tmp)),
        ):
            folder = Path(tmp) / "tracks"
            folder.mkdir()
            path = folder / "20.jsonl"
            r = {"client": 123, "sha256": "abc"}
            h = {
                "client": 123,
                "match": 20,
                "recording": "abc",
                "stride": 1,
                "offset": 0,
            }
            rows = [h, {"tick": 9}, {"tick": 101}]
            path.write_bytes(
                b"".join(json.dumps(line).encode() + b"\r\n" for line in rows)
            )
            header, lookup = track(20, r)
            self.assertEqual(header, h)
            self.assertEqual(lookup(101), rows[-1])
            with self.assertRaises(ValueError):
                lookup(10)
            with self.assertRaises(ValueError):
                track(20, {**r, "sha256": "xyz"})


if __name__ == "__main__":
    unittest.main()
