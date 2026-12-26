"""Exercise file and publication checks without Steam, a GPU or a Valve DLL."""

import hashlib
import json
import struct
import subprocess
import sys
import tempfile
import unittest
import zlib
from dataclasses import asdict, replace
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

from client_plan import (
    confirm_world,
    header,
    inspect_recording,
    module_catalog,
    sha,
    shot_for,
    steam_build,
)
from play import (
    camera_indices,
    needs_own_scene,
    public_views,
    run,
    verify_result,
    write_capture,
)

PREFIX = b"\x0a\x08PBDEMS2\0\x2a\x05start"
LEVEL = b"citadel_v6957/citadel"
HEADER = PREFIX + bytes([50, len(LEVEL)]) + LEVEL
SETUP = b"\xff\xff\xff\xff\x0f"


def save(path, payload):
    path.write_text(json.dumps(payload), encoding="utf-8")


class SharedScenes(unittest.TestCase):
    def setUp(self):
        self.options = SimpleNamespace(
            view=8,
            also=[0, 5],
            measure=True,
            no_spectator_glow=True,
            width=1280,
            rewrite=None,
            plan="plan",
            game="game",
            demo="recording",
        )

    def test_require_distinct_measured_original_views(self):
        self.assertEqual(camera_indices(self.options), (8, 0, 5))
        for key, value in (
            ("also", [8]),
            ("also", list(range(6))),
            ("also", [-1]),
            ("no_spectator_glow", False),
            ("width", 640),
            ("measure", False),
            ("rewrite", "other"),
        ):
            with self.subTest(key=key, value=value), self.assertRaises(ValueError):
                camera_indices(SimpleNamespace(**(vars(self.options) | {key: value})))

    @unittest.skipUnless(sys.platform == "win32", "Windows client inventory")
    def test_a_rear_camp_may_force_just_the_next_angle_to_restart(self):
        actor = SimpleNamespace(
            drawable=False,
            kind="CNPC_TrooperNeutral",
            token=2433738403,
            team=4,
            model="models/npc/neutral_drain_creature/neutral_drain_creature.vmdl",
            origin=(-2304, 2672, -43.96875),
        )
        self.assertFalse(needs_own_scene([actor], (640, 0, 0, 0, 0, 0)))
        self.assertTrue(needs_own_scene([actor], (-1930, 0, 0, 0, 0, 0)))
        actor.drawable = True
        self.assertFalse(needs_own_scene([actor], (-1930, 0, 0, 0, 0, 0)))

    def test_bind_each_camera_to_both_clocks_and_the_same_game(self):
        shot = {
            "match": 1,
            "original": "file",
            "recording": "file",
            "version": 6965,
            "build": 27678042,
            "tick": 100,
            "engine_tick": 200,
        }
        primary = SimpleNamespace(**shot)
        with patch("play.shot_for", return_value=primary):
            self.assertEqual(list(public_views(self.options)), ["8", "0", "5"])
        for key in shot:
            changed = SimpleNamespace(**(shot | {key: 0}))
            with (
                self.subTest(key=key),
                patch("play.shot_for", side_effect=[primary, primary, changed]),
                self.assertRaises(ValueError),
            ):
                public_views(self.options)


class PracticeWorld(unittest.TestCase):
    def test_require_the_installed_midtown_groups_in_order(self):
        root = ["dl_midtown"]
        current = root + ["maps/dl_midtown"] * 6
        confirm_world(current, practice=True, build=27678042)
        confirm_world(root, practice=True, build=27671643)
        with self.assertRaises(ValueError):
            confirm_world(current, practice=True, build=27671643)
        with self.assertRaises(ValueError):
            confirm_world(current, practice=False, build=27678042)
        for groups in (
            root,
            current[:-1],
            current + ["maps/dl_midtown"],
            current[:-1] + ["maps/other"],
            ["start", *current],
            current[::-1],
        ):
            with self.subTest(groups=groups), self.assertRaises(ValueError):
                confirm_world(groups, practice=True, build=27678042)


