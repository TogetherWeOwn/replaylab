import json
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from types import SimpleNamespace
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
                self.assertEqual(
                    lib.batch_program(
                        p, ["--share-scene", "--render-classes", "hero_1"]
                    ),
                    original,
                )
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

    def test_studio_objectives_need_a_compatible_renderer(self):
        with tempfile.TemporaryDirectory() as d:
            root = Path(d)
            original = root / "replaylab.exe"
            original.write_bytes(b"first")
            options = ["--extra-targets", "walker"]
            with patch.object(lib, "BIN", original):
                with self.assertRaisesRegex(ValueError, "replaylab-entities"):
                    lib.batch_program(root, options)
                extended = root / "replaylab-entities.exe"
                extended.write_bytes(b"objectives")
                self.assertEqual(lib.batch_program(root, options), extended)
                self.assertEqual(lib.batch_program(root, []), original)
                lib.save(root / "batch.json", {"producer_sha256": lib.sha(extended)})
                self.assertEqual(lib.batch_program(root, ["--resume"]), extended)

    def test_objective_selection_preserves_the_original_profile(self):
        old = ds.selected(["*"])
        self.assertEqual(old, lib.CLASSES)
        self.assertEqual(len(old), 63)
        self.assertEqual(ds.selected(["all"]), old + list(lib.EXTRA_CLASSES))
        self.assertEqual(set(old) & set(lib.EXTRA_CLASSES), set())
        self.assertEqual(
            ds.selected(["walker", "hero_1", "guardian_amber"]),
            ["hero_1", "guardian_amber", "walker"],
        )
        for bad in [["walker", "walker"], ["all", "walker"], ["unknown_class"]]:
            with self.assertRaises(ValueError):
                ds.check({"matches": [1], "classes": bad})

    def test_review_selection_is_separate_from_automatic_classes(self):
        for k in ("deadhead", "summon_bishop", "soul_ready"):
            with self.assertRaises(ValueError):
                ds.selected([k])
            job = ds.check({"matches": [1], "classes": [k, "walker"]})
            self.assertTrue(ds.needs_review(job))
            self.assertEqual(ds.requested(job["classes"]), ["walker", k])
            self.assertEqual(ds.capture_config(job)["classes"], ["walker"])
            self.assertEqual(ds.review_keys(job), [k, "walker"])
            self.assertEqual(job["classes"], [k, "walker"])
        self.assertEqual(ds.requested(["everything"]), lib.ENTITIES)
        self.assertEqual(len(set(lib.ENTITIES)), len(lib.ENTITIES))
        self.assertFalse(ds.needs_review({"classes": ["all"]}))
        for invalid in [["deadhead", "deadhead"], ["soul_ready", "unknown"]]:
            with self.assertRaises(ValueError):
                ds.check({"matches": [1], "classes": invalid})

    def test_filter_cli_requires_completed_review_before_walker_subset(self):
        with tempfile.TemporaryDirectory() as d:
            root = Path(d)
            source = root / "for-review"
            source.mkdir()
            image = root / "sample.png"
            image.write_bytes(b"synthetic frame")
            job = ds.check({"matches": [1], "classes": ["walker", "soul_ready"]})
            row = {"match": 1, "view": 0, "sha256": "review"}
            study = {
                "tick": 100,
                "camera": [0, 0, 0],
                "color_patches": [],
                "objects": [{"class": "walker", "bbox": [20, 30, 80, 90]}],
            }
            sample = (study, image, lib.sha(image), "mask")
            with patch.object(ds, "sample", return_value=(sample, None)):
                ds.export(
                    ds.capture_config(job), {}, {1: "demo"}, [(root, [row])], source
                )
            measured = root / "dataset"
            shutil.copytree(source, measured)
            marker = source / "review-classes.json"
            lib.save(marker, ds.requested(job["classes"]))
            output = root / "new" / "walker"

            def filter_walker(folder):
                return subprocess.run(
                    [
                        sys.executable,
                        Path(__file__).with_name("cli.py"),
                        "filter",
                        folder,
                        output,
                        "walker",
                        "--no-previews",
                    ],
                    capture_output=True,
                    text=True,
                )

            refused = filter_walker(source)
            self.assertNotEqual(refused.returncode, 0)
            self.assertIn("Annotate", refused.stderr)
            self.assertFalse(output.parent.exists())
            self.assertEqual(lib.read(marker), ["walker", "soul_ready"])
            completed = filter_walker(measured)
            self.assertEqual(completed.returncode, 0, completed.stderr)
            self.assertEqual(lib.read(output / "classes.json"), ["walker"])
            self.assertEqual(ds.verify(output)["boxes"], {"walker": 1})

    def test_batch_forwards_only_selected_objectives_and_refuses_a_changed_resume(self):
        source = {"build": 27678042, "client": 6965}
        config = ds.check(
            {"matches": [1], "classes": ["walker", "hero_1", "guardian_amber"]}
        )
        with tempfile.TemporaryDirectory() as d:
            root = Path(d)
            lib.save(root / "views.json", [{"tick": 100}])
            lib.save(root / "queue.json", {})

            def capture(command, folder, *args, **kwargs):
                self.assertEqual(command, "client-batch")
                if args == ("--resume",):
                    return
                extras = args[args.index("--extra-targets") + 1].split(",")
                self.assertEqual(extras, ["guardian_amber", "walker"])
                folder.mkdir()
                client = {"views": [0], "extra_targets": extras}
                lib.save(folder / "batch.json", {"client": client})
                lib.save(
                    folder / "summary.json",
                    {"matches": [1], "source": source, "views": [{"view": 0}]},
                )

            def run():
                return list(ds.batches(config, source, {1: "demo"}, root))

            with (
                patch.object(ds, "STORE", root),
                patch.object(ds, "plan_for", return_value=(root, [0])),
                patch.object(ds, "native", side_effect=capture) as native,
                patch.object(
                    ds.shutil,
                    "disk_usage",
                    return_value=SimpleNamespace(free=100 * 2**30),
                ),
            ):
                first = run()
                self.assertEqual(first, run())
                self.assertEqual(native.call_args.args[2:], ("--resume",))
                config["classes"] = ["guardian_amber"]
                with self.assertRaisesRegex(ValueError, "objective selection"):
                    run()
                self.assertEqual(native.call_count, 2)

    def test_event_only_jobs_capture_without_fight_plans_and_resume(self):
        for key, kind in (
            ("deadhead", "deadhead"),
            ("soul_ready", "orb"),
            ("soul_closed", "orb"),
        ):
            with self.subTest(key=key), tempfile.TemporaryDirectory() as d:
                root = Path(d)
                source = {"build": 27678042, "client": 6965}
                job = {
                    "matches": [17],
                    "validation": [17],
                    "classes": [key],
                    "start": 2000,
                    "stop": 3100,
                }

                def native(command, *args, **kwargs):
                    if command == "index":
                        args[1].mkdir()
                        return
                    self.assertEqual(command, "event-batch")
                    self.assertEqual(args[args.index("--kind") + 1], kind)
                    self.assertEqual("--before" in args, key == "soul_closed")
                    self.assertEqual(args[args.index("--start") + 1], 2000)
                    self.assertEqual(args[args.index("--render-classes") + 1], key)
                    folder = args[1]
                    capture = folder / "view-000000/capture"
                    capture.mkdir(parents=True)
                    (capture / "frame.png").write_bytes(b"synthetic clean capture")
                    target = {
                        "tick": 2304,
                        "engine": 2404,
                        "serial": 5,
                        "target": 12,
                        "identity": {
                            "soul_ready": "orb_window",
                            "soul_closed": "orb_closed",
                            "deadhead": "deadhead",
                        }[key],
                    }
                    unit = {"entity": 12, "serial": 5}
                    clocks = {"tick": 2304, "engine_tick": 2404}
                    lib.save(
                        capture / "frame.json",
                        {
                            "png_sha256": lib.sha(capture / "frame.png"),
                            "source": dict(
                                clocks,
                                **{
                                    "match": 17,
                                    "view": 0,
                                    "original": "demo",
                                    "recording": "demo",
                                    "unit": unit,
                                    "version": 6965,
                                    "build": 27678042,
                                },
                            ),
                            "frame": dict(clocks, subjects=[{}, unit]),
                        },
                    )
                    plan = {
                        "match_id": 17,
                        "source": source,
                        "demo": "demo",
                        "rows": [target],
                        "options": {"kind": kind, "before": key == "soul_closed"},
                        "render_classes": [key],
                    }
                    lib.save(folder / "event-plan.json", plan)
                    receipt = {
                        "requested": target,
                        "png_hash": lib.sha(capture / "frame.png"),
                        "match_id": 17,
                        "demo_sha256": "demo",
                        "reported_demo_tick": 2304,
                        "reported_engine_tick": 2404,
                        "evidence": {
                            "kind": "proposal",
                            "queue": lib.sha(folder / "event-plan.json"),
                            "capture": lib.sha(capture / "frame.json"),
                        },
                    }
                    row = {
                        "match": 17,
                        "view": 0,
                        "tick": 2304,
                        "status": "proposal",
                        "class": key,
                        "receipt": receipt,
                        "queue": lib.sha(folder / "event-plan.json"),
                    }
                    if "held" in folder.parts:
                        row = {
                            **row,
                            "status": "held",
                            "reason": "Unknown NPC #3267 serial 13",
                        }
                        del row["receipt"]
                        shutil.rmtree(capture)
                    lib.save(capture.parent / "result.json", row)
                    lib.save(
                        folder / "summary.json",
                        {
                            "matches": [17],
                            "source": source,
                            "demo": "demo",
                            "views": [row],
                        },
                    )

                with (
                    patch.object(ds, "STORE", root),
                    patch.object(ds, "resolve", return_value=(source, {17: "demo"})),
                    patch.object(ds, "doctor", return_value=(None, source)),
                    patch.object(ds, "native", side_effect=native) as worker,
                    patch.object(
                        ds, "plan_for", side_effect=AssertionError("fight plan")
                    ),
                ):
                    dest = root / "job"
                    report = ds.generate(job, dest)
                    self.assertEqual(report["proposals"], 1)
                    self.assertEqual(report["boxes"], {})
                    self.assertEqual(ds.generate(job, dest), report)
                    self.assertEqual(worker.call_count, 2)
                    failed = root / "held"
                    with self.assertRaisesRegex(ValueError, "No eligible captures"):
                        ds.generate(job, failed)
                    self.assertFalse((failed / "for-review").exists())
                    hold = json.loads((failed / "held.jsonl").read_text())
                    self.assertEqual(
                        (hold["class"], hold["reason"]),
                        (key, "Unknown NPC #3267 serial 13"),
                    )
                    review = dest / "for-review"
                    self.assertEqual(lib.read(review / "review-classes.json"), [key])
                    with patch.object(ds, "LIB", root / "library"):
                        replay = ds.LIB / "17" / "17.dem"
                        replay.parent.mkdir(parents=True)
                        replay.write_bytes(b"wrong replay")
                        with self.assertRaisesRegex(ValueError, "Local replay changed"):
                            ds.generate(job, dest)
                    manifest = review / "events.json"
                    rows = lib.read(manifest)
                    for field, value in [
                        ("tick", 2305),
                        ("recording", "wrong"),
                        ("serial", 6),
                        ("view", 1),
                    ]:
                        lib.save(manifest, [{**rows[0], field: value}])
                        with self.assertRaisesRegex(ValueError, "original recording"):
                            ds.generate(job, dest)
                    lib.save(manifest, rows)
                    incomplete = dict(rows[0])
                    del incomplete["view"]
                    for serial in [5, 6]:
                        lib.save(manifest, [{**incomplete, "serial": serial}])
                        with self.assertRaises(ValueError):
                            ds.generate(job, dest)
                    lib.save(manifest, rows)
                    extra = review / "events/val/extra.json"
                    extra.write_text("{}")
                    with self.assertRaisesRegex(ValueError, "Untracked event"):
                        ds.generate(job, dest)
                    extra.unlink()
                    image = next((review / "events/val").glob("*.png"))
                    raw_report = lib.read(review / "report.json")
                    lib.save(
                        review / "report.json",
                        {
                            k: v
                            for k, v in raw_report.items()
                            if k not in ("event_holds", "proposals")
                        },
                    )
                    manifest.unlink()
                    (review / "events").rename(root / "hidden")
                    with self.assertRaisesRegex(ValueError, "Event inventory"):
                        ds.generate(job, dest)
                    (root / "hidden").rename(review / "events")
                    lib.save(manifest, rows)
                    lib.save(review / "report.json", raw_report)
                    image.write_bytes(b"changed")
                    saved_report = lib.read(review / "report.json")
                    lib.save(
                        review / "report.json",
                        {k: v for k, v in saved_report.items() if k != "proposals"},
                    )
                    with self.assertRaisesRegex(ValueError, "Event inventory"):
                        ds.generate(job, dest)
                    lib.save(review / "report.json", saved_report)
                    with self.assertRaisesRegex(ValueError, "Changed event pair"):
                        ds.generate(job, dest)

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
