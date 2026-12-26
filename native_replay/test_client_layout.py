"""Verify registration, patch selection and address binding without starting the game."""

import json
import unittest
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

from client_frames import replay_callbacks
from client_layout import Libraries, select_layout


class PlaybackEvents(unittest.TestCase):
    systems = (
        "CCitadelVScriptGameSystem@@",
        "CBodyGameSystem@@",
        "CPhysicsGameSystem@@",
        "C_Peer2PeerInit@@",
        "CSparseShadowTreeGameSystem@@",
        "CGameJobSystem@@",
        "CCitadelClientGCSystem@@",
        "CSpawnGroupMgrGameSystem@@",
        "CCitadelSteamInputHandler@@",
    )

    def test_only_replay_callbacks_in_client_order(self):
        for sequence in (self.systems, self.systems[::-1]):
            table = list(zip(sequence, range(1, 10), strict=True))
            order = replay_callbacks(table)
            self.assertEqual(len(order), 6)
            self.assertEqual(tuple(sorted(order)), order)
            self.assertEqual(
                [table[i][0] for i, obj in order if table[i][1] == obj],
                [
                    name
                    for name in sequence
                    if name
                    not in (
                        "C_Peer2PeerInit@@",
                        "CCitadelClientGCSystem@@",
                        "CCitadelSteamInputHandler@@",
                    )
                ],
            )

    def test_rejects_unknown_listener_or_reused_slot(self):
        table = list(zip(self.systems, range(1, 10), strict=True))
        for bad in (
            table[:-1],
            table + [table[1]],
            table[1:] + [("NEW", 10)],
            table[1:] + [(self.systems[0], 8)],
            table[1:] + [(self.systems[0], 0)],
        ):
            with (
                self.subTest(bad=bad),
                self.assertRaisesRegex(ValueError, "frame listeners"),
            ):
                replay_callbacks(bad)


