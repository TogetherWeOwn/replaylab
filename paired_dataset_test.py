"""Run with python -m unittest paired_dataset_test after a ReplayLab build."""
import json
import os
from pathlib import Path
import shutil
import struct
import subprocess
import tempfile
import unittest
import zlib

from paired_dataset import load, run, sha


def executable():
    if "REPLAYLAB_BIN" in os.environ:
        return os.environ["REPLAYLAB_BIN"]
    name = "replaylab.exe" if os.name == "nt" else "replaylab"
    for profile in ("debug", "release"):
        path = Path(__file__).parent / "target" / profile / name
        if path.is_file():
            return path
    return shutil.which(name)


def save(path, data):
    path.write_text(json.dumps(data) + "\n", encoding="utf-8")


def png(width, height):
    def block(tag, payload):
        return struct.pack(">I", len(payload)) + tag + payload + struct.pack(">I", zlib.crc32(tag + payload))
    header = struct.pack(">IIBBBBB", width, height, 8, 0, 0, 0, 0)
    return (b"\x89PNG\r\n\x1a\n" + block(b"IHDR", header) +
            block(b"IDAT", zlib.compress(bytes((width + 1) * height))) + block(b"IEND", b""))


class PairedArchive(unittest.TestCase):
    def setUp(self):
        self.lab = executable()
        if not self.lab:
            self.fail("Build ReplayLab or set REPLAYLAB_BIN to the compiled executable")
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.pin = self.root / "pin.json"
        self.manifest = self.root / "reviewed.json"
        self.out = self.root / "out"
        self.paths = [self.root / str(s) for s in (320, 640)]
        self.game = dict(build=11, client=1, revision=1, hashes={})
        self.source = self.root / "capture"
        self.source.mkdir()
        image = self.source / "frame.png"
        image.write_bytes(png(2560, 1440))
        digest = sha(image)
        extent = [2560, 1440]
        self.demo = "a" * 64
        definitions = "b" * 64
        requested = dict(mode="fly", identity="hero_1", tick=201, engine=401)
        shot = dict(source_hash=digest, requested=requested, row=0, before=dict(tick=1, engine=201),
                    arrived=dict(tick=201, engine=401), before_sha256="c" * 64, arrived_sha256="d" * 64)
        receipt = self.root / "receipt.json"
        save(receipt, dict(shots=[shot], match_id=3, demo_sha256=self.demo, state="pending_pixel_review"))
        save(self.source / "pending.json", dict(match_id=3, demo_sha256=self.demo, source=self.game,
             clock_proof=shot, requested=requested, source_hash=digest, png_hash=digest,
             view="clean", dimensions=extent, queue_row=0, reported_engine_tick=401,
             reported_demo_tick=201, reported_pose=[0] * 6, **{"from": 1}))
        clock = dict(frame_sha256=digest, receipt_sha256=sha(receipt), source_sha256=digest,
                     match_id=3, demo_sha256=self.demo, before_sha256="c" * 64, arrived_sha256="d" * 64,
                     engine_from=201, tick=201, engine=401, **{"from": 1})
        box = [128, 72, 1280, 720]
        actor = {"id": 5, "class": "hero_1"}
        common = dict(objects=[dict(actor, bbox=box, team=2, pixels=0)], group="match-3",
                      split="train", evidence="reviewed", view="fly")
        self.decision = dict(frame_sha256=digest, tick=201, disposition="verified_full_frame",
                             hud_view="inset_clear", reviewed_sizes=[320, 640],
                             actors=[dict(actor, bbox=box, disposition="visible")])
        self.origin = self.root / "decisions.json"
        save(self.origin, dict(match_id=3, demo_sha256=self.demo, split="train",
             unit_definition_sha256=definitions, decisions=[self.decision]))
        save(self.root / "evidence.json", dict(source=self.game, demo=self.demo, match_id=3,
             frames=[dict(frame_sha256=digest, tick=201, engine=401, dimensions=extent, pose=[0] * 6,
                          geometry_only=[actor], out_of_stream=[], queue_row=0, active_play=True,
                          **{"from": 1})]))
        sample = dict(common, hash=digest, image=str(image), reviewed_sizes=[320, 640],
                      origin=dict(file=str(self.origin), sha256=sha(self.origin)))
        save(self.manifest, dict(classes=["hero_1"], samples=[sample]))
        targets = Path(__file__).with_name("src").joinpath("targets.txt").read_text().splitlines()
        classes = ["hero_1", *targets]
        save(self.pin, classes)
        units = dict(scope="heroes_and_npcs", definition_sha256=definitions, game=self.game,
                     eligible=1, held=[], held_count=0, visual_classes={k: k for k in targets})
        windows = [dict(match_id=3, demo_sha256=self.demo, play=dict(start=1, end_exclusive=300))]
        for root, side in zip(self.paths, (320, 640)):
            img = root / "images/train/f000000.png"
            lab = root / "labels/train/f000000.txt"
            img.parent.mkdir(parents=True)
            lab.parent.mkdir(parents=True)
            img.write_bytes(png(side, side))
            shutil.copyfile(img, self.source / f"inset-{side}.png")
            lab.write_bytes(b"0 0.250000000 0.359375000 0.500000000 0.281250000\n")
            save(root / "audit.jsonl", dict(common, clock=clock, input=digest, id="f000000", size=side,
                 label_sha256=sha(lab), output=sha(img), origin_sha256=sha(self.origin), pooled=False,
                 hud_view="inset_clear", source_dimensions=extent, excluded_mask_ids={}, mask_sha256=None))
            save(root / "roster.json", dict(build=11, client=1, order=classes,
                 names={k: k for k in classes}, added=[]))
            save(root / "classes.json", classes)
            save(root / "npc-review.json", units)
            save(root / "stats.json", dict(verified_active_play=windows, size=side, frames=1,
                 instances=1, empty=0, match_splits={"3": "train"}, class_map_sha256=sha(root / "classes.json")))
            (root / "data.yaml").write_text(
                "path: " + json.dumps(root.resolve().as_posix()) +
                "\ntrain: images/train\nval: null\ntest: null\nnames:\n" +
                "".join(f"  {n}: {key}\n" for n, key in enumerate(classes)), encoding="utf-8")

    def audit(self):
        return run(self.lab, self.manifest, self.pin, self.out, self.paths, 1)

    def rejected(self):
        with self.assertRaises((ValueError, subprocess.CalledProcessError)):
            self.audit()
        self.assertFalse(self.out.exists())

    def update_review(self):
        save(self.origin, dict(load(self.origin), decisions=[self.decision]))
        batch = load(self.manifest)
        batch["samples"][0]["origin"]["sha256"] = sha(self.origin)
        save(self.manifest, batch)
        for root in self.paths:
            path = root / "audit.jsonl"
            save(path, dict(load(path), origin_sha256=sha(self.origin)))

    def test_published_pair_is_readable_and_does_not_replace_existing_files(self):
        self.audit()
        report = load(self.out / "report.json")
        self.assertEqual(report["accepted"], 1)
        self.assertEqual(report["class_counts"], {"hero_1": 1})
        self.assertEqual(report["clock_check"], "saved_play_windows")
        for size in (320, 640):
            root = self.out / f"archive-1-{size}"
            r = json.loads(subprocess.check_output([self.lab, "stats", root, "--require-clock-proof"]))
            self.assertEqual((r["frames"], r["instances"], r["size"]), (1, 1, size))
        with self.assertRaises(ValueError):
            self.audit()
        self.assertEqual(load(self.out / "report.json"), report)

    def test_unconfirmed_hud_publishes_only_a_hold_report(self):
        self.decision["hud_view"] = "unconfirmed"
        self.update_review()
        for root in self.paths:
            path = root / "audit.jsonl"
            row = load(path)
            save(path, dict(row, hud_view="unconfirmed"))
            label = root / "labels/train/f000000.txt"
            label.write_bytes(b"0 0.275000000 0.373437500 0.450000000 0.253125000\n")
            save(path, dict(load(path), label_sha256=sha(label)))
        self.audit()
        self.assertEqual(list(self.out.iterdir()), [self.out / "report.json"])
        self.assertEqual(load(self.out / "report.json")["held"][0]["reasons"], ["hud_unconfirmed"])

    def test_incomplete_size_review(self):
        self.decision["reviewed_sizes"] = [640]
        self.update_review()
        self.rejected()

    def test_empty_confirmation_cannot_hide_a_visible_actor(self):
        self.decision["disposition"] = "verified_empty_frame"
        self.update_review()
        self.rejected()

    def test_review_omits_a_candidate(self):
        self.decision["actors"] = []
        self.update_review()
        self.rejected()

    def test_changed_clock_receipt(self):
        save(self.root / "receipt.json", {"shots": []})
        self.rejected()

    def test_wrong_png_for_reviewed_inset(self):
        (self.source / "inset-320.png").write_bytes(png(321, 321))
        self.rejected()

    def test_changed_origin_in_one_size(self):
        path = self.paths[0] / "audit.jsonl"
        save(path, dict(load(path), origin_sha256="e" * 64))
        self.rejected()

    def test_wrong_class_pin(self):
        save(self.pin, list(reversed(load(self.pin))))
        self.rejected()

    def test_changed_label_with_recomputed_hash(self):
        directory = self.paths[0]
        path = directory / "audit.jsonl"
        label = directory / "labels/train/f000000.txt"
        label.write_bytes(b"0 0.35 0.359375 0.5 0.28125\n")
        save(path, dict(load(path), label_sha256=sha(label)))
        self.rejected()

    def test_frames_cannot_switch_split_between_sizes(self):
        root = self.paths[1]
        for kind in ("labels", "images"):
            (root / kind / "train").rename(root / kind / "val")
        yaml = root / "data.yaml"
        yaml.write_text(yaml.read_text().replace("train: images/train", "train: null")
                        .replace("val: null", "val: images/val"))
        path = root / "audit.jsonl"
        save(path, dict(load(path), split="val"))
        stats = root / "stats.json"
        save(stats, dict(load(stats), match_splits={"3": "val"}))
        self.rejected()

    def test_changed_review_evidence(self):
        path = self.root / "evidence.json"
        event = load(path)
        event["frames"][0]["engine"] += 1
        save(path, event)
        self.rejected()

    def test_repeated_manifest_is_rejected(self):
        sources = self.root / "sources.json"
        save(sources, [self.manifest.name, self.manifest.name])
        self.manifest = sources
        self.rejected()

    def test_replay_window_is_exclusive(self):
        for root in self.paths:
            path = root / "stats.json"
            data = load(path)
            data["verified_active_play"][0]["play"]["end_exclusive"] = 201
            save(path, data)
        self.rejected()

    def test_untracked_research_input_cannot_replace_training_data(self):
        path = self.source / "pending.json"
        pending = load(path)
        pending["requested"]["research_only"] = True
        pending["clock_proof"]["requested"] = pending["requested"]
        save(path, pending)
        receipt = self.root / "receipt.json"
        save(receipt, dict(load(receipt), shots=[pending["clock_proof"]]))
        for root in self.paths:
            row = root / "audit.jsonl"
            data = load(row)
            data["clock"]["receipt_sha256"] = sha(receipt)
            save(row, data)
        self.rejected()

    def test_old_build_cannot_be_retagged(self):
        with self.assertRaises(ValueError):
            run(self.lab, self.manifest, self.pin, self.out, self.paths, 2)
        self.assertFalse(self.out.exists())


if __name__ == "__main__":
    unittest.main()
