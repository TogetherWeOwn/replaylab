"""Client-independent checks of preview geometry, camera requests and the replay timeline."""

import json
import queue
import tempfile
import unittest
from dataclasses import replace
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

import library as lib
from overlay import category, identify, unit_token
from player import View, move, track


class PreviewTests(unittest.TestCase):
    def setUp(self):
        try:
            import tkinter as tk
        except ImportError:
            self.skipTest("Tk is unavailable")
        try:
            root = tk.Tk()
        except tk.TclError as error:
            self.skipTest(str(error))

        def finish():
            for callback in root.tk.splitlist(root.tk.call("after", "info")):
                root.tk.call("after", "cancel", callback)
            root.destroy()

        self.addCleanup(finish)
        root.withdraw()
        from viewer import Replay

        self.app = SimpleNamespace(
            names={},
            records={20: {"client": 123, "hero_ids": [15, 52]}},
            build=tk.StringVar(root, "installed"),
            running=False,
            classes=lambda: ["hero_15"],
            log=lambda *_: None,
            note=lambda *_: None,
        )
        self.reader = SimpleNamespace(queue=queue.Queue(), replies=queue.Queue())
        with patch("viewer.Reader", return_value=self.reader):
            self.player = Replay(root, self.app)
        self.player.select(20, 15, 99)
        self.player.preload.set("3")
        self.player.overlay.set(False)
        self.image = tk.PhotoImage(master=root, width=8, height=8)

    def reply(self, view, error=None):
        self.image.put(f"#{view.tick:02x}0000", to=(0, 0, 8, 8))
        png = self.image.tk.call(str(self.image), "data", "-format", "png")
        obj = {"class": "hero_15", "id": view.tick, "bbox": [1, 1, 3, 3], "pixels": 4}
        data = {
            "tick": view.tick,
            "camera": [0] * 7,
            "objects": [obj] if view.boxes else None,
            "client": 123,
            "draw_seconds": 4,
        }
        self.reader.replies.put((view, None if error else (data, png), error))
        self.player.process()

    def test_cancel_drops_late_draw_and_reuses_measurement(self):
        p = self.player
        p.play_button.invoke()
        view = self.reader.queue.get_nowait()
        self.assertEqual(view, View(20, 99, 15, boxes=True))
        p.play_button.invoke()
        self.reply(view)
        self.assertFalse(p.playing)
        self.assertIsNone(p.shown)
        p.play_button.invoke()
        self.assertEqual(p.shown, view)
        self.assertFalse(p.canvas.find_withtag("rect"))
        p.overlay_check.invoke()
        self.assertEqual(len(p.canvas.find_withtag("rect")), 1)
        p.step.set("4")
        self.assertFalse(p.playing)
        self.assertTrue(self.reader.queue.empty())

    def test_caption_never_hides_a_neighbor(self):
        from display import caption_bounds

        obj = (8, 36, 24, 55)
        above = (0, 0, 75, 30)
        below = (6, 60, 35, 90)
        size = (64, 18)
        canvas = (240, 100)
        label = caption_bounds(obj, size, canvas, [obj, above])
        self.assertGreater(label[1], obj[3])
        self.assertGreaterEqual(label[0], 0)
        self.assertIsNone(caption_bounds(obj, size, canvas, [obj, above, below]))

    def test_click_small_target_inside_larger_one(self):
        import tkinter as tk

        p = self.player
        self.app.names.update({"neutral_library_watcher": "Neutral Library Watcher"})
        p.pack()
        root = p.winfo_toplevel()
        root.attributes("-alpha", 0.0)
        root.deiconify()
        root.update()
        self.assertTrue(p.canvas.winfo_ismapped())
        image = tk.PhotoImage(master=root, width=640, height=360)
        p.canvas.raw = image
        p.canvas.objects = [
            {"id": 3, "class": "hero_15", "bbox": [100, 100, 230, 230], "pixels": 800},
            {
                "id": 3296,
                "class": "neutral_library_watcher",
                "bbox": [110, 110, 130, 130],
                "pixels": 200,
            },
        ]
        from viewer import objects_list

        objects_list(p.items, self.app.names, p.canvas.objects)
        p.canvas.refresh()
        rect = p.canvas.find_withtag("rect")[1]
        l, t, r, b = p.canvas.coords(rect)
        p.canvas.event_generate("<Button-1>", x=int((l + r) / 2), y=int((t + b) / 2))
        self.assertEqual(p.items.curselection(), (1,))
        self.assertIn("Library Watcher", p.items.get(1))
        self.assertEqual(float(p.canvas.itemcget(rect, "width")), 4)
        p.canvas.event_generate("<Button-1>", x=2, y=2)
        self.assertEqual(p.items.curselection(), ())

    def test_hero_switch_reroutes_after_pending_draw(self):
        p = self.player
        p.play_button.invoke()
        old = self.reader.queue.get_nowait()
        p.hero.set(next(k for k, hero in p.heroes.items() if hero == 52))
        p.change_hero()
        self.reply(old)
        other = self.reader.queue.get_nowait()
        self.assertEqual(other, View(20, 99, 52, boxes=False))
        self.assertIsNone(p.shown)
        self.reply(other)
        self.assertEqual(p.shown, other)
        self.assertFalse(p.playing)

    def test_changing_game_clears_the_old_view_and_ignores_a_late_result(self):
        p = self.player
        p.render.invoke()
        self.reply(self.reader.queue.get_nowait())
        self.assertTrue(p.cache)
        p.jump(1)
        old = self.reader.queue.get_nowait()
        self.app.build.set("27678042")
        p.change_game()
        self.assertIsNone(p.canvas.raw)
        self.reply(old)
        self.assertIsNone(p.shown)
        self.assertIsNone(p.packet)
        self.assertFalse(p.cache)

    def test_failed_preload_holds_last_displayed_frame(self):
        p = self.player
        p.play_button.invoke()
        self.reply(self.reader.queue.get_nowait())
        p.after(10, p.quit)
        p.mainloop()
        view = self.reader.queue.get_nowait()
        self.assertEqual(view, View(20, 107, 15, boxes=True))
        self.reply(view, "Missing tick")
        self.assertFalse(p.playing)
        self.assertEqual(p.shown.tick, 99)
        self.assertEqual(p.canvas.raw.get(0, 0), (99, 0, 0))
        self.assertEqual([o["id"] for o in p.canvas.objects], [99])
        self.assertIn("Missing tick", p.status.get())

    def test_cached_playback_stops_at_end_with_matching_image_and_boxes(self):
        p = self.player
        p.overlay.set(True)
        for tick in (99, 107):
            p.tick.set(str(tick))
            p.render.invoke()
            self.reply(self.reader.queue.get_nowait())
        p.scrub.configure(to=107)
        p.tick.set("99")
        p.play_button.invoke()
        p.after(300, p.quit)
        p.mainloop()
        self.assertFalse(p.playing)
        self.assertTrue(self.reader.queue.empty())
        self.assertEqual(p.tick.get(), "107")
        self.assertEqual(p.canvas.raw.get(0, 0), (107, 0, 0))
        self.assertEqual([o["id"] for o in p.canvas.objects], [107])
        self.assertEqual(len(p.canvas.find_withtag("rect")), 1)