class ClientLayouts(unittest.TestCase):
    def setUp(self):
        manifest = Path(__file__).with_name("client_modules.json")
        self.variants = json.loads(manifest.read_bytes())["variants"]

    def test_selects_each_approved_bundle_independent_of_order(self):
        for version in self.variants:
            known = version["hashes"]
            layout = select_layout(self.variants[::-1], known)
            bound = Libraries({}, layout)
            for i, name in enumerate(sorted(known), 1):
                handle = i << 32
                with patch(
                    "client_layout.C.CDLL", return_value=SimpleNamespace(_handle=handle)
                ):
                    bound.load(name, Path(name + ".dll"))
                expected = version["symbols"][name]
                addresses = getattr(bound, name)._asdict()
                self.assertEqual(
                    addresses, {k: handle + int(rva, 16) for k, rva in expected.items()}
                )

    def test_6961_requires_both_updated_libraries(self):
        by_client = {v["hashes"]["client"]: v["hashes"] for v in self.variants}
        before = by_client[
            "1774b659d9eca955395770ab286a9af784d01a45c6264a2844721d414504f137"
        ]
        after = before | {
            "client": "e65c0eff8c5073b398b28fa44546c80e49bc3df38b9a3b67ac5af250cc3fe571",
            "server": "3f2673571a877880e2f6c11c1e8bca47f155aedca72162603555d455fba0ef47",
        }
        for module in ("client", "server"):
            with self.subTest(module=module), self.assertRaises(ValueError):
                select_layout(self.variants, before | {module: after[module]})
        layout = select_layout(self.variants, after)
        self.assertEqual(layout["client"].observer_pawn_type, 0x28D6B38)
        self.assertEqual(layout["server"].update_jobs, 0x1D47370)
        self.assertEqual(layout["server"].pending_jobs, 0x4820A20)

    def test_6962_pairs_the_installed_build_with_both_libraries(self):
        by_client = {v["hashes"]["client"]: v["hashes"] for v in self.variants}
        before = by_client[
            "e65c0eff8c5073b398b28fa44546c80e49bc3df38b9a3b67ac5af250cc3fe571"
        ]
        after = before | {
            "client": "1091679e970517188ee35bb3e0f8efc1dfffe7df0a4ca948b3df8802171f3993",
            "server": "cf9e8cf4db29d44468cb1ee57a6db90dfa4eef0412c3939a55c43d8d9b62daf1",
        }
        for module in ("client", "server"):
            with self.subTest(module=module), self.assertRaises(ValueError):
                select_layout(self.variants, before | {module: after[module]})
        layout = select_layout(self.variants, after)
        self.assertEqual(
            layout["client"], select_layout(self.variants, before)["client"]
        )
        self.assertEqual(layout["server"].update_jobs, 0x1D47310)
        self.assertEqual(layout["server"].pending_jobs, 0x48209A0)
        with self.assertRaisesRegex(ValueError, "Steam build"):
            select_layout(self.variants, after, steam_build=27669078)
        with self.assertRaisesRegex(ValueError, "Steam build"):
            select_layout(self.variants, before, steam_build=27671643)

    def test_6965_requires_the_complete_pair_and_matching_steam_build(self):
        before = next(
            v["hashes"]
            for v in self.variants
            if v.get("extended_build", {}).get("build") == 27671643
        )
        after = before | {
            "client": "e1afea21fd2ad66380e0eef49b1e83e2539b3f2c4776e8f39e11f5b2db089f14",
            "server": "ca17da04420939b6a752098b6c7ec4cffda152d620c510a1ba6cc426d82b6bbd",
        }
        for module in ("client", "server"):
            with self.subTest(module=module), self.assertRaises(ValueError):
                select_layout(self.variants, before | {module: after[module]})
        layout = select_layout(self.variants, after, steam_build=27678042)
        self.assertEqual(layout["client"].observer_pawn_type, 0x28D7B18)
        self.assertEqual(layout["server"].pending_jobs, 0x4821A20)
        with self.assertRaisesRegex(ValueError, "Steam build"):
            select_layout(self.variants, after, steam_build=27671643)
        with self.assertRaisesRegex(ValueError, "Steam build"):
            select_layout(self.variants, before, steam_build=27678042)

    def test_incomplete_or_unknown_build_never_selects_the_closest_layout(self):
        variants = self.variants
        for version in variants:
            hashes = version["hashes"]
            for name in hashes:
                missing = hashes.copy()
                del missing[name]
                with self.assertRaises(ValueError):
                    select_layout(variants, missing)
                with self.assertRaises(ValueError):
                    select_layout(variants, hashes | {name: "0" * 64})
            with self.assertRaises(ValueError):
                select_layout([*variants, version], hashes)

    def test_does_not_mix_old_client_and_new_server(self):
        by_client = {v["hashes"]["client"]: v["hashes"] for v in self.variants}
        original = by_client[
            "a90c0374b9f4851a66d96377bd9cc6c19d7b68c0a955af77c8fd4f08475356a5"
        ]
        update = by_client[
            "8e218d0fcb78c2d56eb684cec53d4cc6938417797e8960dd80f8a8c443660583"
        ]
        with self.assertRaises(ValueError):
            select_layout(self.variants, update | {"client": original["client"]})
        a, b = [select_layout(self.variants, hashes) for hashes in (original, update)]
        self.assertEqual(b["server"].update_jobs, 0x1D42510)
        self.assertEqual(a["client"].local_pawn, 0x18373D0)
        self.assertEqual(b["client"].local_pawn, 0x18373B0)
        self.assertEqual(b["panorama"].window_type, a["panorama"].window_type)

    def test_incomplete_or_malformed_symbols_rejected_before_loading(self):
        variant = self.variants[0]
        installed = variant["hashes"]
        data = variant["symbols"]
        client = data["client"]
        for malformed in (
            {},
            client | {"typo": "0x1000"},
            client | {"local_pawn": -1},
            client | {"local_pawn": "0x0"},
        ):
            with self.assertRaises(ValueError):
                select_layout(
                    [variant | {"symbols": data | {"client": malformed}}], installed
                )
        layout = select_layout(self.variants, installed)
        with self.assertRaises(ValueError):
            Libraries({"client": object()}, layout)
