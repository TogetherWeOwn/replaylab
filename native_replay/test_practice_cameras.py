import unittest

from practice_cameras import plan, transfer, verify_pair
from practice_plan import Practice
from test_practice import roster


def sample():
    return {
        "hero": 1,
        "client": 6965,
        "entity": 150,
        "match": 189,
        "tick": 300,
        "team": 2,
        "serial": 112,
        "engine_tick": 420,
        "origin": [100, 100, 10],
        "camera": [0, 130, 110, -8, 2, 0, 106.26],
        "eye": [355, 359],
    }


class CameraTests(unittest.TestCase):
    def setUp(self):
        rows = [roster(t) for t in range(256, 513)]
        for row in rows:
            row["players"][6]["origin"] = [550, 10, 47]
        self.practice = Practice(
            {"version": 6965, "build": 27678042}, "hash", 66, 512, rows, "a", "b"
        )
        self.dist = {
            "schema": 1,
            "source": "camera",
            "matches": {"189": 1},
            "examples": [sample()],
        }
        self.hero = {
            "entity": 90,
            "serial": 0,
            "hero": 1,
            "team": 2,
            "origin": [0, 0, 47],
            "eye": [0, 0],
        }
        self.frame = {"tick": 264, "engine_tick": 330, "heroes": [self.hero]}
        self.aim = {"recording": "hash", "frames": [self.frame]}

    def test_rotate_the_offset_and_preserve_aim_residual_across_zero(self):
        result = transfer(sample(), [400, 180, 15], [2, 89])
        for a, b in zip(result, [370, 80, 115, -1, 92], strict=True):
            self.assertAlmostEqual(a, b)

    def test_one_candidate_per_second_with_recorded_reference_and_target_aim(self):
        self.aim["frames"].append(self.frame | {"tick": 280, "engine_tick": 346})
        views = plan(self.practice, self.aim, self.dist)
        self.assertEqual(len(views), 1)
        self.assertEqual(views[0]["players"], [90, 96])
        self.assertEqual(views[0]["reference"], sample())
        self.assertEqual(views[0]["eye"], [0, 0])
        self.assertEqual(views[0]["pose"][3:], [-3, 3])

    def test_reject_aim_only_wrong_build_and_missing_camera(self):
        for dist in [
            self.dist | {"source": "eye"},
            self.dist | {"examples": []},
            self.dist | {"examples": [sample() | {"client": 6957}]},
            self.dist
            | {
                "examples": [
                    sample() | {"camera": [1, 2, float("nan"), 0, 0, 0, 106.26]}
                ]
            },
        ]:
            with self.assertRaises(ValueError):
                plan(self.practice, self.aim, dist)

    def test_changing_digest_clock_or_observer_identity_blocks_transfer(self):
        for aim in [
            self.aim | {"recording": "other"},
            self.aim | {"frames": [self.frame | {"engine_tick": 331}]},
            self.aim
            | {"frames": [self.frame | {"heroes": [self.hero | {"serial": 5}]}]},
        ]:
            with self.assertRaises(ValueError):
                plan(self.practice, aim, self.dist)

    def test_filter_incompatible_pose_and_absent_opponent(self):
        for edit in [
            {"hero": 88},
            {"camera": [0, 130, 110, -8, 2, 0, 93]},
            {"camera": [0, 130, 110, -8, 2, 1, 106.26]},
            {"origin": [100, 100, 1700]},
            {"eye": [80, 0]},
        ]:
            dist = self.dist | {"examples": [sample() | edit, sample() | {"hero": 123}]}
            self.assertEqual(plan(self.practice, self.aim, dist), [])
        for row in self.practice.samples:
            row["players"][6]["team"] = 2
        self.assertEqual(plan(self.practice, self.aim, self.dist), [])

    def test_repeat_must_match_visibility_fov_tick_and_pose(self):
        v = plan(self.practice, self.aim, self.dist)[0]
        camera = v["pose"] + [0, 106.26]
        f = {"tick": v["tick"], "camera": camera}
        a = {"frame": f, "visibility_sha256": "7" * 64, "labels_produced": False}
        verify_pair([a, a], v)
        for b in [
            a | {"visibility_sha256": "8" * 64},
            a | {"frame": f | {"tick": 267}},
            a | {"frame": f | {"camera": camera[:6] + [91]}},
            a | {"frame": f | {"camera": [37] + camera[1:]}},
        ]:
            with self.assertRaises(ValueError):
                verify_pair([a, b], v)
