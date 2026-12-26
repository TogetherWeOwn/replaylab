import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

from client_plan import ViewRejected
from hero_batch import compare_depth, render
from hero_worker import FollowProbe, shots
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
    def test_isolated_pair_starts_hidden_and_rechecks_both_draws(self):
        from types import SimpleNamespace

        actor = next(shots(job()))
        seen = []
        p = SimpleNamespace(runtime=None)
        probe = FollowProbe(actor, 8, None, "both", lambda: None)
        states = [{"tick": 12}] * 4
        depths = [b"a", b"a", b"b", b"b"]
        with (
            patch("hero_worker.read_depth", side_effect=depths),
            patch("hero_worker.show"),
        ):
            for step in probe.steps():
                probe.begin(p, step)
                hidden = bool(probe.hidden)
                probe.restore(p)
                if probe.sampled(step):
                    seen.append(hidden)
                    probe.measure(p, step, states[len(seen) - 1], bytes([step]))
        self.assertEqual(seen, [True, True, False, False])
        self.assertEqual(
            probe.captures,
            {"hidden": (bytes([16]), b"a"), "visible": (bytes([32]), b"b")},
        )

    def test_isolated_pair_rejects_camera_drift_and_unstable_depth(self):
        from types import SimpleNamespace

        p = SimpleNamespace(runtime=None)
        for last, depth in ((13, b"b"), (12, b"c")):
            probe = FollowProbe(next(shots(job())), 8, None, "both", lambda: None)
            with patch("hero_worker.read_depth", side_effect=[b"a", b"a", b"b", depth]):
                for step in (16, 24, 32):
                    probe.measure(p, step, {"tick": 12}, b"frame")
                with self.assertRaises(ViewRejected):
                    probe.measure(p, 40, {"tick": last}, b"frame")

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
