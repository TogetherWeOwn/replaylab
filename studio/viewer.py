"""Replay and exported-image inspection tabs for ReplayLab Studio."""

import json
import queue
import threading
import time
import tkinter as tk
from collections import OrderedDict
from dataclasses import dataclass, field, replace
from pathlib import Path
from tkinter import filedialog, ttk

import library as lib
from display import (
    BLUE,
    GOLD,
    INK,
    SUB,
    Canvas,
    btn,
    combo,
    label,
    listbox,
    scrolled,
    short_name,
)
from player import Session, View, move


@dataclass
class Preview:
    """Keep the original receipts and decoded images together until playback ends."""

    views: tuple[View, ...]
    frames: list[tuple[tuple[dict, bytes], tk.PhotoImage]] = field(default_factory=list)
    started: float | None = None

    @classmethod
    def plan(cls, view, step, count):
        lib.require(1 <= step <= 128 and 2 <= count <= 64, "Invalid preview range.")
        return cls(
            tuple(
                replace(view, tick=tick, boxes=True)
                for tick in range(view.tick, min(2**32, view.tick + count * step), step)
            )
        )

    def delay(self, index, now):
        elapsed = (self.views[index].tick - self.views[0].tick) / 64
        return max(1, round(1000 * (self.started + elapsed - now)))


class Reader:
    """Serialize draws. The Tk thread never waits for engine startup or a frame."""

    def __init__(self):
        self.queue = queue.Queue()
        self.replies = queue.Queue()
        self.thread = threading.Thread(target=self.process, daemon=True)
        self.thread.start()

    def process(self):
        session = Session()
        while True:
            try:
                request = self.queue.get(timeout=60 if session.proc else None)
            except queue.Empty:
                request = "idle"
            try:
                if isinstance(request, View):
                    packet = session.draw(request)
                    self.replies.put((request, packet, None))
                else:
                    session.close()
                    if request == "exit":
                        return
                    if request != "idle":
                        self.replies.put((request, None, None))
            except Exception as error:
                self.replies.put((request, None, str(error) or type(error).__name__))
                if request == "exit":
                    return


def objects_list(box, names, items):
    box.delete(0, "end")
    for item in items:
        box.insert(
            "end",
            f" {short_name(item['class'], names)} · #{item['id']} · {item['pixels']:,} px",
        )