def actor(n, team=4, hero=None, token=None):
    return SimpleNamespace(entity=n, team=team, hero=hero, token=token, model=None)


class OverlayTests(unittest.TestCase):
    def setUp(self):
        self.actors = [
            actor(3296, token=3994354271),
            actor(5, team=3, hero=52),
            actor(3295, token=unit_token("neutral_library_weak")),
        ]
        self.a = {2, 12}
        self.b = {20, 21, 24}
        all_pixels = self.a | self.b
        self.codes = [
            set(),
            all_pixels,
            self.a,
            self.b,
            self.b,
            self.a,
            all_pixels,
            set(),
        ]

    def test_native_tokens(self):
        self.assertEqual(unit_token("trooper_normal"), 1773848083)
        self.assertEqual(category(self.actors[0]), "neutral_library_watcher")
        self.assertEqual(category(self.actors[2]), "neutral_bookmoth")
        self.assertEqual(
            category(actor(9, 3, token=1773848083)), "trooper_ranged_sapphire"
        )
        self.assertIsNone(category(actor(9, 4, token=1773848083)))
        self.assertIsNone(category(actor(1, token=17)))

    def test_objective_previews_use_the_unit_token_and_team(self):
        guardian = unit_token("npc_boss_tier1")
        self.assertEqual(category(actor(1, 2, token=guardian)), "guardian_amber")
        self.assertIsNone(category(actor(1, 3, token=guardian)))
        for key, team in [("npc_boss_tier2", 2), ("alt_npc_boss_tier2_weak", 3)]:
            self.assertEqual(category(actor(1, team, token=unit_token(key))), "walker")
            self.assertIsNone(category(actor(1, 5 - team, token=unit_token(key))))
        self.assertIsNone(
            category(actor(1, 3, token=unit_token("neutral_sinners_sacrifice")))
        )

    def test_only_visible_bodies(self):
        records = identify(self.codes, self.actors, 10, 3)
        self.assertEqual(
            [(o["id"], o["bbox"], o["pixels"]) for o in records],
            [(3296, [2, 0, 3, 2], 2), (5, [0, 2, 5, 3], 3)],
        )

    def test_corrupted_codes(self):
        for index, bad in (
            (0, {3}),
            (1, {2}),
            (2, self.a | {21}),
            (4, set()),
            (6, set()),
            (7, self.b),
        ):
            changed = list(self.codes)
            changed[index] = bad
            with self.subTest(index=index), self.assertRaises(ValueError):
                identify(changed, self.actors, 10, 3)
        with self.assertRaises(ValueError):
            identify(self.codes, self.actors, 10, 2)


