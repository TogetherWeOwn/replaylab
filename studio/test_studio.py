import tempfile
import unittest
from pathlib import Path

import dataset as ds
import library as lib


class TestStudio(unittest.TestCase):
    def test_exact_native_label(self):
        self.assertEqual(
            ds.label(28, [542, 302, 587, 375], 640),
            "28 0.441015625 0.483203125 0.035156250 0.057031250",
        )
        self.assertEqual(
            ds.label(0, [0, 0, 1280, 720], 1280),
            "0 0.500000000 0.500000000 1.000000000 1.000000000",
        )

    def test_effects(self):
        s = {
            "objects": [{"id": 79, "bbox": [316, 350, 627, 720]}],
            "ivy": [],
            "color_patches": [{"entity": 79, "bbox": [595, 435, 605, 494]}],
        }
        self.assertFalse(ds.hold(s))
        s["color_patches"][0]["bbox"][2] = 628
        self.assertTrue(ds.hold(s))
        s["color_patches"] = [{"entity": 3295, "bbox": [712, 335, 739, 364]}]
        self.assertTrue(ds.hold(s))
        s["color_patches"] = []
        s["ivy"] = [[79, 32]]
        self.assertTrue(ds.hold(s))

    def test_classes(self):
        self.assertIn("neutral_library_watcher", lib.CLASSES)
        self.assertEqual(
            ds.selected(["neutral_library_watcher", "neutral_bookmoth"]),
            ["neutral_bookmoth", "neutral_library_watcher"],
        )
        for bad in [["typo"], [], ["hero_1", "hero_1"], ["*", "hero_1"]]:
            with self.assertRaises(ValueError):
                ds.selected(bad)

    def test_unlimited_cameras(self):
        c = ds.check({"matches": [1], "max_views": 0, "min_gap": 0})
        views = [{"class": "hero_1", "zone": i % 5, "tick": i} for i in range(10003)]
        ids = ds.choose(views, c, 1)
        batches = list(ds.chunks(ids))
        self.assertEqual(
            sorted(i for batch in batches for i in batch), list(range(len(views)))
        )
        self.assertLessEqual(max(map(len, batches)), 32)
        self.assertEqual(len(ds.choose(views, c | {"max_views": 3}, 1)), 3)

    def test_take_different_moments_first(self):
        c = ds.check({"matches": [1], "max_views": 2, "min_gap": 0})
        views = [
            {"class": "hero_1", "zone": i, "tick": t}
            for i, t in enumerate([20, 20, 40])
        ]
        self.assertEqual(ds.choose(views, c, 1, [1, 2]), [1, 2])
        self.assertEqual(ds.choose(views, c | {"views": {"1": [0, 1]}}, 1), [0, 1])
        self.assertEqual(ds.choose(views, c | {"start": 21}, 1), [2])

    def test_split_conflicts(self):
        with self.assertRaises(ValueError):
            ds.check({"matches": [1, 2], "test": [1], "validation": [1]})
        for k, v in (
            ("classes", ["unknown"]),
            ("max_views", -1),
            ("size", 256),
            ("study_stride", 0),
            ("start", True),
        ):
            with self.assertRaises(ValueError):
                ds.check({"matches": [1], k: v})
        self.assertEqual(
            ds.split_for(ds.check({"matches": [1, 2], "validation": [2]}), 2), "val"
        )

    def test_invalid_replay(self):
        with tempfile.TemporaryDirectory() as d:
            p = Path(d) / "invalid.dem"
            p.write_bytes(b"PBDEMS2\0" + bytes(8) + b"\1\0\1\0citadel_v6965/citadel")
            with self.assertRaises(ValueError):
                lib.header(p)


if __name__ == "__main__":
    unittest.main()