class Replay(ttk.Frame):
    def __init__(self, parent, app):
        super().__init__(parent, padding=(12, 8))
        self.app = app
        self.reader = Reader()
        self.cache = OrderedDict()
        self.busy = self.playing = False
        self.waiting = self.shown = self.desired = self.packet = self.on_closed = None
        self.match = tk.StringVar()
        self.hero = tk.StringVar()
        self.tick = tk.StringVar(value="1024")
        self.step = tk.StringVar(value="8")
        self.preload = tk.StringVar(value="Off")
        self.preview = None
        self.resolution = tk.StringVar(value="640")
        self.overlay = tk.BooleanVar(value=True)
        self.hidden = tk.BooleanVar()
        self.free = tk.BooleanVar()
        self.pose = None
        self.after_play = None
        self.moving_slider = False
        self.throttle = 0.0
        self.status = tk.StringVar(
            value="Select an installed replay and an active hero."
        )
        self.detail = tk.StringVar(value="Open a frame to inspect the camera.")
        self.grid_columnconfigure(0, weight=1)
        self.grid_rowconfigure(1, weight=1)
        ribbon = ttk.Frame(self)
        ribbon.grid(row=0, column=0, columnspan=2, sticky="ew", pady=(0, 10))
        self.choose_match = combo(ribbon, self.match, (), 12)
        self.choose_hero = combo(ribbon, self.hero, (), 18)
        self.choose_match.bind("<<ComboboxSelected>>", lambda _e: self.update_heroes())
        self.choose_hero.bind("<<ComboboxSelected>>", lambda _e: self.change_hero())
        for title, selector in (
            ("Match", self.choose_match),
            ("Follow", self.choose_hero),
            ("Width", combo(ribbon, self.resolution, ("640", "1280"), 6)),
        ):
            label(ribbon, title, SUB).pack(side="left", padx=(0, 6))
            selector.pack(side="left", padx=(0, 14))
        self.hide_check = ttk.Checkbutton(
            ribbon, text="Hide hero", variable=self.hidden, command=self.request
        )
        self.hide_check.pack(side="left")
        self.overlay_check = ttk.Checkbutton(
            ribbon, text="Boxes", variable=self.overlay, command=self.toggle
        )
        self.overlay_check.pack(side="left", padx=12)
        self.render = btn(ribbon, "Show frame", self.request, True)
        self.render.pack(side="right")
        self.canvas = Canvas(
            self,
            app.names,
            "Open a replay to see the engine view.\nUse Show frame to jump to a tick.",
        )
        self.canvas.grid(row=1, column=0, sticky="nsew")
        self.canvas.bind("<KeyPress>", self.key)
        self.canvas.bind("<B1-Motion>", self.drag)
        self.canvas.bind("<Button-1>", self.grab)
        self.canvas.bind("<MouseWheel>", self.wheel)
        self.drag_origin = None
        side = ttk.Frame(self, padding=(14, 0, 0, 0))
        side.grid(row=1, column=1, sticky="nsew")
        label(side, "Camera", INK, 12, True).pack(anchor="w")
        self.roam = ttk.Checkbutton(
            side, text="Free camera", variable=self.free, command=self.change_mode
        )
        self.roam.pack(anchor="w")
        label(
            side,
            "Drag to look around. Click the view,\nthen use WASD, Q/E and arrow keys.",
            SUB,
            9,
        ).pack(anchor="w")
        self.pose_var = tk.StringVar()
        line = ttk.Frame(side)
        line.pack(fill="x", pady=(8, 0))
        self.position = ttk.Entry(line, textvariable=self.pose_var, width=24)
        self.position.pack(side="left", fill="x", expand=True)
        self.position.bind("<Return>", lambda _e: self.apply_pose())
        btn(line, "Go", self.apply_pose, width=4).pack(side="left", padx=(5, 0))
        label(side, "X   Y   Z   Pitch   Yaw", SUB, 9).pack(anchor="w")
        buffer = ttk.Frame(side)
        buffer.pack(fill="x", pady=(10, 0))
        label(buffer, "Preload", SUB).pack(side="left")
        combo(buffer, self.preload, ("Off", "3", "8", "16", "32", "64"), 4).pack(
            side="left", padx=6
        )
        label(buffer, "frames", SUB).pack(side="left")
        label(side, "Visible objects", INK, 11, True).pack(anchor="w", pady=(14, 4))
        frame = ttk.Frame(side)
        frame.pack(fill="both", expand=True)
        self.items = scrolled(frame, listbox(frame, width=34, height=5))
        self.canvas.link_objects(self.items, self.app.note)
        label(
            side, "Preview only. Export uses verified\nHUD-free cameras.", GOLD, 9
        ).pack(anchor="w", pady=(8, 0))
        self.scrub = ttk.Scale(self, from_=9, to=100000, command=self.scrubbing)
        self.scrub.grid(row=2, column=0, sticky="ew", pady=(9, 5))
        self.scrub.bind("<ButtonRelease-1>", lambda _e: self.request())
        label(self, color=BLUE, textvariable=self.detail, size=9).grid(
            row=2, column=1, sticky="w", padx=(14, 0)
        )
        controls = ttk.Frame(self)
        controls.grid(row=3, column=0, columnspan=2, sticky="ew", pady=6)
        self.play_button = btn(controls, "Play", self.play, True, width=8)
        self.play_button.pack(side="left", padx=(0, 9))
        btn(controls, "−1 tick", lambda: self.jump(-1)).pack(side="left", padx=2)
        btn(controls, "+1 tick", lambda: self.jump(1)).pack(side="left", padx=2)
        label(controls, "Tick", SUB).pack(side="left", padx=(15, 5))
        entry = ttk.Entry(controls, textvariable=self.tick, width=9)
        entry.pack(side="left")
        entry.bind("<Return>", lambda _e: self.request())
        label(controls, "Step", SUB).pack(side="left", padx=(15, 5))
        combo(
            controls, self.step, ("1", "2", "4", "8", "16", "32", "64", "128"), 5
        ).pack(side="left")
        btn(controls, "Next active", self.next_active).pack(side="left", padx=10)
        btn(controls, "Save frame", self.save).pack(side="right")
        btn(controls, "Release player", self.close).pack(side="right", padx=8)
        label(self, color=SUB, textvariable=self.status, wraplength=925).grid(
            row=4, column=0, columnspan=2, sticky="w"
        )
        for value in (
            self.match,
            self.hero,
            self.tick,
            self.step,
            self.preload,
            self.resolution,
            self.hidden,
            self.free,
            self.app.build,
        ):
            value.trace_add("write", self.input_changed)
        self.after(30, self.process)

    def input_changed(self, *_):
        if self.preview and not self.moving_slider:
            self.pause()

    def set_records(self):
        ids = [str(i) for i in self.app.records]
        self.choose_match.configure(values=ids)
        if ids and self.match.get() not in ids:
            self.select(int(ids[0]))

    def change_game(self):
        if self.busy or self.shown:
            self.close()
        self.cache.clear()
        self.shown = self.packet = None
        self.items.delete(0, "end")
        self.canvas.raw = self.canvas.photo = None
        self.canvas.objects = []
        self.canvas.empty = "Build changed. Select Show frame to reload this view."
        self.canvas.refresh()
        self.status.set(self.canvas.empty)
        self.detail.set("64 ticks per second")

    def select(self, mid, hero=None, tick=None):
        self.pause()
        self.match.set(str(mid))
        self.update_heroes()
        if hero:
            self.hero.set(
                next((name for name, i in self.heroes.items() if i == hero), "")
            )
        if tick is not None:
            self.tick.set(str(tick))

    def hero_choices(self, mid, selected=None):
        self.heroes = {
            f"{short_name('hero_' + str(i), self.app.names)}  ·  {i}": i
            for i in self.app.records[mid].get("hero_ids", [])
            or [int(k[5:]) for k in lib.CLASSES if k.startswith("hero_")]
        }
        self.choose_hero.configure(values=sorted(self.heroes))
        self.hero.set(
            next(
                (name for name, hero in self.heroes.items() if hero == selected),
                min(self.heroes, default=""),
            )
        )

    def update_heroes(self):
        self.pause()
        self.desired = self.waiting = None
        mid = int(self.match.get())
        self.hero_choices(mid)
        self.free.set(False)
        self.pose = None
        self.hidden.set(False)
        self.hide_check.state(["!disabled"])
        self.position.delete(0, "end")
        self.shown = self.packet = None
        self.items.delete(0, "end")
        self.canvas.raw = None
        self.canvas.refresh()
        file = lib.STORE / "tracks" / f"{mid}.jsonl"
        self.scrub.configure(to=100000)
        if file.exists():
            with file.open("rb") as f:
                self.scrub.configure(
                    to=json.loads(f.readline())["play"]["end_exclusive"] - 1
                )
        self.tick.set(str(min(4096, int(float(self.scrub["to"])))))
        self.status.set(
            f"Match {mid} uses client {self.app.records[mid]['client']}. Choose a tick and select Show frame."
        )
        self.detail.set("64 ticks per second")

    def change_hero(self):
        self.free.set(False)
        self.pose = None
        self.hide_check.state(["!disabled"])
        self.request()

    def scrubbing(self, value):
        if self.moving_slider:
            return
        self.pause()
        self.tick.set(str(round(float(value))))

    def next_active(self):
        self.pause()
        view = self.current()
        if view is None:
            return
        record = self.app.records[view.match]

        def find():
            from player import track

            header, _ = track(view.match, record)
            file = lib.STORE / "tracks" / f"{view.match}.jsonl"
            with file.open("rb") as f:
                next(f)
                for line in f:
                    r = json.loads(line)
                    if r["tick"] > view.tick and any(
                        h["hero"] == view.hero for h in r["heroes"]
                    ):
                        return r["tick"], header["play"]["end_exclusive"] - 1
            raise ValueError("No later active tick for that hero.")

        def found(pair):
            self.tick.set(str(pair[0]))
            self.scrub.configure(to=pair[1])
            self.request()

        self.app.background("Finding the next active tick", find, found)

    def current(self):
        try:
            mid = int(self.match.get())
            tick = int(self.tick.get())
            hero = self.heroes[self.hero.get()]
            lib.require(9 <= tick < 2**32, "Pick an active tick of 9 or later.")
            return View(
                mid,
                tick,
                hero,
                self.app.build.get(),
                self.overlay.get(),
                "hidden" if self.hidden.get() else "visible",
                self.pose if self.free.get() else None,
                int(self.resolution.get()),
            )
        except (ValueError, KeyError, AttributeError):
            self.status.set(
                "Choose a local match, a hero and a valid tick of 9 or later."
            )
            self.pause()
            return None

    def request(self, view=None):
        if view is None:
            if self.preview:
                self.pause()
            view = self.current()
        if not view:
            return
        if self.app.running or self.on_closed:
            self.pause()
            self.status.set(
                "Finish the current job before opening another replay frame."
            )
            return
        if self.playing and not self.preview:
            self.throttle = time.monotonic() + int(self.step.get()) / 64
        self.desired = view
        self.waiting = None
        measured = replace(view, boxes=True)
        cached = measured if measured in self.cache else view
        if cached in self.cache:
            self.cache.move_to_end(cached)
            self.desired = None
            self.received(cached, self.cache[cached], True)
        elif self.busy:
            self.waiting = view
            self.status.set(
                f"Queued tick {view.tick}. The current frame is still rendering."
            )
        else:
            self.busy = True
            if not self.packet:
                self.canvas.empty = (
                    f"Opening match {view.match}   ·   tick {view.tick:,}\n"
                    + (
                        "Measuring visible objects in the offline replay…"
                        if view.boxes
                        else "Rendering this replay frame…"
                    )
                )
                self.canvas.refresh()
            self.app.note(
                "Rendering in the offline replay client. The first frame can take up to a minute."
            )
            self.status.set(
                f"Rendering match {view.match}   ·   tick {view.tick:,}   ·   "
                + ("measuring visible boxes" if view.boxes else "quick preview")
                + ". First load and backward seeks take longer."
            )
            self.reader.queue.put(view)
        if self.preview and self.desired:
            self.status.set(
                f"Preloading frame {len(self.preview.frames) + 1} of {len(self.preview.views)}"
                f"   ·   tick {view.tick:,}   ·   measuring boxes even when hidden"
            )

    def received(self, view, packet, cached=False):
        preview = self.preview
        if not preview:
            self.present(view, packet, cached)
            return
        try:
            image = tk.PhotoImage(master=self.canvas, data=packet[1], format="png")
        except tk.TclError as error:
            self.pause()
            self.status.set(f"Cannot open tick {view.tick}. {error}")
            return
        preview.frames.append((packet, image))
        if len(preview.frames) == 1:
            self.present(view, packet, cached, image)
            # The first draw can create the track and reveal the actual last tick.
            last = max(view.tick, int(float(self.scrub["to"])))
            preview.views = tuple(v for v in preview.views if v.tick <= last)
        if len(preview.frames) < len(preview.views):
            self.status.set(
                f"Preloaded {len(preview.frames)} of {len(preview.views)} measured frames."
            )
            self.after_play = self.after(
                1, self.request, preview.views[len(preview.frames)]
            )
        else:
            self.play_button.configure(text="Pause")
            preview.started = time.monotonic()
            self.play_frame(0)

    def play_frame(self, index):
        self.after_play = None
        preview = self.preview
        view = preview.views[index]
        packet, image = preview.frames[index]
        self.present(view, packet, True, image)
        if index + 1 == len(preview.views):
            self.pause()
            return
        delay = preview.delay(index + 1, time.monotonic())
        self.after_play = self.after(delay, self.play_frame, index + 1)

    def present(self, view, packet, cached=False, image=None):
        data, png = packet
        self.shown, self.packet = view, packet
        self.canvas.show_boxes = self.overlay.get()
        if image is None:
            self.canvas.frame(png, [])
        else:
            self.canvas.raw = image
            self.canvas.photo = None
        self.draw_boxes()
        self.canvas.focus_set()
        cam = data["camera"]
        self.pose_var.set(" ".join(f"{n:.3f}" for n in cam[:5]))
        self.detail.set(
            f"FOV {cam[6]:.1f}°   ·   {view.tick / 64:.2f} s   ·   {view.width} px"
        )
        track = lib.STORE / "tracks" / f"{view.match}.jsonl"
        if (not self.preview or self.preview.started is None) and track.exists():
            with track.open("rb") as f:
                self.scrub.configure(
                    to=json.loads(f.readline())["play"]["end_exclusive"] - 1
                )
        self.moving_slider = True
        try:
            if self.preview:
                self.tick.set(str(view.tick))
            self.scrub.set(view.tick)
        finally:
            self.moving_slider = False
        self.app.note(
            "Space plays or pauses. B toggles boxes. In free camera use WASD, Q/E and drag to turn."
        )
        speed = "cached" if cached else f"draw {data['draw_seconds']:.2f} s"
        self.status.set(
            f"Showing {view.match}   ·   tick {view.tick:,}   ·   client {data['client']}   ·   {speed}"
            + ("   ·   engine depth" if view.boxes else "   ·   unmeasured")
            + ("   ·   reopened to match pose" if data.get("reopened_for_pose") else "")
        )
        if self.playing and not self.preview:
            self.schedule()

    def process(self):
        try:
            while not self.reader.replies.empty():
                subject, packet, failure = self.reader.replies.get_nowait()
                if subject == "idle":
                    if failure:
                        self.app.report(failure)
                    continue
                if subject == "close":
                    self.busy = False
                    then, self.on_closed = self.on_closed, None
                    if failure:
                        self.app.report(failure)
                    if then:
                        then()
                    else:
                        self.status.set(
                            "Player released. Cached images are still available."
                        )
                    continue
                self.busy = False
                if packet and subject.build == self.app.build.get():
                    self.cache[subject] = packet
                    while len(self.cache) > 150:
                        self.cache.popitem(last=False)
                    if subject == self.desired and not self.on_closed:
                        self.desired = None
                        self.waiting = None
                        self.received(subject, packet)
                elif subject == self.desired:
                    self.pause()
                    if not self.packet:
                        self.canvas.empty = "No frame displayed.\n" + failure
                        self.canvas.refresh()
                    self.app.note(
                        "Playback paused. Check the tick, the active hero and the game version.",
                        GOLD,
                    )
                    self.status.set(
                        f"Tick {subject.tick} unavailable. {failure}  "
                        + (
                            f"Still showing tick {self.shown.tick}."
                            if self.shown
                            else ""
                        )
                    )
                    self.app.log(failure)
                if self.waiting and not self.on_closed:
                    self.request(self.waiting)
        finally:
            self.after(25, self.process)

    def draw_boxes(self):
        data = self.packet[0]
        if data["objects"] is None:
            self.canvas.objects = []
            self.items.delete(0, "end")
            self.items.insert("end", "  Turn on Boxes to measure.")
        else:
            chosen = set(self.app.classes())
            self.canvas.objects = [o for o in data["objects"] if o["class"] in chosen]
            objects_list(self.items, self.app.names, self.canvas.objects)
            if not self.canvas.objects:
                self.items.insert("end", "  No selected class in view.")
        self.canvas.refresh()

    def toggle(self):
        self.canvas.show_boxes = self.overlay.get()
        self.canvas.refresh()
        if (
            not self.preview
            and self.overlay.get()
            and (not self.shown or not self.shown.boxes or self.busy)
        ):
            self.request()

    def jump(self, delta):
        self.pause()
        try:
            self.tick.set(str(max(9, int(self.tick.get()) + delta)))
        except ValueError:
            self.tick.set("9")
        self.request()

    def pause(self):
        if self.preview:
            if self.preview.started is None:
                self.status.set("Preload cancelled. Completed frames are cached.")
                if not self.packet:
                    self.canvas.empty = "Preload cancelled. Press Play to start again."
                    self.canvas.refresh()
                self.app.note("Press Play to start again from the selected tick.")
            self.preview = None
            self.desired = self.waiting = None
        self.playing = False
        self.play_button.configure(text="Play")
        if self.after_play:
            self.after_cancel(self.after_play)
            self.after_play = None

    def play(self):
        if self.playing:
            self.pause()
            return
        view = self.current()
        if not view:
            return
        if self.preload.get() != "Off":
            self.preview = Preview.plan(
                view, int(self.step.get()), int(self.preload.get())
            )
        self.playing = True
        self.play_button.configure(text="Cancel" if self.preview else "Pause")
        self.request(self.preview.views[0] if self.preview else view)

    def schedule(self):
        if self.after_play:
            self.after_cancel(self.after_play)
        delay = max(1, round(1000 * (self.throttle - time.monotonic())))
        self.after_play = self.after(delay, self.next)

    def next(self):
        self.after_play = None
        if self.playing and self.shown:
            tick = self.shown.tick + int(self.step.get())
            if tick > int(float(self.scrub["to"])):
                self.pause()
                return
            self.tick.set(str(tick))
            self.request()

    def change_mode(self):
        if self.free.get():
            if not self.packet:
                self.free.set(False)
                self.status.set("Show a frame first, or enter X, Y, Z, pitch and yaw.")
                return
            self.pose = tuple(self.packet[0]["camera"][:5]) + (0.0,)
            self.hidden.set(False)
            self.hide_check.state(["disabled"])
        else:
            self.pose = None
            self.hide_check.state(["!disabled"])
        self.request()

    def move_to(self, pose):
        self.pose = pose
        self.free.set(True)
        self.hidden.set(False)
        self.hide_check.state(["disabled"])
        self.request()

    def apply_pose(self):
        try:
            p = tuple(map(float, self.pose_var.get().replace(",", " ").split()))
            lib.require(len(p) == 5, "Enter X, Y, Z, pitch and yaw.")
            self.move_to(p + (0.0,))
        except ValueError:
            self.status.set("Enter five numbers for X, Y, Z, pitch and yaw.")

    def key(self, event):
        key = event.keysym
        if key == "space":
            self.play()
        elif key.lower() == "b":
            self.overlay_check.invoke()
        elif (
            self.free.get()
            and self.pose
            and key in ("w", "a", "s", "d", "q", "e", "Left", "Right", "Up", "Down")
        ):
            self.move_to(move(self.pose, key))
        elif key in ("Left", "Right"):
            self.jump(1 if key == "Right" else -1)
        return "break"

    def grab(self, event):
        self.canvas.focus_set()
        self.drag_origin = (event.x, event.y, self.pose)

    def drag(self, event):
        if self.free.get() and self.drag_origin and self.drag_origin[2]:
            x, y, (a, b, c, pitch, yaw, roll) = self.drag_origin
            self.move_to(
                (
                    a,
                    b,
                    c,
                    max(-89, min(89, pitch + (event.y - y) * 0.15)),
                    (yaw - (event.x - x) * 0.15 + 180) % 360 - 180,
                    roll,
                )
            )

    def wheel(self, event):
        if self.free.get() and self.pose:
            self.move_to(move(self.pose, "w" if event.delta > 0 else "s"))

    def save(self):
        if not self.packet:
            self.status.set("Show a frame first.")
            return
        folder = filedialog.askdirectory(
            parent=self, title="Save preview and coordinates"
        )
        if folder:
            target = (
                Path(folder)
                / f"preview-{self.shown.match}-{self.shown.tick}-{time.time_ns()}"
            )
            target.mkdir()
            lib.atomic(target / "frame.png", self.packet[1])
            lib.save(target / "receipt.json", self.packet[0])
            self.status.set(f"Saved the clean PNG and measurement record to {target}")

    def close(self, then=None):
        if self.on_closed:
            return
        self.pause()
        self.waiting = self.desired = None
        self.on_closed = then
        self.reader.queue.put("close")


