import json
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

import dataset as ds
import library as lib


class TestStudio(unittest.TestCase):
    def test_archive_preserves_stock_regional_packages_only(self):
        source = {"build": 27678042, "client": 6965}
        with tempfile.TemporaryDirectory() as d:
            game = Path(d) / "game"
            builds = Path(d) / "builds"
            stock = {
                "citadel/pak01_dir.vpk",
                "citadel_brazilian/pak01_dir.vpk",
                "citadel_brazilian/pak01_000.vpk",
                "citadel_ukrainian/pak01_dir.vpk",
                "citadel_lv/maps/ui/hero_prefabs/drifter.vpk",
            }
            extras = {
                "citadel_custom/pak01_dir.vpk",
                "citadel_brazilian/addons/pak01_dir.vpk",
                "citadel_brazilian/pak01_mod.vpk",
                "citadel_brazilian/pak01_001.vpk",
                "citadel_brazilian/cfg/user_settings.cfg",
                "citadel_lv/maps/ui/hero_prefabs/custom.vpk",
            }
            for name in stock | extras:
                path = game / name
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_bytes(name.encode())
            with (
                patch.object(lib, "BUILDS", builds),
                patch.object(lib, "doctor", return_value=(game, source)),
            ):
                lib.archive()
                saved = builds / "27678042/steamapps/common/Deadlock/game"
                files = {
                    f.relative_to(saved).as_posix()
                    for f in saved.rglob("*")
                    if f.is_file()
                }
                self.assertEqual(files, stock)
                package = "citadel_brazilian/pak01_dir.vpk"
                (game / package).write_bytes(b"updated")
                lib.archive()
                self.assertEqual((saved / package).read_bytes(), package.encode())
                (saved / package).write_bytes(b"damaged")
                with self.assertRaises(ValueError):
                    lib.verify_build("27678042")

    def test_archive_ignores_linked_regional_packages(self):
        with tempfile.TemporaryDirectory() as d:
            game = Path(d).resolve()
            source = game / "custom"
            source.mkdir()
            package = source / "pak01_dir.vpk"
            package.write_bytes(b"mod")
            (game / "citadel_italian").mkdir()
            try:
                (game / "citadel_french").symlink_to(source, target_is_directory=True)
                (game / "citadel_italian/pak01_dir.vpk").symlink_to(package)
            except OSError as error:
                self.skipTest(f"Cannot create test links here: {error}")
            self.assertEqual(list(lib.stock_files(game)), [])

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
