import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

from client_plan import ViewRejected
from hero_batch import compare_depth, render
from hero_worker import shots
from test_hero_plan import header, hero


def job():
    return dict(
        header=header(),
        width=640,
        visibility="both",
        events=[hero() | dict(tick=t, engine_tick=t + 50) for t in (12, 13)],
        installation=dict(build=27678042),
    )


class CaptureTests(unittest.TestCase):
    def test_one_worker_keeps_one_player(self):
        spec = job()
        self.assertEqual([x.hero_id for x in shots(spec)], [52, 52])
        for key in ("team", "serial", "entity", "hero"):
            spec = job()
            spec["events"][1][key] += 1
            with self.assertRaises(ValueError):
                list(shots(spec))

    def test_reversed_depth_and_stencil(self):
        def word(n):
            return n.to_bytes(4, "little")

        self.assertEqual(
            compare_depth(word(7) + word(9), word(3) + word(0xFF000009)), 1
        )
        for x in (7, 8, 0xFF000007):
            with self.assertRaises(ViewRejected):
                compare_depth(word(7), word(x))

    def test_retry_held_sequence_and_detect_damage(self):
        with tempfile.TemporaryDirectory() as tmp:
            out = Path(tmp)
            with patch("hero_batch.capture", side_effect=ViewRejected("missing view")):
                first = list(render(out, None, None, job()))
            self.assertEqual([r["status"] for _, r in first], ["held", "held"])
            with patch(
                "hero_batch.capture", side_effect=AssertionError("rendered again")
            ):
                self.assertEqual(first, list(render(out, None, None, job())))
                (first[1][0] / "review.json").write_text("{}")
                with self.assertRaisesRegex(ValueError, "Changed review"):
                    list(render(out, None, None, job()))

    def test_malformed_input_stops_whole_job(self):
        with tempfile.TemporaryDirectory() as tmp:
            out = Path(tmp)
            with patch("hero_batch.capture", side_effect=ValueError("broken input")):
                with self.assertRaisesRegex(ValueError, "broken input"):
                    list(render(out, None, None, job()))
            self.assertEqual(list(out.iterdir()), [])
