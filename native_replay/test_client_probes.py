import hashlib
import json
import tempfile
import unittest
import zlib
from pathlib import Path
from unittest.mock import patch

import client_glass
from client_instances import Instance, actor_kind, measurement_layout, rear_camp
from client_probes import FIRST, STRIDE, Measurements, delta, omissions, verify_probe
from engine_host import sha


def digest(data):
    return hashlib.sha256(data).hexdigest()


class Groups(unittest.TestCase):
    def test_only_a_measured_drain_creature_well_behind_the_camera_can_be_checked(self):
        hero = "CCitadelPlayerPawn"
        neutral = "CNPC_TrooperNeutral"
        token = 2433738403
        path = "models/npc/neutral_drain_creature/neutral_drain_creature.vmdl"
        camera = (100, 0, 0, 0, 0, 0)
        rear = (-2000, 0, 0)
        self.assertTrue(rear_camp(neutral, token, 4, path, rear, camera))
        for args in [
            (hero, token, 4, path, rear, camera),
            (neutral, 1599666197, 4, path, rear, camera),
            (neutral, token, 2, path, rear, camera),
            (neutral, token, 4, "other.vmdl", rear, camera),
            (neutral, token, 4, path, rear, None),
            (neutral, token, 4, path, (-1948, 0, 0), camera),
            (neutral, token, 4, path, rear, (100, 0, 0, 0, 180, 0)),
            (neutral, token, 4, path, rear, (100, 0, 0, 45, 0, 0)),
        ]:
            with self.subTest(args=args):
                self.assertFalse(rear_camp(*args))

    def test_leech_needs_the_recorded_class_and_label(self):
        self.assertEqual(
            actor_kind("CNPC_NurseLeech@@", b"npc_nurse_leech"),
            "CNPC_NurseLeech",
        )
        for name, label in [
            ("CNPC_NurseLeech@@", b""),
            ("CNPC_NurseLeech@@", b"npc_familiar_helper"),
            ("CNPC_FamiliarHelper@@", b"npc_nurse_leech"),
            ("CNPC_Unknown@@", b"npc_nurse_leech"),
            ("C_Prop@@", b"npc_nurse_leech"),
            ("C_NPC_Trooper@@", b"npc_nurse_leech"),
            ("C_NPC_NurseLeech@@", b""),
            ("C_NPC_FamiliarHelper@@", b"npc_other"),
        ]:
            with self.subTest(name=name, label=label), self.assertRaises(ValueError):
                actor_kind(name, label)

    def test_inventory_accepts_the_recorded_familiar_class_and_label_together(self):
        self.assertEqual(
            actor_kind("CNPC_FamiliarHelper@@", b"npc_familiar_helper"),
            "CNPC_FamiliarHelper",
        )
        self.assertEqual(actor_kind("C_NPC_Trooper@@", b""), "CNPC_Trooper")
        self.assertEqual(
            actor_kind("C_CitadelPlayerPawn@@", b"player"), "CCitadelPlayerPawn"
        )
        self.assertIsNone(actor_kind("C_Camera@@", b"camera"))
        for name, label in [
            ("CNPC_FamiliarHelper@@", b"npc_other"),
            ("CNPC_Unknown@@", b"npc_familiar_helper"),
            ("C_NPC_Trooper@@", b"npc_familiar_helper"),
            ("CNPC_Unknown@@", b""),
            ("C_Prop@@", b"npc_familiar_helper"),
            ("C_NPC_Trooper@@", b"player"),
            ("C_CitadelPlayerPawn@@", b""),
        ]:
            with self.subTest(name=name, label=label), self.assertRaises(ValueError):
                actor_kind(name, label)

    def test_complements_cover_each_actor_once_per_bit(self):
        for count in (1, 2, 3, 7, 12, 127, 128, 131, 256, 1024):
            groups = list(omissions(count))
            all_ids = list(range(1, count + 1))
            self.assertEqual(groups[0], [])
            self.assertEqual(groups[1], all_ids)
            self.assertEqual(groups[-2:], [all_ids, []])
            for yes, no in zip(groups[2:-2:2], groups[3:-2:2], strict=True):
                self.assertEqual(sorted(yes + no), all_ids)
            for i in all_ids:
                self.assertEqual(
                    i, sum(1 << n for n, yes in enumerate(groups[2:-2:2]) if i in yes)
                )

    def test_empty_or_oversize_cast_stops(self):
        for n in (0, -1, 1025):
            with self.assertRaises(ValueError):
                list(omissions(n))

    def test_delta_preserves_stencil_bytes_and_leading_zeroes(self):
        a, b = b"\x04\x43\x12\x06\0\0\0\0", b"\x06\x43\x12\0\0\0\0\0"
        self.assertEqual(delta(a, delta(a, b)), b)
        with self.assertRaises(ValueError):
            delta(a, b[:-1])

    def test_exact_recording_and_playback_libraries_select_one_measurement(self):
        variants = json.loads(
            Path(__file__).with_name("client_modules.json").read_bytes()
        )["variants"]
        seen = set()
        for v in variants:
            if "measurement" not in v:
                continue
            seen.add(v["hashes"]["client"])
            with patch("client_instances.installed_variant", return_value=v["hashes"]):
                layout = measurement_layout(None)
                self.assertEqual(
                    layout._asdict(),
                    {k: int(rva, 16) for k, rva in v["measurement"].items()},
                )
            mixed = v["hashes"] | {"server": "0" * 64}
            with (
                patch("client_instances.installed_variant", return_value=mixed),
                self.assertRaisesRegex(ValueError, "verified client layout"),
            ):
                measurement_layout(None)
        self.assertGreaterEqual(len(seen), 2)

    def test_incomplete_measurement_fails_before_client_start(self):
        variant = json.loads(
            Path(__file__).with_name("client_modules.json").read_bytes()
        )["variants"][0]
        variant["measurement"] = {"enable_rendering": "0x1234"}
        with (
            patch("client_instances.installed_variant", return_value=variant["hashes"]),
            patch("client_instances.module_catalog", return_value=({}, {}, [variant])),
            self.assertRaisesRegex(ValueError, "symbol names"),
        ):
            measurement_layout(None)

    def test_older_playback_profile_cannot_measure_by_accident(self):
        variants = json.loads(
            Path(__file__).with_name("client_modules.json").read_bytes()
        )["variants"]
        unverified = next(
            v for v in variants if v["hashes"]["client"].startswith("a90c0374")
        )
        with (
            patch(
                "client_instances.installed_variant", return_value=unverified["hashes"]
            ),
            self.assertRaisesRegex(ValueError, "depth layout"),
        ):
            measurement_layout(None)