class PlayerTests(unittest.TestCase):
    def test_reuse(self):
        v = View(20, 99, 15)
        self.assertTrue(replace(v, tick=100).follows(v))
        self.assertTrue(replace(v, tick=227).follows(v))
        for change in (
            {"tick": 98},
            {"tick": 99},
            {"tick": 228},
            {"tick": 100, "hero": 5},
            {"tick": 100, "build": "777"},
            {"tick": 100, "width": 1280},
            {"tick": 100, "match": 8},
            {"pose": (1.0, 2.0, 3.0, 4.0, 5.0, 0.0)},
        ):
            self.assertFalse(replace(v, **change).follows(v))
        v = replace(v, pose=(1.0, 2.0, 3.0, 4.0, 5.0, 0.0))
        self.assertTrue(replace(v, pose=move(v.pose, "a")).follows(v))
        self.assertTrue(replace(v, tick=100).follows(v))
        self.assertFalse(replace(v, tick=98).follows(v))

    def test_free_camera(self):
        pose = (0.0, 0.0, 0.0, 0.0, 0.0, 0.0)
        for direction, undo in (
            ("w", "s"),
            ("a", "d"),
            ("e", "q"),
            ("Left", "Right"),
            ("Up", "Down"),
        ):
            moved = move(pose, direction)
            self.assertNotEqual(pose, moved)
            self.assertEqual(pose, move(moved, undo))
        self.assertEqual(move(pose, "w")[:3], (40.0, 0.0, 0.0))
        self.assertEqual(move((1, 2, 3, 88, 179, 0), "Down")[3], 89)
        self.assertEqual(move((1, 2, 3, 88, 179, 0), "Left")[4], -176)

    def test_tick_gaps(self):
        with (
            tempfile.TemporaryDirectory() as tmp,
            patch.object(lib, "STORE", Path(tmp)),
        ):
            folder = Path(tmp) / "tracks"
            folder.mkdir()
            path = folder / "20.jsonl"
            r = {"client": 123, "sha256": "abc"}
            h = {
                "client": 123,
                "match": 20,
                "recording": "abc",
                "stride": 1,
                "offset": 0,
            }
            rows = [h, {"tick": 9}, {"tick": 101}]
            path.write_bytes(
                b"".join(json.dumps(line).encode() + b"\r\n" for line in rows)
            )
            header, lookup = track(20, r)
            self.assertEqual(header, h)
            self.assertEqual(lookup(101), rows[-1])
            with self.assertRaises(ValueError):
                lookup(10)
            with self.assertRaises(ValueError):
                track(20, {**r, "sha256": "xyz"})


if __name__ == "__main__":
    unittest.main()
