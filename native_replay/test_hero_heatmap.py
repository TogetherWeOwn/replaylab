import json
import tempfile
import unittest
from pathlib import Path

from engine_host import sha
from hero_heatmap import aggregate, captures, signed, svg, tracks
from test_hero_plan import frame, header, hero


class HeatTests(unittest.TestCase):
    def test_paired_frames_count_once_and_conflicts_stop_the_map(self):
        def batch(root, yaw=180, match_hash="a"):
            root.mkdir()
            plan = {
                "header": header() | {"recording": match_hash * 64},
                "visibility": "both",
            }
            (root / "batch.json").write_text(json.dumps(plan))
            for tick in (64, 128):
                entry = root / f"75-{tick}-{tick}"
                entry.mkdir()
                event = hero() | dict(tick=tick, engine_tick=tick + 50)
                job = plan | {"events": [event]}
                record = dict(
                    job=job, labels_produced=0, status="held", reason="no camera"
                )
                if tick == 64:
                    images = {}
                    for mode in ("hidden", "visible"):
                        path = entry / f"64-{mode}.png"
                        path.write_bytes(mode.encode())
                        images[mode] = sha(path)
                    camera = [120, 80, 90, 12, yaw, 0, 100]
                    item = dict(
                        frame=dict(camera=camera, tick=tick, engine_tick=tick + 50),
                        images=images,
                    )
                    record = dict(
                        job=job, labels_produced=0, status="review", frames=[item]
                    )
                (entry / "review.json").write_text(json.dumps(record))
                (entry / "seal.json").write_text(json.dumps(sha(entry / "review.json")))
            return root

        with tempfile.TemporaryDirectory() as tmp:
            p = Path(tmp)
            a, b = batch(p / "a"), batch(p / "b")
            data = aggregate(captures([a, b], 6965, 52, 2), "camera", 3, 1)
            self.assertEqual(data["samples"], 1)
            self.assertEqual(data["angle_weights"], [[180, 10, 1.0]])
            self.assertEqual(data["examples"][0]["eye"], [358.0, 359.0])
            self.assertEqual(list(captures([a], None, None, 3)), [])
            with self.assertRaisesRegex(ValueError, "Conflicting camera"):
                list(captures([a, batch(p / "c", 187)], None, None, None))
            with self.assertRaisesRegex(ValueError, "Different recordings"):
                list(captures([a, batch(p / "d", match_hash="b")], None, None, None))
            (b / "75-64-64/64-hidden.png").write_bytes(b"edited")
            with self.assertRaisesRegex(ValueError, "Image changed"):
                list(captures([a, b], None, None, None))

    def test_uniform_match_weight_and_angle_wrap(self):
        self.assertAlmostEqual(signed(359), -1)
        self.assertAlmostEqual(signed(180), -180)
        a = dict(
            match=7,
            client=6965,
            tick=11,
            hero=52,
            team=2,
            origin=[10.0, 10.0, 0.0],
            eye=[359, 359],
            entity=82,
        )
        b = a | dict(match=9, origin=[520, 10, 0], eye=[0, 180])
        inputs = [(7, [a, a | dict(tick=12, eye=[0, 1])]), (9, [b])]
        report = aggregate(inputs, "eye", 4, 111)
        self.assertEqual(report, aggregate(inputs, "eye", 4, 111))
        self.assertEqual([x["weight"] for x in report["cells"]], [0.5, 0.5])
        self.assertEqual(report["samples"], 3)
        self.assertEqual(len(report["examples"]), 3)
        self.assertAlmostEqual(signed(report["cells"][0]["yaw"]), 0)
        self.assertIn("Recorded aim", svg(report))
        self.assertTrue(all("camera" not in e for e in report["examples"]))

    def test_duplicate_matches_are_not_extra_evidence(self):
        with tempfile.TemporaryDirectory() as tmp:
            paths = []
            for i in [1, 2]:
                path = Path(tmp) / f"{i}.jsonl"
                path.write_text(
                    json.dumps(header()) + "\n" + json.dumps(frame(64)) + "\n"
                )
                paths.append(path)
            with self.assertRaises(ValueError):
                aggregate(tracks(paths, None, None, None), "eye", 3, 1)