class Evidence(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.directory = Path(tmp.name)
        folder = self.directory / "depth"
        folder.mkdir()
        primary = b"\x05\0\0\x06\x09\0\0\x06"
        self.rows = []
        for i, removed in enumerate(omissions(2)):
            raw = bytes(
                [0 if 1 in removed else 5, 0, 0, 6, 0 if 2 in removed else 9, 0, 0, 6]
            )
            blob = zlib.compress(raw if i == 0 else delta(primary, raw), 1)
            (folder / f"{i}.z").write_bytes(blob)
            self.rows.append(
                {
                    "step": FIRST + i * STRIDE,
                    "removed": removed,
                    "z_sha256": digest(blob),
                    "d24s8_sha256": digest(raw),
                }
            )

    def verify(
        self,
        checks=198,
        schema=4,
        with_color=True,
        display=None,
        no_glow=False,
        source=None,
    ):
        proof = self.directory / "visibility.json"
        proof.write_text(
            json.dumps(
                {
                    "schema": schema,
                    "actors": [{"drawable": True}] * 2,
                    "passes": self.rows,
                    **({"display": display} if display is not None else {}),
                    **({"color_patches": []} if with_color else {}),
                }
            )
        )
        verify_probe(
            self.directory,
            {
                "visibility_sha256": sha(proof),
                "source": source or {},
                "endpoint_checks": checks,
                "width": 2,
                "height": 1,
            },
            no_glow=no_glow,
        )

    def test_extended_public_schedule_is_bound_to_the_original_recording(self):
        source = {
            "match": 123,
            "version": 6961,
            "build": 27669078,
            "original": "a",
            "recording": "a",
        }
        with self.assertRaises(ValueError):
            self.verify(schema=7, source=source)
        for sample in self.rows:
            sample["step"] += 32
        self.verify(schema=7, checks=262, source=source)
        for wrong in [
            {"match": None},
            {"recording": "b"},
            {"version": 6960},
            {"build": 1},
        ]:
            with self.subTest(wrong=wrong), self.assertRaises(ValueError):
                self.verify(schema=7, checks=262, source=source | wrong)
        with self.assertRaises(ValueError):
            self.verify(schema=7, checks=261, source=source)
        self.rows[2]["step"] += 1
        with self.assertRaises(ValueError):
            self.verify(schema=7, checks=262, source=source)

    def test_practice_control_needs_both_switches_and_the_full_extended_schedule(self):
        source = {
            "match": None,
            "version": 6965,
            "build": 27678042,
            "original": "a",
            "recording": "a",
        }
        display = {
            "citadel_player_glow_disabled": True,
            "citadel_trooper_glow_disabled": True,
        }
        valid = {
            "schema": 9,
            "source": source,
            "display": display,
            "no_glow": True,
            "checks": 262,
        }
        with self.assertRaises(ValueError):
            self.verify(**valid)
        for sample in self.rows:
            sample["step"] += 32
        self.verify(**valid)
        for wrong in [
            {"schema": 8},
            {"schema": 5},
            {"no_glow": False},
            {"checks": 198},
            {"source": source | {"match": 3}},
            {"source": source | {"recording": "b"}},
            {"source": source | {"build": 27671643}},
            {"display": None},
            {"display": display | {"citadel_player_glow_disabled": False}},
            {"with_color": False},
        ]:
            with self.subTest(wrong=wrong), self.assertRaises(ValueError):
                self.verify(**(valid | wrong))
        self.rows[-1]["step"] -= 1
        with self.assertRaises(ValueError):
            self.verify(**valid)

    def test_public_controls_must_match_the_mode_and_the_measured_schedule(self):
        display = {
            "citadel_player_glow_disabled": True,
            "citadel_trooper_glow_disabled": True,
        }
        source = {
            "match": 123,
            "version": 6961,
            "build": 27669078,
            "original": "a",
            "recording": "a",
        }
        controls = {"display": display, "no_glow": True, "source": source, "schema": 8}
        with self.assertRaises(ValueError):
            self.verify(**controls)
        for sample in self.rows:
            sample["step"] += 32
        self.verify(**controls, checks=262)
        updated = source | {"version": 6962, "build": 27671643}
        self.verify(**(controls | {"source": updated}), checks=262)
        for wrong in ({"version": 6961}, {"build": 27669078}):
            with self.subTest(wrong=wrong), self.assertRaises(ValueError):
                self.verify(**(controls | {"source": updated | wrong}), checks=262)
        for change in [
            {"display": None},
            {"display": display | {"citadel_trooper_glow_disabled": False}},
            {"schema": 7},
            {"schema": 5},
            {"source": source | {"match": None}},
            {"no_glow": False},
        ]:
            with self.subTest(change=change), self.assertRaises(ValueError):
                self.verify(**(controls | change), checks=262)

    def test_spectator_glow_requires_both_settings_and_the_requested_mode(self):
        display = {
            "citadel_player_glow_disabled": True,
            "citadel_trooper_glow_disabled": True,
        }
        self.verify(schema=5, display=display, no_glow=True)
        for bad in [
            None,
            {},
            {"citadel_player_glow_disabled": True},
            display | {"citadel_player_glow_disabled": False},
            display | {"citadel_trooper_glow_disabled": 1},
            display | {"other": True},
        ]:
            with self.subTest(bad=bad), self.assertRaises(ValueError):
                self.verify(schema=5, display=bad, no_glow=True)
        with self.assertRaises(ValueError):
            self.verify(schema=5, display=display)
        with self.assertRaises(ValueError):
            self.verify(schema=4, display=display)
        with self.assertRaises(ValueError):
            self.verify(schema=5, display=display, no_glow=True, with_color=False)

    def test_new_measurements_cannot_omit_the_color_check(self):
        self.verify()
        with self.assertRaises(ValueError):
            self.verify(with_color=False)
        with self.assertRaises(ValueError):
            self.verify(schema=2, with_color=False)
        with self.assertRaises(ValueError):
            self.verify(schema=3)

    def test_primary_draw_waits_for_client_and_requires_the_entire_interval(self):
        self.assertEqual(self.rows[0]["step"], 40)
        self.verify()
        with self.assertRaises(ValueError):
            self.verify(197)
        with self.assertRaises(ValueError):
            self.verify(199)
        with self.assertRaises(ValueError):
            self.verify(schema=1)
        for row in self.rows:
            row["step"] -= 24
        with self.assertRaises(ValueError):
            self.verify()

    def test_all_bytes_and_both_phases_are_checked(self):
        self.verify()
        with self.assertRaises(ValueError):
            self.verify(22)
        self.rows[1]["step"] += 1
        with self.assertRaises(ValueError):
            self.verify()
        self.rows[1]["step"] -= 1
        self.rows[2]["removed"] = [2]
        with self.assertRaises(ValueError):
            self.verify()

    def test_resealed_but_oversized_trailing_or_wrong_depth_is_rejected(self):
        for packet in (
            zlib.compress(bytes(16)),
            zlib.compress(bytes(8)) + b"extra",
            zlib.compress(bytes(8)),
        ):
            (self.directory / "depth" / "1.z").write_bytes(packet)
            self.rows[1]["z_sha256"] = digest(packet)
            with self.assertRaises(ValueError):
                self.verify()

    def test_repeated_controls_must_match_depth_even_with_new_digests(self):
        for index in (6, 7):
            path = self.directory / "depth" / f"{index}.z"
            data = zlib.decompress(path.read_bytes())
            base = zlib.decompress((path.parent / "0.z").read_bytes())
            for byte in (3, 0):
                changed = bytearray(data)
                changed[byte] ^= 1
                blob = zlib.compress(changed)
                path.write_bytes(blob)
                self.rows[index].update(
                    z_sha256=digest(blob), d24s8_sha256=digest(delta(base, changed))
                )
                if byte == 3:
                    self.verify()
                else:
                    with self.assertRaisesRegex(ValueError, "depth did not repeat"):
                        self.verify()
            blob = zlib.compress(data)
            path.write_bytes(blob)
            self.rows[index].update(
                z_sha256=digest(blob), d24s8_sha256=digest(delta(base, data))
            )

    def test_missing_and_extra_pass_stop(self):
        f = self.directory / "depth" / "1.z"
        f.rename(f.with_suffix(".missing"))
        with self.assertRaises(ValueError):
            self.verify()


class Draw(unittest.TestCase):
    def test_normal_glass_requires_the_full_set_or_a_legacy_weak_only_record(self):
        actor = {
            "kind": "CNPC_TrooperNeutral",
            "team": 4,
            "model": "models/npc_units/neutral_specimens/neutral_specimen_01.vmdl",
            "drawable": True,
            "token": 1747206880,
        }
        actors = [
            dict(actor, entity=41),
            dict(actor, entity=42, token=377425891),
            dict(actor, entity=43),
            dict(actor, entity=44, token=2124493431),
            dict(actor, entity=45, kind="CNPC_Trooper"),
            dict(actor, entity=46, team=2),
            dict(actor, entity=47, model="other.vmdl"),
            dict(actor, entity=48, drawable=False),
        ]
        record = {
            "actors": actors,
            "color_patches": [
                {"entity": a["entity"], "bbox": [10, 0, 14, 1], "pixels": 4}
                for a in actors
            ],
            "passes": list(omissions(7)),
        }
        frames = [bytes([i]) * (640 * 4) for i in range(len(record["passes"]))]
        receipt = {"source": {"build": 27671643}, "width": 640, "height": 1}
        with tempfile.TemporaryDirectory() as tmp:
            folder = Path(tmp)
            client_glass.save(folder, record, 640, frames)
            samples = record["glass"]
            self.assertEqual([s["entity"] for s in samples], [41, 42, 43])
            client_glass.verify(folder, record, receipt)
            (folder / "glass-43.rgba").unlink()
            with self.assertRaises(ValueError):
                client_glass.verify(folder, dict(record, glass=samples[:2]), receipt)
            (folder / "glass-41.rgba").unlink()
            client_glass.verify(folder, dict(record, glass=samples[1:2]), receipt)

    @patch("client_probes.measurement_layout", return_value=object())
    @patch("client_probes.show")
    @patch("client_probes.cast")
    def test_deselected_actor_is_never_drawn(self, cast, show, _layout):
        hero = Instance(95, 300, "CCitadelPlayerPawn", 2, 6, None, "m", (1, 2, 3), True)
        medic = Instance(100, 4, "CNPC_Trooper", 3, None, 45, "m", (4, 5, 6), True)
        enemy = Instance(101, 2, "CNPC_Trooper", 2, None, 45, "m", (7, 8, 9), True)
        cast.return_value = [hero, medic, enemy]
        selected = {"classes": ["trooper_medic_sapphire"], "units": {"45": [3]}}
        with tempfile.TemporaryDirectory() as tmp:
            m = Measurements(None, Path(tmp), selection=selected)
            for step in (m.first - 2, m.first, m.first + 1):
                m.begin(None, step)
                self.assertEqual(m.hidden, [hero, enemy])
                self.assertFalse(show.call_args.args[-1])
                m.restore(None)
                self.assertTrue(show.call_args.args[-1])
            m.passes.append({})
            m.begin(None, m.first + STRIDE)
            self.assertEqual(m.hidden, [hero, medic, enemy])
            m.restore(None)
            self.assertFalse(m.hidden)

    @patch("client_probes.measurement_layout", return_value=object())
    @patch("client_probes.read_depth", return_value=bytes(640 * 4))
    @patch("client_probes.show")
    @patch("client_probes.cast")
    def test_settings_must_still_hold_after_each_sample(self, cast, *_):
        cast.return_value = [
            Instance(42, 123, "CNPC_Trooper", 2, None, 45, "m", (1.0, 2.0, 3.0), True)
        ]
        player = type("Player", (), {"runtime": None})()
        disabled = True

        def verify_display():
            if not disabled:
                raise ValueError("the viewer reset its display")

        with tempfile.TemporaryDirectory() as tmp:
            measure = Measurements(None, Path(tmp), verify_display)
            measure.begin(player, FIRST)
            measure.restore(player)
            disabled = False
            with self.assertRaisesRegex(ValueError, "viewer reset"):
                measure.measure(player, FIRST, {"tick": 100}, bytes(640 * 4))
            self.assertFalse(any((Path(tmp) / "depth").iterdir()))
            with self.assertRaisesRegex(ValueError, "viewer reset"):
                measure.begin(player, FIRST)

    @patch("client_probes.measurement_layout", return_value=object())
    @patch("client_probes.read_depth", return_value=bytes(640 * 4))
    @patch("client_probes.show")
    @patch("client_probes.cast")
    def test_hidden_color_is_bound_to_the_actual_entity(self, cast, *_):
        cast.return_value = [
            Instance(42, 123, "CNPC_Trooper", 2, None, 45, "m", (1.0, 2.0, 3.0), True)
        ]
        player = type("Player", (), {"runtime": None})()
        with tempfile.TemporaryDirectory() as tmp:
            measure = Measurements(None, Path(tmp))
            for i, removed in enumerate(omissions(1)):
                step = FIRST + i * STRIDE
                measure.begin(player, step)
                measure.restore(player)
                rgba = bytearray(640 * 4)
                if not removed:
                    rgba[40:56:4] = bytes([80] * 4)
                measure.measure(player, step, {"tick": 100}, bytes(rgba))
            proof = measure.report(640, 27669078)
            self.assertEqual(proof["schema"], 4)
            self.assertEqual(
                proof["color_patches"],
                [{"entity": 42, "pixels": 4, "bbox": [10, 0, 14, 1]}],
            )

    @patch("client_probes.measurement_layout", return_value=object())
    @patch("client_probes.read_depth", return_value=bytes(640 * 4 * 4))
    @patch("client_probes.show")
    @patch("client_probes.cast")
    def test_glass_keeps_the_same_native_rectangle_from_every_draw(self, cast, *_):
        cast.return_value = [
            Instance(
                42,
                123,
                "CNPC_TrooperNeutral",
                4,
                None,
                377425891,
                "models/npc_units/neutral_specimens/neutral_specimen_01.vmdl",
                (1.0, 2.0, 3.0),
                True,
            )
        ]
        player = type("Player", (), {"runtime": None})()
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        measure = Measurements(None, Path(temp.name))
        expected = bytearray()
        for i, removed in enumerate(omissions(1)):
            step = FIRST + i * STRIDE
            measure.begin(player, step)
            measure.restore(player)
            rgba = bytearray([i] * (640 * 4 * 4))
            if not removed:
                rgba[:16:4] = bytes([80] * 4)
            measure.measure(player, step, {"tick": 100}, bytes(rgba))
            for y in range(3):
                expected += rgba[2560 * y : 2560 * y + 24]
        folder = measure.directory.parent
        self.assertNotIn("glass", measure.report(640, 27669077))
        proof = measure.report(640, 27669078)
        self.assertEqual(proof["schema"], 6)
        self.assertEqual(proof["glass"], [{"entity": 42, "sha256": digest(expected)}])
        file = folder / "glass-42.rgba"
        self.assertEqual(file.read_bytes(), expected)
        path = folder / "visibility.json"
        path.write_text(json.dumps(proof))
        receipt = {
            "width": 640,
            "height": 4,
            "source": {"build": 27669078},
            "endpoint_checks": 166,
            "visibility_sha256": sha(path),
        }
        self.assertEqual(verify_probe(folder, receipt), json.loads(path.read_bytes()))
        with self.assertRaises(ValueError):
            verify_probe(folder, {**receipt, "source": {"build": 27669077}})
        extra = folder / "glass-43.rgba"
        extra.write_bytes(expected)
        with self.assertRaises(ValueError):
            verify_probe(folder, receipt)
        extra.rename(folder / "other.rgba")
        for altered in [expected[:-1], expected + b"x", bytes(len(expected))]:
            file.write_bytes(altered)
            with self.assertRaises(ValueError):
                verify_probe(folder, receipt)

    @patch("client_probes.measurement_layout", return_value=object())
    @patch("client_probes.read_depth", return_value=b"\x01\0\0\x06")
    @patch("client_probes.show")
    @patch("client_probes.cast")
    def test_restoration_and_clock_identity_are_mandatory(
        self, cast, show, read, layout
    ):
        with tempfile.TemporaryDirectory() as tmp:
            cast.return_value = [
                Instance(
                    42,
                    123,
                    "CCitadelPlayerPawn",
                    2,
                    6,
                    None,
                    "a.vmdl",
                    (1.0, 2.0, 3.0),
                    True,
                )
            ]
            p = type("Player", (), {"runtime": None})()
            measure = Measurements(None, Path(tmp))
            measure.begin(p, FIRST)
            measure.measure(p, FIRST, {"tick": 100}, bytes(4))
            self.assertEqual(measure.hidden, [])
            step = FIRST + STRIDE
            measure.begin(p, step)
            self.assertTrue(measure.hidden)
            with self.assertRaises(ValueError):
                measure.measure(p, step, {"tick": 100}, bytes(4))
            measure.restore(p)
            self.assertEqual(
                [x.args[-1] for x in show.call_args_list if x.args[1]], [False, True]
            )
            with self.assertRaises(ValueError):
                measure.measure(p, step, {"tick": 101}, bytes(4))
            with self.assertRaises(ValueError):
                measure.report(640, 27669078)


if __name__ == "__main__":
    unittest.main()
