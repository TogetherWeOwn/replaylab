"""Synthetic event clocks and scene nodes. No installed client required."""

import struct
import unittest
from types import SimpleNamespace
from unittest.mock import patch

from client_frames import subjects_at
from client_instances import actor_kind
from client_plan import EventSubject, Subject, ViewRejected


class EventFrames(unittest.TestCase):
    def test_deadhead_has_its_own_render_identity(self):
        label = b"npc_necro_hauntingskull"
        for name in ("CNecro_HauntingSkullEntity@@", "C_Necro_HauntingSkullEntity@@"):
            self.assertEqual(
                actor_kind(name, label, 3267, 13), "CNecro_HauntingSkullEntity"
            )
            with self.assertRaises(ValueError):
                actor_kind(name, b"npc_other")
        with self.assertRaises(ValueError):
            actor_kind("CNPC_Unknown@@", label)

    def test_event_and_observer_need_identity_without_model(self):
        for tick, slot, serial in [(28280, 3381, 732), (41200, 3402, 818)]:
            p = SimpleNamespace(
                relative=tick, tick=tick + 10, runtime=SimpleNamespace(modules={})
            )
            hero = Subject(95, 300, (0, 0, 0))
            target = EventSubject(
                slot, serial, (1, 2, 3), "orb_window", tick, tick + 10
            )

            def lookup(_, i):
                return (100, 300, b"player") if i == 95 else (200, serial, b"")

            nodes = {
                100 + 0x330: 3000,
                3000 + 0x30: 100,
                100 + 0x338: 999,
                200 + 0x330: 4000,
                4000 + 0x30: 200,
            }
            with (
                patch(
                    "client_view.current_members", return_value=(1 << 95) | (1 << slot)
                ) as members,
                patch("client_view.entity", side_effect=lookup),
                patch("client_view.ptr", side_effect=lambda a: nodes.get(a, 0)),
                patch("client_view.class_id", return_value="C_ItemXP@@") as runtime,
                patch(
                    "client_view.C.string_at", return_value=struct.pack("<fff", 1, 2, 3)
                ),
            ):
                pair = (hero, target)
                for final in [False, True]:
                    observed = subjects_at(p, pair, final=final)
                    self.assertEqual(observed[1]["identity"], "orb_window")
                    self.assertEqual(observed[1]["event_class"], "C_ItemXP@@")
                    closed = EventSubject(
                        slot, serial, (1, 2, 3), "orb_closed", tick, tick + 10
                    )
                    before = subjects_at(p, (hero, closed), final=final)
                    self.assertEqual(before[1]["identity"], "orb_closed")
                    self.assertEqual(before[1]["event_class"], "C_ItemXP@@")
                with self.assertRaisesRegex(ValueError, "no drawable pose"):
                    subjects_at(p, (hero,))
                runtime.return_value = "C_Wrong@@"
                with self.assertRaisesRegex(ViewRejected, "C_Wrong"):
                    subjects_at(p, pair, final=True)
                runtime.return_value = "C_ItemXP@@"
                p.relative -= 1
                self.assertEqual(len(subjects_at(p, pair)), 1)
                with self.assertRaisesRegex(ViewRejected, "clock"):
                    subjects_at(p, pair, final=True)
                p.relative += 1
                p.tick += 1
                with self.assertRaisesRegex(ViewRejected, "clock"):
                    subjects_at(p, pair)
                p.tick -= 1
                serial += 1
                with self.assertRaisesRegex(ViewRejected, "reused"):
                    subjects_at(p, pair)
                serial -= 1
                members.return_value = 1 << 95
                with self.assertRaisesRegex(ViewRejected, "missing"):
                    subjects_at(p, pair)
                members.return_value |= 1 << slot
                nodes[4000 + 0x30] = 100
                with self.assertRaisesRegex(ViewRejected, "scene node"):
                    subjects_at(p, pair)

    def test_unknown_npc_is_actionable_hold(self):
        with self.assertRaisesRegex(
            ViewRejected, "#3267 serial 13.*CNPC_Synthetic@@.*npc_synthetic"
        ):
            actor_kind("CNPC_Synthetic@@", b"npc_synthetic", 3267, 13)
        with self.assertRaises(ViewRejected) as held:
            actor_kind("client 0x123456", b"npc_" + b"a" * 128, 3267, 13)
        self.assertNotIn("0x", str(held.exception))
        self.assertLessEqual(len(str(held.exception)), 240)