@unittest.skipUnless(sys.platform == "win32", "Windows worker")
class WorkerEndpoints(unittest.TestCase):
    def test_isolated_worker_rejects_an_own_loopback_endpoint(self):
        check = """
import socket, sys
sys.path.insert(0,sys.argv[1])
from client_start import Endpoints
from pathlib import Path
worker = Endpoints(Path(sys.argv[2]))
worker.check()
with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as own:
    own.bind(('127.0.0.1', 0))
    worker.check()
"""
        with tempfile.TemporaryDirectory() as tmp:
            marker = Path(tmp) / "offline-stop"
            result = subprocess.run(
                [
                    sys.executable,
                    "-I",
                    "-B",
                    "-c",
                    check,
                    str(Path(__file__).parent.resolve()),
                    str(marker),
                ],
                check=False,
                timeout=10,
            )
            self.assertEqual(result.returncode, 51)
            self.assertTrue(marker.exists())


class SteamCheck(unittest.TestCase):
    def test_require_the_installed_completed_release_in_the_selected_library(self):
        manifest = '"AppState"\n{\n"appid" "1422450"\n"installdir" "Deadlock"\n"StateFlags" "4"\n"buildid" "1"\n"TargetBuildID" "1"\n}'
        with tempfile.TemporaryDirectory() as d:
            root = Path(d)
            game = root / "common" / "Deadlock" / "game"
            file = root / "appmanifest_1422450.acf"
            file.write_text(manifest, encoding="utf-8-sig")
            self.assertEqual(steam_build(game), 1)
            for before, after in [
                ('"4"', '"6"'),
                ('ID" "1"', 'ID" "2"'),
                ("Deadlock", "another"),
                ("appid", "product"),
                ("1422450", "12"),
                ("buildid", "ignored"),
                ("}", '"StateFlags" "4"\n}'),
            ]:
                file.write_text(manifest.replace(before, after))
                with self.assertRaises(ValueError):
                    steam_build(game)


def sample():
    data = bytearray(b"PBDEMS2\0" + bytes(8))
    logical = hashlib.sha256()
    data += b"\x01" + SETUP + bytes([len(HEADER)]) + HEADER
    data += b"\x08" + SETUP + b"\x03\x1a\x01X"
    logical.update(struct.pack("<III", 8, 0xFFFFFFFF, 1) + b"X")
    data += b"\x03" + SETUP + b"\0"
    for tick in range(1, 13):
        data += bytes([7, tick, 3, 26, 1, tick])
        logical.update(struct.pack("<III", 7, tick, 1) + bytes([tick]))
        if tick == 1:
            offset = len(data)
            data += b"\x0d\x01\x01Z"
    data += b"\0\x0c\0"
    struct.pack_into("<II", data, 8, len(data) + 4, len(data))
    data += b"\x0f\x0c\x01G\x02\x0c\x01F"
    return data, {
        "logical_sha256": logical.hexdigest(),
        "snapshots": [[1, offset]],
        "packets": 13,
        "records": 19,
        "payload_bytes": 13,
    }


