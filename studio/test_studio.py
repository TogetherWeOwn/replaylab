import json
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

import dataset as ds
import library as lib


class TestStudio(unittest.TestCase):
    def test_build_list_survives_an_unavailable_install_and_a_damaged_snapshot(self):
        source = {"build": 27678042, "client": 6965}
        with (
            tempfile.TemporaryDirectory() as d,
            patch.object(lib, "BUILDS", Path(d)),
            patch.object(lib, "doctor", side_effect=RuntimeError("Updating")),
        ):
            lib.save(Path(d) / "27678042/manifest.json", {"source": source})
            lib.save(Path(d) / "11/manifest.json", {"source": source})
            lib.save(Path(d) / "9/manifest.json", {})
            saved, problems = lib.builds()
            self.assertEqual(saved, {"27678042": source})
            self.assertEqual(len(problems), 3)
            self.assertIn("Updating", problems[0])

    def test_known_client_does_not_make_another_steam_build_compatible(self):
        self.assertEqual(lib.capture_profiles()[27678042], 6965)
        with (
            patch.object(
                ds, "doctor", return_value=(None, {"build": 1, "client": 6965})
            ),
            self.assertRaisesRegex(ValueError, "No renderer profile"),
        ):
            ds.resolve(ds.check({"matches": [123]}))

    def test_seek_a_large_review_and_reject_a_changed_row(self):
        with tempfile.TemporaryDirectory() as d:
            index = ds.ReviewIndex(Path(d))
            with index.path.open("wb") as stream:
                for i in range(10003):
                    row = {
                        "match": 2,
                        "split": "train",
                        "tick": i // 2,
                        "view": i,
                        "objects": [i],
                    }
                    raw = json.dumps(row).encode() + b"\r\n"
                    index.add(row, stream.tell(), raw)
                    stream.write(raw)
            self.assertEqual(len(index), 10003)
            self.assertNotEqual(index.entries[0][0], index.entries[1][0])
            self.assertIn("#10002", index.entries[10002][0])
            for i in (0, 10002, 89):
                self.assertEqual(index[i]["objects"], [i])
            with index.path.open("r+b") as stream:
                stream.write(b"[")
            with self.assertRaises(ValueError):
                _ = index[0]

    def test_require_the_selected_games_exact_target_catalogue(self):
        roster = {"names": dict.fromkeys(lib.CLASSES, "name"), "order": lib.CLASSES}
        with patch.object(lib, "native", return_value=json.dumps(roster)):
            self.assertEqual(lib.targets(), roster)
        for change in ({"order": lib.CLASSES[::-1]}, {"names": {}}):
            with (
                patch.object(lib, "native", return_value=json.dumps(roster | change)),
                self.assertRaises(ValueError),
            ):
                lib.targets()

    def test_resume_uses_the_same_renderer_even_with_a_new_build_alongside(self):
        with tempfile.TemporaryDirectory() as d:
            p = Path(d)
            original = p / "replaylab.exe"
            fast = p / "replaylab-batch.exe"
            original.write_bytes(b"first")
            fast.write_bytes(b"next")
            with patch.object(lib, "BIN", original):
                self.assertEqual(lib.batch_program(p, []), original)
                self.assertEqual(lib.batch_program(p, ["--share-scene"]), fast)
                current = p / "replaylab-studio.exe"
                current.write_bytes(b"latest")
                self.assertEqual(lib.batch_program(p, []), current)
                self.assertEqual(lib.batch_program(p, ["--share-scene"]), current)
                previous = p / "replaylab-previous.exe"
                previous.write_bytes(b"old-studio")
                for exe in (previous, current, fast, original):
                    lib.save(p / "batch.json", {"producer_sha256": lib.sha(exe)})
                    self.assertEqual(lib.batch_program(p, ["--resume"]), exe)
                original.write_bytes(b"changed")
                with self.assertRaises(ValueError):
                    lib.batch_program(p, ["--resume"])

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
