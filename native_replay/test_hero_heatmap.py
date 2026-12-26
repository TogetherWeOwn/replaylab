import json
import tempfile
import unittest
from pathlib import Path

from hero_heatmap import aggregate, signed, svg, tracks
from test_hero_plan import frame, header


class HeatTests(unittest.TestCase):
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
