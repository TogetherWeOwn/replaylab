"""Practice recording integrity. The fixtures never reach the native client."""

import copy
import json
import struct
import tempfile
import unittest
from dataclasses import replace
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

from engine_host import sha

from client_plan import header, inspect_recording, module_catalog
from play import publish
from practice_config import (
    CAPTURE,
    GLOW_SETTINGS,
    PROFILES,
    UNAVAILABLE,
    without_spectator_glow,
)
from practice_plan import (
    Practice,
    load_practice,
    recording_for,
    seconds_ok,
    subject,
    validate_audit,
    validate_sample,
)


class ReplayDisplay(unittest.TestCase):
    def setUp(self):
        variables = self.enterContext(patch("practice_config._Variables")).return_value
        self.state = dict.fromkeys(GLOW_SETTINGS, False)
        variables.current.side_effect = self.state.get
        variables.set_value.side_effect = lambda name, v: self.state.update(
            {name: bool(v)}
        )
        self.variables = variables

    def test_normal_exit_and_capture_errors_restore_the_previous_switches(self):
        for previous in (False, True):
            self.state[GLOW_SETTINGS[0]] = previous
            before = self.state.copy()
            with without_spectator_glow(None) as check:
                check()
                self.assertTrue(all(self.state.values()))
            self.assertEqual(self.state, before)
            with self.assertRaises(RuntimeError), without_spectator_glow(None):
                raise RuntimeError("interrupted")
            self.assertEqual(self.state, before)

    def test_missing_or_changed_second_switch_restores_the_first(self):
        for bad in (None, 0, 1):
            self.state[GLOW_SETTINGS[1]] = bad
            with self.assertRaises(ValueError), without_spectator_glow(None):
                self.fail("unsupported setting reached capture")
            self.assertIs(self.state[GLOW_SETTINGS[0]], False)

    def test_engine_reset_and_ignored_setting_stop_capture(self):
        with self.assertRaises(ValueError), without_spectator_glow(None) as check:
            self.state[GLOW_SETTINGS[0]] = False
            check()
            self.fail("reset went unnoticed")
        self.assertFalse(any(self.state.values()))
        self.variables.set_value.side_effect = None
        with self.assertRaises(ValueError), without_spectator_glow(None):
            self.fail("rejected setting reached capture")


def u32(v):
    encoded = bytearray()
    while v > 127:
        encoded.append((v & 127) | 128)
        v >>= 7
    return bytes(encoded) + bytes([v])


def record(tag, tick, payload):
    return u32(tag) + u32(tick & 0xFFFFFFFF) + u32(len(payload)) + payload


HEADER = (
    b"\x0a\x08PBDEMS2\0\x10"
    + b"\xff" * 9
    + b"\x01\x2a\x0adl_midtown\x32\x0aD:\\citadel\x48\x01\x5a\x0cvalve_demo_2\x78\x42"
)


def practice_file(count=512, groups=2):
    data = bytearray(b"PBDEMS2\0" + bytes(8))
    data += record(1, -1, HEADER)
    data += record(8, -1, b"F") * 10
    data += record(18, -1, b"G") * groups
    data += record(3, -1, b"")
    for t in range(1, count + 1):
        data += record(7, t, b"P")
        if t == 1:
            data += record(13, t, b"S")
    data += record(0, count, b"")
    spawn = len(data)
    data += record(15, count, b"G")
    struct.pack_into("<II", data, 8, len(data), spawn)
    data += record(2, count, b"I")
    return data


def roster(t):
    return {
        "tick": t,
        "server_tick": 66 + t,
        "players": [
            {
                "entity": 90 + i,
                "serial": 0x5C00 + i,
                "hero_id": i + 1,
                "team": 2 + i // 6,
                "origin": [t * i, 13.0 * i, 47.0],
                "alive": True,
                "model_loaded": True,
            }
            for i in range(12)
        ],
    }


class PracticeTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.demo = self.root / "practice.dem"
        self.demo.write_bytes(practice_file())
        self.rows = [roster(t) for t in range(256, 513)]
        self.doc = {
            "tick_zero": 66,
            "replay_sha256": sha(self.demo),
            "samples": self.rows,
        }
        self.build = {"version": 6957, "build": 27653490}
        self.source = Practice(self.build, sha(self.demo), 66, 512, self.rows, "a", "b")

    def test_practice_header_cannot_claim_a_downloaded_match_or_wrong_clock(self):
        self.assertEqual(header(HEADER, 6957, local_tick=66), "dl_midtown")
        with self.assertRaises(ValueError):
            header(HEADER, 6957)
        with self.assertRaises(ValueError):
            header(HEADER, 6957, local_tick=67)
        for bad in (
            HEADER[:-1],
            HEADER + b"\x78\x42",
            HEADER.replace(b"dl_midtown", b"dl_XXXXXXX"),
            HEADER.replace(b"valve_demo_2", b"valve_demo_3"),
        ):
            with self.assertRaises(ValueError):
                header(bad, 6957, local_tick=66)

    def test_only_complete_local_packet_sequences_are_accepted(self):
        shot = self.source.request(280, None, None)
        self.assertEqual(recording_for(self.demo, self.source, shot).last_tick, 512)
        with self.assertRaises(ValueError):
            inspect_recording(self.demo, shot)
        with self.assertRaises(ValueError):
            recording_for(self.demo, self.source, replace(shot, match=1))
        for bad in [
            practice_file(511),
            practice_file(groups=1),
            practice_file(groups=3),
            practice_file() + b"\x01",
        ]:
            self.demo.write_bytes(bad)
            source = replace(self.source, digest=sha(self.demo))
            with self.assertRaises(ValueError):
                recording_for(self.demo, source, source.request(280, None, None))

    def test_server_ticks_own_the_roster_and_identity(self):
        self.assertEqual(validate_audit(self.doc, 8), (66, 512))
        sample = self.rows[0]
        self.assertEqual(subject(sample["players"][5]).serial, 5)
        for bad in [
            {"tick": 257},
            {"server_tick": 67},
            {"players": sample["players"][:-1]},
        ]:
            with self.assertRaises(ValueError):
                validate_sample(sample | bad, 66, 256)
        for bad in [
            {"entity": 91},
            {"entity": 16384},
            {"serial": -1},
            {"serial": 1 << 17},
            {"team": 3},
            {"hero_id": 0},
            {"alive": 1},
            {"model_loaded": "false"},
            {"origin": [1, 2, float("nan")]},
        ]:
            copy_row = copy.deepcopy(sample)
            copy_row["players"][0].update(bad)
            with self.assertRaises(ValueError):
                validate_sample(copy_row, 66, 256)
        with self.assertRaises(ValueError):
            validate_audit(self.doc, 9)
        self.rows[23] = self.rows[22]
        with self.assertRaises(ValueError):
            validate_audit(self.doc, 8)

    def test_reuse_with_the_same_low_ten_bits_still_fails(self):
        want = self.source.request(264, [90, 91], [4, 2, 7, -46, 179])
        self.assertIsNone(want.view)
        self.assertEqual(want.unit.origin, (264, 13, 47))
        self.assertEqual(want.hero.serial, 0)
        self.rows[8]["players"][0]["serial"] += 1024
        with self.assertRaises(ValueError):
            self.source.request(264, [90, 91], None)

    def test_changing_and_fixed_positions_report_all_matching_ticks(self):
        from practice_plan import audit_summary

        shot = self.source.request(264, [90, 91], None)
        frame = {
            "subjects": [
                {"scene_origin": [0.0, 0.0, 47.0]},
                {"scene_origin": [258.0, 13.0, 47.0]},
            ]
        }
        report = audit_summary(self.source, shot, frame)
        a, b = report["scene_position_checks"]
        self.assertEqual(a["matching_origin_ticks"], list(range(256, 265)))
        self.assertEqual(b["matching_origin_ticks"], [258])
        frame["subjects"][1]["scene_origin"][0] = 258.125
        self.assertEqual(
            audit_summary(self.source, shot, frame)["scene_position_checks"][1][
                "matching_origin_ticks"
            ],
            [],
        )

    def test_camera_sequence_preserves_tick_order_and_subjects(self):
        opts = SimpleNamespace(
            tick=264,
            players=[90, 91],
            camera=[10, 11, 12, 13, 14],
            measure=True,
            also_view=[],
        )
        self.assertEqual(list(self.source.views(opts)), ["."])
        opts.also_view = [
            ["92", "93", "20", "21", "22", "23", "24"],
            ["90", "91", "10", "11", "12", "13", "14"],
        ]
        views = self.source.views(opts)
        self.assertEqual(list(views), ["view-000", "view-001", "view-002"])
        a, b, again = views.values()
        self.assertEqual(a, again)
        self.assertEqual((b.tick, b.hero.entity, b.unit.entity), (264, 92, 93))
        self.assertEqual(b.pose, (20, 21, 22, 23, 24, 0))
        opts.measure = False
        with self.assertRaises(ValueError):
            self.source.views(opts)
        opts.measure = True
        for bad in (
            ["90", "90", "1", "2", "3", "4", "5"],
            ["90", "91", "nan", "2", "3", "4", "5"],
        ):
            opts.also_view[-1] = bad
            with self.assertRaises(ValueError):
                self.source.views(opts)

    def test_revisiting_a_pose_requires_matching_visibility(self):
        from practice import verify_views

        opts = SimpleNamespace(
            tick=264,
            players=[90, 91],
            camera=[10, 11, 12, 13, 14],
            measure=True,
            also_view=[
                ["90", "91", "20", "21", "22", "23", "24"],
                ["92", "93", "10", "11", "12", "13", "14"],
            ],
        )
        views = self.source.views(opts)
        root = self.root / "batch"
        root.mkdir()
        for name in views:
            (root / name).mkdir()
        reports = [
            {"visibility_sha256": v, "png_sha256": str(i)}
            for i, v in enumerate(["first", "other", "first"])
        ]
        with patch("practice.verify_result", side_effect=reports):
            self.assertEqual(len(verify_views(root, opts, self.source, views)), 3)
        reports[-1]["visibility_sha256"] = "shifted"
        with patch("practice.verify_result", side_effect=reports):
            with self.assertRaisesRegex(ValueError, "Repeated camera"):
                verify_views(root, opts, self.source, views)
        (root / "view-002").rename(root / "view-003")
        with self.assertRaisesRegex(ValueError, "Unexpected view"):
            verify_views(root, opts, self.source, views)

    def test_suggested_views_have_a_stable_order_and_valid_replay_subjects(self):
        from practice_angles import select_views

        shots = select_views(self.source, 4)
        self.assertEqual(len({s.tick for s in shots}), 4)
        self.assertEqual(select_views(self.source, 2), shots[:2])
        for shot in shots:
            players = [shot.hero.entity, shot.unit.entity]
            self.assertEqual(
                self.source.request(shot.tick, players, list(shot.pose[:5])), shot
            )
        for row in self.rows:
            row["players"].reverse()
        self.assertEqual(select_views(self.source, 4), shots)

    def test_selection_rejects_recycled_slots_and_ineligible_players(self):
        from practice_angles import select_views

        for row in self.rows:
            for player in row["players"]:
                if player["entity"] not in (95, 96):
                    player["model_loaded"] = False
        picked = select_views(self.source, 1)
        self.assertEqual(len(picked), 1)
        self.assertEqual({picked[0].hero.entity, picked[0].unit.entity}, {95, 96})
        for row in self.rows:
            row["players"][5]["serial"] += row["tick"]
        self.assertEqual(select_views(self.source, 3), [])
        for row in self.rows:
            row["players"][5]["serial"] -= row["tick"]
            row["players"][5]["alive"] = False
        self.assertEqual(select_views(self.source, 3), [])

    def render_options(self):
        return SimpleNamespace(
            command="render",
            match=self.root,
            demo=self.demo,
            output=self.root / "output",
            game=self.root,
            width=1280,
            tick=None,
            pick=2,
            side="suggested",
            tilt=0.0,
            no_spectator_glow=False,
            players=None,
            camera=None,
            also_view=[],
            measure=True,
        )

    def single_report(self, tick):
        return {
            ".": {
                "frame": {"tick": tick},
                "index": {"practice": {}},
                "use": "review_only",
            }
        }

    def test_ranked_render_passes_the_exact_selected_view_to_the_worker(self):
        from practice import run
        from practice_angles import select_views

        opts = self.render_options()
        expected = select_views(self.source, 2)[1]
        with (
            patch("practice.load_practice", return_value=self.source),
            patch("practice.publish") as publish,
        ):
            publish.return_value = self.single_report(expected.tick)
            run(opts)
            args = publish.call_args.args[2]
            self.assertEqual(args[args.index("--tick") + 1], str(expected.tick))
            start = args.index("--players") + 1
            self.assertEqual(
                list(map(int, args[start : start + 2])),
                [expected.hero.entity, expected.unit.entity],
            )
            start = args.index("--camera") + 1
            self.assertEqual(
                tuple(map(float, args[start : start + 5])), expected.pose[:5]
            )
            self.assertIn("--measure", args)
            self.assertNotIn("--no-spectator-glow", args)
            for conflict in (
                {"pick": 0},
                {"pick": 9999},
                {"side": "both", "measure": False},
                {"tilt": 180},
                {"tilt": float("nan")},
                {"pick": None, "tick": 264, "side": "reverse"},
                {"pick": None, "tick": 264, "tilt": 5},
                {"no_spectator_glow": True},
                {"camera": [1, 2, 3, 4, 5]},
                {"players": [90, 91]},
                {"also_view": [["90", "91", "1", "2", "3", "4", "5"]]},
            ):
                with self.assertRaises(ValueError):
                    run(SimpleNamespace(**(vars(opts) | conflict)))
            publish.assert_called_once()
            self.source.build.update(version=6961, build=27669078)
            opts.no_spectator_glow = True
            with patch("practice.recording_for"):
                run(opts)
                self.assertIn("--no-spectator-glow", publish.call_args.args[2])
                self.source.build.update(version=6962)
                with self.assertRaises(ValueError):
                    run(opts)
                self.source.build.update(build=27671643)
                run(opts)
                self.assertIn("--no-spectator-glow", publish.call_args.args[2])
                opts.measure = False
                with self.assertRaises(ValueError):
                    run(opts)

    def test_reversing_a_ranked_view_keeps_time_and_rotates_about_the_pair(self):
        from practice import run
        from practice_angles import select_views

        opts = self.render_options()
        expected = select_views(self.source, opts.pick)[-1]
        with (
            patch("practice.load_practice", return_value=self.source),
            patch("practice.publish") as publish,
        ):
            publish.return_value = self.single_report(expected.tick)
            opts.side, opts.tilt = "reverse", -12.0
            run(opts)
            reverse = publish.call_args.args[2]
            start = reverse.index("--camera") + 1
            alt = tuple(map(float, reverse[start : start + 5]))
            self.assertEqual(reverse[reverse.index("--tick") + 1], str(expected.tick))
            self.assertNotIn("--also-view", reverse)
            players = self.source.sample(expected.tick - 8)["players"]
            pair = {expected.hero.entity, expected.unit.entity}
            for axis in (0, 1):
                total = sum(p["origin"][axis] for p in players if p["entity"] in pair)
                self.assertAlmostEqual(expected.pose[axis] + alt[axis], total)
            self.assertEqual(alt[2:4], (expected.pose[2], expected.pose[3] - 12))
            self.assertAlmostEqual((alt[4] - expected.pose[4]) % 360, 180)

            opts.side = "both"
            publish.return_value = {
                name: {"color_patches": []} for name in ("view-000", "view-001")
            }
            batch = run(opts)
            self.assertEqual(len(batch["frames"]), 2)
            both = publish.call_args.args[2]
            start = both.index("--also-view") + 1
            self.assertEqual(
                list(map(int, both[start : start + 2])),
                [expected.hero.entity, expected.unit.entity],
            )
            self.assertEqual(tuple(map(float, both[start + 2 : start + 7])), alt)
            front = both.index("--camera") + 1
            self.assertEqual(
                tuple(map(float, both[front : front + 5])),
                (*expected.pose[:3], alt[3], expected.pose[4]),
            )
            self.assertEqual(opts.also_view, [])

    def test_manual_views_reach_the_worker_in_the_requested_order(self):
        from practice import run

        opts = self.render_options()
        opts.pick, opts.tick = None, 300
        opts.players = [90, 91]
        opts.camera = [13, 17, 200, -2, 6]
        opts.also_view = [["92", "93", "8", "17.5", "70", "0", "180"]]
        with (
            patch("practice.load_practice", return_value=self.source),
            patch("practice.publish") as publish,
        ):
            publish.return_value = {
                name: {"color_patches": []} for name in ("view-000", "view-001")
            }
            batch = run(opts)
            self.assertEqual(len(batch["frames"]), 2)
            args = publish.call_args.args[2]
            start = args.index("--camera") + 1
            self.assertEqual(list(map(float, args[start : start + 5])), opts.camera)
            start = args.index("--also-view") + 1
            self.assertEqual(list(map(int, args[start : start + 2])), [92, 93])
            self.assertEqual(list(map(float, args[start + 2 :])), [8, 17.5, 70, 0, 180])

    def test_bad_camera_and_absent_subjects_are_not_silently_substituted(self):
        for tick, pair, camera in [
            (263, None, None),
            (512, None, None),
            (264, [90, 90], None),
            (264, [0, 91], None),
            (264, None, [1, 2, 3, float("nan"), 0]),
            (264, None, [0, 0, 0, 5, 0]),
        ]:
            with self.assertRaises(ValueError):
                self.source.request(tick, pair, camera)
        self.rows[0]["players"][1]["model_loaded"] = False
        with self.assertRaises(ValueError):
            self.source.request(264, [90, 91], None)
        self.assertNotIn(
            91,
            [
                self.source.request(264, None, None).hero.entity,
                self.source.request(264, None, None).unit.entity,
            ],
        )

    def test_receipt_rechecks_the_replay_inputs_and_audit(self):
        audit = self.root / "audit.json"
        audit.write_text(json.dumps(self.doc))
        receipt = self.root / "match.json"
        core, common, variants = module_catalog()
        modules = core | common | variants[0]["hashes"]
        match = {
            "schema": 1,
            "loaded_modules": modules,
            "source": "valve_local_practice",
            "seconds": 8,
            "tick_rate": 64,
            "packets": 512,
            "tick_zero": 66,
            "engine": self.build,
            "settings": {},
            "profiles": PROFILES,
            "unavailable": sorted(UNAVAILABLE),
            "recording_options": CAPTURE,
            "endpoint_checks": 29,
            "labels_produced": False,
            "map": "dl_midtown",
            "replay_sha256": sha(self.demo),
            "audit_sha256": sha(audit),
        }
        with (
            patch("client_plan.installed_variant", return_value=variants[0]["hashes"]),
            patch("practice_plan.build_identity", return_value=self.build),
            patch("practice_plan.practice_options", return_value={}),
        ):
            receipt.write_text(json.dumps(match))
            self.assertEqual(load_practice(self.root, self.root).digest, sha(self.demo))
            for bad in [
                {"schema": 9},
                {"source": "match"},
                {"packets": 511},
                {"labels_produced": True},
                {"engine": {}},
                {"audit_sha256": ""},
                {"tick_zero": 65},
                {"tick_rate": 32},
                {"endpoint_checks": 0},
                {"loaded_modules": modules | variants[1]["hashes"]},
                {"loaded_modules": modules | {"unverified": "1" * 64}},
                {
                    "loaded_modules": {
                        k: v for k, v in modules.items() if k != "navsystem"
                    }
                },
                {"unavailable": []},
                {"replay_sha256": ""},
                {"settings": {"tv_enable": 1}},
            ]:
                receipt.write_text(json.dumps(match | bad))
                with self.assertRaises(ValueError):
                    load_practice(self.root, self.root)
            receipt.write_text(json.dumps(match))
            self.demo.write_bytes(self.demo.read_bytes()[:-1])
            with self.assertRaises(ValueError):
                load_practice(self.root, self.root)
            self.demo.write_bytes(practice_file())
            audit.write_text("{}")
            with self.assertRaises(ValueError):
                load_practice(self.root, self.root)

    def test_rejects_bad_recording_length_even_if_the_hash_matches(self):
        for seconds in (True, 7, 301, 8.0):
            with self.assertRaises(ValueError):
                seconds_ok(seconds)
        for seconds in (64, 65, 180, 300):
            with self.assertRaises(ValueError):
                validate_audit(self.doc, seconds)

    def test_long_practice_requires_a_sample_at_every_tick_after_warmup(self):
        players = roster(256)["players"]
        rows = [
            {"players": players, "tick": t, "server_tick": 66 + t}
            for t in range(256, 19201)
        ]
        doc = self.doc | {"samples": rows}
        self.assertEqual(validate_audit(doc, 300), (66, 19200))
        rows[8000]["server_tick"] += 1
        with self.assertRaises(ValueError):
            validate_audit(doc, 300)
        rows[8000]["server_tick"] -= 1
        rows.pop()
        with self.assertRaises(ValueError):
            validate_audit(doc, 300)

    def test_recording_example_avoids_the_last_whole_second(self):
        from practice import verify_match

        opts = SimpleNamespace(game=self.root, seconds=8, output=self.root)
        with patch("practice.load_practice", return_value=self.source):
            report = verify_match(self.root, opts)
        self.assertEqual(report["packets"], 512)
        self.assertEqual(report["example_tick"], 464)
        self.assertEqual(self.source.request(448, None, None).tick, 448)

    def test_worker_stop_message_survives_a_changed_exit_code(self):
        def stopped(*args, cwd, **kwargs):
            (Path(cwd) / "offline-stop").touch()
            return SimpleNamespace(returncode=1)

        out = self.root / "stopped"
        with (
            patch("play.subprocess.run", side_effect=stopped),
            self.assertRaisesRegex(ValueError, "Offline check"),
        ):
            publish(out, self.root / "game", [], lambda p: self.fail())
        self.assertFalse(out.exists())

    def test_network_stop_and_verifier_failure_publish_nothing(self):
        out = self.root / "new"
        with (
            patch("play.subprocess.run", return_value=SimpleNamespace(returncode=51)),
            self.assertRaisesRegex(ValueError, "Offline check"),
        ):
            publish(out, self.root / "game", [], lambda p: None)
        self.assertFalse(out.exists())

        def invalid(stage):
            (stage / "practice.dem").write_bytes(b"partial")
            raise ValueError("bad replay")

        with (
            patch("play.subprocess.run", return_value=SimpleNamespace(returncode=0)),
            self.assertRaisesRegex(ValueError, "bad replay"),
        ):
            publish(out, self.root / "game", [], invalid)
        self.assertFalse(out.exists())