class Review(ttk.Frame):
    def __init__(self, parent, app):
        super().__init__(parent, padding=(12, 8))
        self.app = app
        self.root_dir = None
        self.records = []
        self.index = 0
        self.show = tk.BooleanVar(value=True)
        self.details = tk.StringVar(value="Select an exported dataset folder.")
        self.title = tk.StringVar(value="Dataset review")
        bar = ttk.Frame(self)
        bar.pack(fill="x", pady=(0, 10))
        label(bar, color=INK, size=13, bold=True, textvariable=self.title).pack(
            side="left"
        )
        btn(bar, "Open dataset…", self.choose, True).pack(side="right")
        btn(bar, "Verify", self.verify).pack(side="right", padx=6)
        btn(bar, "Open this camera", self.replay).pack(side="right")
        self.toggle = ttk.Checkbutton(
            bar, variable=self.show, text="Boxes", command=self.refresh
        )
        self.toggle.pack(side="right", padx=12)
        foot = ttk.Frame(self)
        foot.pack(side="bottom", fill="x", pady=8)
        btn(foot, "Previous", lambda: self.step(-1)).pack(side="left")
        btn(foot, "Next", lambda: self.step(1)).pack(side="left", padx=6)
        label(foot, color=SUB, textvariable=self.details).pack(side="left", padx=6)
        nav = ttk.Frame(self, padding=(12, 0, 0, 0))
        nav.pack(side="right", fill="y")
        label(nav, "Camera · Match · Tick · Split", INK, 10, True).pack(
            anchor="w", pady=(0, 4)
        )
        top = ttk.Frame(nav)
        top.pack(fill="both", expand=True)
        self.rows = scrolled(top, listbox(top, width=36, height=7))
        self.rows.bind("<<ListboxSelect>>", self.select)
        label(nav, "Labeled objects", INK, 11, True).pack(anchor="w", pady=(2, 4))
        info = ttk.Frame(nav)
        info.pack(fill="both", expand=True)
        self.objects = scrolled(info, listbox(info, width=32, height=6))
        self.canvas = Canvas(
            self,
            app.names,
            "Open a dataset to compare clean images and their YOLO annotations.",
        )
        self.canvas.pack(fill="both", expand=True)
        self.canvas.bind("<Left>", lambda _e: self.step(-1))
        self.canvas.bind("<Right>", lambda _e: self.step(1))
        self.canvas.bind("<Key-b>", lambda _e: self.toggle.invoke())
        self.canvas.link_objects(self.objects, self.app.note)

    def choose(self):
        path = filedialog.askdirectory(
            parent=self, title="Select a dataset or its job folder"
        )
        if path:
            self.open(Path(path))

    def open(self, path):
        import dataset

        if (path / "dataset").is_dir():
            path = path / "dataset"

        def inspect():
            records = dataset.ReviewIndex(path)
            report = dataset.verify(path, records)
            return report, records

        def display(bundle):
            report, records = bundle
            self.records = records
            self.root_dir = path
            self.index = 0
            self.rows.delete(0, "end")
            self.app.tabs.select(self)
            self.title.set(
                f"{len(records):,} frames    /    {sum(report['boxes'].values()):,} boxes"
            )
            for i in range(0, len(records), 500):
                self.rows.insert(
                    "end",
                    *[title for title, _, _ in records.entries[i : i + 500]],
                )
            self.draw()

        self.app.background("Checking dataset", inspect, display)

    def verify(self):
        if self.root_dir:
            self.app.command(["verify", str(self.root_dir)])
        else:
            self.choose()

    def select(self, _event):
        choice = self.rows.curselection()
        if choice and choice[0] != self.index:
            self.index = choice[0]
            self.draw()

    def step(self, delta):
        if self.records:
            self.index = (self.index + delta) % len(self.records)
            self.draw()

    def refresh(self):
        self.canvas.show_boxes = self.show.get()
        self.canvas.refresh()

    def draw(self):
        if not self.records:
            return
        r = self.records[self.index]
        self.rows.selection_clear(0, "end")
        self.rows.selection_set(self.index)
        self.rows.see(self.index)
        path = self.root_dir / "images" / r["split"] / (r["id"] + ".png")
        lib.require(lib.sha(path) == r["image"], "Image changed. Reopen this dataset.")
        self.canvas.show_boxes = self.show.get()
        self.canvas.frame(path.read_bytes(), r["objects"], exported=True)
        objects_list(self.objects, self.app.names, r["objects"])
        self.details.set(
            f"{self.index + 1:,} of {len(self.records):,}   ·   {r['split']}   ·   match {r['match']}   ·   tick {r['tick']:,}   ·   camera {r['view']}"
        )

    def replay(self):
        if self.records:
            r = self.records[self.index]
            if r["match"] not in self.app.records:
                self.app.report("Import this recording first.")
                return
            self.app.tabs.select(self.app.player)
            self.app.player.select(r["match"], tick=r["tick"])
            self.app.player.move_to(tuple(r["camera"][:6]))