class PlaybackTests(unittest.TestCase):
    def setUp(self):
        root = tempfile.TemporaryDirectory()
        self.addCleanup(root.cleanup)
        base = Path(root.name)
        game, plan = base / "game", base / "plan"
        plan.mkdir()
        (game / "citadel/maps").mkdir(parents=True)
        hashes = {}
        for file in (
            "steam.inf",
            "pak01_dir.vpk",
            "shaders_pc_dir.vpk",
            "shaders_vulkan_dir.vpk",
            "maps/dl_midtown.vpk",
        ):
            path = game / "citadel" / file
            path.write_bytes(file.encode())
            hashes[file] = sha(path)
        demo = base / "fixture.dem"
        data, self.audit = sample()
        demo.write_bytes(data)
        self.options = SimpleNamespace(
            view=0,
            width=640,
            measure=False,
            no_spectator_glow=False,
            plan=plan,
            demo=demo,
            game=game,
            rewrite=None,
            output=base / "result",
        )
        self.camera = {"tick": 12, "engine": 112, "pose": [51, 2, 70, -3, 270, 0]}
        self.view = {**self.camera, "hero": [87, 555], "unit": [165, 23]}
        self.source = {
            "demo": sha(demo),
            "match_id": 12,
            "frame": "native",
            "schema": 12,
            "labels_produced": 0,
            "source": {"revision": 1, "client": 6957, "build": 1, "hashes": hashes},
            "cameras": [self.camera],
            "snapshots": [
                {"tick": 12, "net": 112, "entity": e, "serial": s, "origin": [5, 8, 90]}
                for e, s in (self.view["hero"], self.view["unit"])
            ],
        }
        save(plan / "views.json", [self.view])
        save(plan / "motion.json", self.source)

    def shot(self):
        o = self.options
        return shot_for(o.plan, o.view, o.game, o.demo, o.rewrite)

    def test_event_camera_without_a_fight(self):
        plan = self.options.plan
        (plan / "motion.json").unlink()
        (plan / "views.json").unlink()
        for kind in ("orb_window", "orb_closed", "deadhead"):
            row = {
                "tick": 12,
                "engine": 112,
                "serial": 23,
                "target": 165,
                "identity": kind,
                "mode": "fly",
                "position": [51, 2, 70],
                "angles": [-3, 270],
                "clear": 15,
                "mask": 0,
                "foreground": 0,
                "other_candidates": 0,
                "event": {"snapshots": self.source["snapshots"]},
            }
            data = self.source | {"rows": [row], "status": "studio_event_review"}
            save(plan / "event-plan.json", data)
            shot = self.shot()
            self.assertEqual(
                (shot.tick, shot.engine_tick, shot.unit.entity, shot.unit.serial),
                (12, 112, 165, 23),
            )
            for field in (
                "mask",
                "foreground",
                "other_candidates",
                "serial",
                "tick",
                "engine",
                "target",
                "clear",
            ):
                save(plan / "event-plan.json", data | {"rows": [row | {field: 1}]})
                with self.assertRaises(ValueError):
                    self.shot()

    def test_reads_real_offsets_and_packet_counts(self):
        r = inspect_recording(self.options.demo, self.shot())
        self.assertEqual((r.level, r.signon, r.last_tick), ("start", 1, 12))
        self.assertEqual(r.snapshots, (tuple(self.audit["snapshots"][0]),))

    def test_malformed_header_never_reaches_a_library(self):
        self.assertEqual(header(HEADER, 6957), "start")
        for bad in (
            HEADER[:-1],
            HEADER + b"\x08\0",
            HEADER + PREFIX,
            HEADER + b"\x10\x80",
            HEADER + b"\x10" + b"\x80" * 11 + b"\0",
            HEADER.replace(b"6957", b"6956"),
            HEADER.replace(b"start", b"other"),
        ):
            with self.subTest(header=bad), self.assertRaises(ValueError):
                header(bad, 6957)

    def test_rejects_truncation_and_trailing_content_even_when_hash_matches(self):
        shot = self.shot()
        p = self.options.demo
        data = p.read_bytes()
        for bad in (
            data[:-1],
            data + b"\0\x0c\0",
            data[:8] + bytes(4) + data[12:],
            data.replace(b"\x07\x05\x03", b"\x07\x06\x03"),
            data.replace(b"\x0d\x01\x01Z", b"\x0d\x02\x01Z"),
        ):
            p.write_bytes(bad)
            with self.subTest(digest=sha(p)), self.assertRaises(ValueError):
                inspect_recording(p, replace(shot, recording=sha(p), original=sha(p)))

    def test_unrelated_or_inconsistent_rewrite_is_rejected(self):
        o = self.options
        original = "ab" * 32
        self.source["demo"] = original
        save(o.plan / "motion.json", self.source)
        with self.assertRaisesRegex(ValueError, "another replay"):
            self.shot()
        o.rewrite = o.plan / "receipt.json"
        report = dict(self.audit, source_sha256=original, output_sha256=sha(o.demo))
        save(o.rewrite, report)
        shot = self.shot()
        self.assertEqual(inspect_recording(o.demo, shot, o.rewrite).last_tick, 12)
        for key in report:
            save(o.rewrite, {**report, key: None})
            with self.subTest(key=key), self.assertRaises(ValueError):
                inspect_recording(o.demo, self.shot(), o.rewrite)

    def test_rejects_inconsistent_input_and_identity_reuse(self):
        o = self.options
        for change in (
            {"tick": 11},
            {"engine": 111},
            {"pose": [5] * 6},
            {"hero": [87, 556]},
            {"hero": [True, 555]},
            {"unit": self.view["hero"]},
        ):
            save(o.plan / "views.json", [{**self.view, **change}])
            with self.subTest(change=change), self.assertRaises(ValueError):
                self.shot()
        save(o.plan / "views.json", [self.view])
        self.source["snapshots"].append(self.source["snapshots"][0])
        save(o.plan / "motion.json", self.source)
        with self.assertRaisesRegex(ValueError, "entity"):
            self.shot()

    def test_rejects_changed_game_and_changed_recording(self):
        o = self.options
        shot = self.shot()
        o.demo.write_bytes(o.demo.read_bytes() + b"Y")
        with self.assertRaisesRegex(ValueError, "Replay changed"):
            inspect_recording(o.demo, shot)
        (o.game / "citadel/steam.inf").write_bytes(b"new")
        with self.assertRaisesRegex(ValueError, "Installation changed"):
            self.shot()

    def test_duplicate_key_cannot_replace_the_planned_tick(self):
        (self.options.plan / "views.json").write_text('[{"tick":11,"tick":12}]')
        with self.assertRaisesRegex(ValueError, "Repeated JSON key"):
            self.shot()

    def test_does_not_replace_an_existing_directory_or_publish_a_failed_run(self):
        o = self.options
        with patch(
            "play.subprocess.run", return_value=SimpleNamespace(returncode=1)
        ) as worker:
            with self.assertRaisesRegex(ValueError, "Worker stopped"):
                run(o)
            self.assertFalse(o.output.exists())
            o.output.mkdir()
            (o.output / "note").write_bytes(b"keep")
            with self.assertRaisesRegex(ValueError, "already exists"):
                run(o)
            self.assertEqual((o.output / "note").read_bytes(), b"keep")
            worker.assert_called_once()

    def test_only_a_declined_view_can_continue_a_batch(self):
        from play import ViewRejected

        def decline(*args, cwd, **kwargs):
            save(Path(cwd) / "failure.json", {"reason": "unsettled actor"})
            if network:
                (Path(cwd) / "offline-stop").touch()
            return SimpleNamespace(returncode=code)

        for network, code, error in (
            (False, 3, ViewRejected),
            (False, 1, ValueError),
            (True, 3, ValueError),
        ):
            with (
                self.subTest(network=network, code=code),
                patch("play.subprocess.run", side_effect=decline),
                self.assertRaises(ValueError) as result,
            ):
                run(self.options)
            self.assertIs(type(result.exception), error)
            if network:
                self.assertIn("network endpoint", str(result.exception))
            self.assertFalse(self.options.output.exists())

    def test_public_glow_switch_requires_measuring_the_original_in_the_worker(self):
        opts = self.options
        opts.no_spectator_glow = True
        with patch(
            "play.publish", side_effect=ValueError("checked request")
        ) as publish:
            with self.assertRaisesRegex(ValueError, "--measure"):
                run(opts)
            opts.measure = True
            opts.rewrite = opts.plan / "rewrite.json"
            with self.assertRaisesRegex(ValueError, "original"):
                run(opts)
            publish.assert_not_called()
            opts.rewrite = None
            with self.assertRaisesRegex(ValueError, "checked request"):
                run(opts)
            args = publish.call_args.args[2]
            self.assertIn("--measure", args)
            self.assertIn("--no-spectator-glow", args)
            self.assertIn("--worker", args)

    def test_lossless_rows_preserve_channel_order_and_reject_clear_frames(self):
        image = self.options.plan / "a.png"
        for rgba in (bytes(8), bytes(7)):
            with self.assertRaisesRegex(ValueError, "Blank or incomplete"):
                write_capture(image, 2, 1, rgba)
        self.assertFalse(image.exists())
        pixels = bytes(range(16))
        write_capture(image, 2, 2, pixels)
        data = image.read_bytes()
        self.assertEqual(struct.unpack_from(">II", data, 16), (2, 2))
        self.assertEqual(
            zlib.decompress(data[41:-16]), b"\0" + pixels[:8] + b"\0" + pixels[8:]
        )
        with self.assertRaises(FileExistsError):
            write_capture(image, 2, 2, pixels)

    @patch("client_plan.installed_variant")
    def test_parent_rechecks_the_plan_camera_subjects_and_clocks(self, installed):
        o = self.options
        shot = self.shot()
        p = o.output
        p.mkdir()
        image = p / "frame.png"
        write_capture(image, 640, 360, bytes(range(256)) * 3600)
        camera = [51, 2, 70, -3, -90, 0, 106]
        frame = {
            "observer_mode": 4,
            "tick": 12,
            "engine_tick": 112,
            "clocks": [112] * 4,
            "entities": 9,
            "camera": camera,
            "session_camera": camera,
            "subjects": [
                {
                    "entity": sub.entity,
                    "serial": sub.serial,
                    "type": "actor",
                    "scene_origin": [5, 7, 90],
                    "packet_origin": sub.origin,
                }
                for sub in (shot.hero, shot.unit)
            ],
        }

        def profile(name):
            return sha(Path(__file__).with_name(name))

        core, common, variants = module_catalog()
        installed.return_value = variants[0]["hashes"]
        modules = core | common | variants[0]["hashes"]
        receipt = {
            "schema": 1,
            "loaded_modules": modules,
            "use": "review_only",
            "endpoint_checks": 22,
            "labels_produced": False,
            "pipeline": "Citadel",
            "frame": frame,
            "source": asdict(shot),
            "index": {"groups": ["start", "dl_midtown"] + ["maps/dl_midtown"] * 12},
            "width": 640,
            "height": 360,
            "png_sha256": sha(image),
            "client_profile": profile("client_modules.json"),
            "render_profile": profile("profile.json"),
        }
        path = p / "frame.json"
        save(path, receipt)
        self.assertEqual(verify_result(p, o)["frame"]["tick"], 12)
        for key, value in (
            ("labels_produced", True),
            ("endpoint_checks", 21),
            ("endpoint_checks", True),
            ("loaded_modules", modules | variants[1]["hashes"]),
            ("loaded_modules", modules | {"client": "0" * 64}),
            ("loaded_modules", {k: v for k, v in modules.items() if k != "engine2"}),
            ("client_profile", None),
            ("width", 320),
            ("png_sha256", "f" * 64),
            ("source", {**receipt["source"], "tick": 11}),
            ("index", {"groups": ["dl_midtown"]}),
            ("index", {"groups": ["dl_midtown", "start"]}),
            ("index", {"groups": ["start", "dl_midtown", "maps/unrelated"]}),
            ("index", {"groups": ["start", "dl_midtown"] + ["maps/dl_midtown"] * 4095}),
        ):
            with self.subTest(key=key), self.assertRaises(ValueError):
                save(path, {**receipt, key: value})
                verify_result(p, o)
        changed = [dict(s) for s in frame["subjects"]]
        changed[1]["serial"] += 1
        bad = [55] + camera[1:]
        for change in (
            {"tick": 11},
            {"observer_mode": 1},
            {"entities": 0},
            {"camera": bad},
            {"clocks": [112, 112, 112, 111]},
            {"subjects": changed},
            {"camera": bad, "session_camera": bad},
        ):
            save(path, {**receipt, "frame": {**frame, **change}})
            with self.subTest(change=change), self.assertRaises(ValueError):
                verify_result(p, o)


if __name__ == "__main__":
    unittest.main()
