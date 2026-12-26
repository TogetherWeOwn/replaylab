"""ReplayLab Studio on Windows. The desktop uses the same profile and CLI as unattended jobs."""

import argparse
import os
import queue
import subprocess
import sys
import threading
import tkinter as tk
import traceback
from datetime import datetime
from pathlib import Path
from tkinter import ttk

import library as lib
from display import CORAL, DARK, GOLD, INK, SEA, SUB, btn, combo, label, setup
from panels import Jobs, Library
from viewer import Replay, Review


def command_line(args, script="cli.py"):
    python = (
        Path(sys.executable).with_name("python.exe")
        if os.name == "nt"
        else sys.executable
    )
    return [str(python), "-B", "-u", str(lib.HERE / script), *map(str, args)]


class Studio:
    def __init__(self, root):
        self.root = root
        root.title("ReplayLab Studio")
        setup(root)
        root.geometry(
            f"{min(1280, root.winfo_screenwidth() - 60)}x{min(830, root.winfo_screenheight() - 95)}"
        )
        root.minsize(975, 635)
        self.names = {}
        self.records = {}
        self.builds = {}
        self.catalogs = {}
        self.active_game = None
        self.events = queue.Queue()
        self.running = False
        self.closing = False
        self.job_folder = None
        self.last_error = ""
        self.build = tk.StringVar(value="installed")
        self.msg = tk.StringVar(value="Reading local replays…")
        self.client_info = tk.StringVar()
        bar = ttk.Frame(root, padding=(20, 12, 20, 10))
        bar.pack(fill="x")
        label(bar, "Replay", INK, 18, True).pack(side="left")
        label(bar, "Lab", SEA, 18, True).pack(side="left")
        label(bar, "STUDIO", SUB, 10, True).pack(side="left", padx=(8, 0), pady=(7, 0))
        btn(bar, "Save build", lambda: self.command(["save-build"], self.refresh)).pack(
            side="right"
        )
        self.buildlist = combo(bar, self.build, ["installed"], 14)
        self.buildlist.pack(side="right", padx=9)
        label(bar, "Use build", SUB).pack(side="right")
        label(bar, color=SEA, textvariable=self.client_info).pack(side="right", padx=20)
        footer = ttk.Frame(root, padding=(20, 7, 20, 10))
        footer.pack(side="bottom", fill="x")
        self.indicator = ttk.Progressbar(footer, mode="indeterminate", length=80)
        self.indicator.pack(side="right")
        self.message = label(footer, textvariable=self.msg, color=SUB, size=10)
        self.message.pack(fill="x", side="left", expand=True)
        self.tabs = ttk.Notebook(root)
        self.tabs.pack(expand=True, fill="both", padx=10)
        self.library = Library(self.tabs, self)
        self.jobs = Jobs(self.tabs, self)
        self.player = Replay(self.tabs, self)
        self.review = Review(self.tabs, self)
        self.activity = ttk.Frame(self.tabs, padding=12)
        for tab, name in [
            (self.library, "Replays"),
            (self.jobs, "Dataset"),
            (self.player, "Player"),
            (self.review, "Review"),
            (self.activity, "Activity"),
        ]:
            self.tabs.add(tab, text=name)
        self.tabs.bind("<<NotebookTabChanged>>", self.tab_changed)
        self.build.trace_add("write", self.change_build)
        links = ttk.Frame(self.activity)
        links.pack(fill="x", pady=(0, 8))
        label(links, "Job output", INK, 14, True).pack(side="left")
        btn(links, "Open data folder", lambda: os.startfile(str(lib.STORE))).pack(
            side="right"
        )
        btn(
            links, "Open guide", lambda: os.startfile(str(lib.HERE / "README.md"))
        ).pack(side="right", padx=6)
        self.console = tk.Text(
            self.activity,
            background=DARK,
            foreground=INK,
            padx=15,
            pady=14,
            wrap="word",
            height=10,
            width=70,
            font=("Consolas", 10),
            relief="flat",
            state="disabled",
            selectbackground="#295267",
        )
        scroll = ttk.Scrollbar(self.activity, command=self.console.yview)
        scroll.pack(side="right", fill="y")
        self.console.configure(yscrollcommand=scroll.set)
        self.console.pack(expand=True, fill="both")
        self.console.tag_config("bad", foreground=CORAL)
        self.console.tag_config("ok", foreground=SEA)
        root.protocol("WM_DELETE_WINDOW", self.shutdown)
        root.report_callback_exception = self.callback_exception
        root.after(40, self.drain)
        self.refresh()

    def tab_changed(self, _e):
        if self.tabs.select() != str(self.player):
            self.player.pause()
        elif self.player.packet:
            self.player.draw_boxes()

    def client(self):
        return self.builds.get(self.build.get(), {}).get("client")

    def change_build(self, *_args):
        key = self.build.get()
        chosen = self.builds.get(key, {})
        if self.active_game is not None and self.active_game != (key, chosen):
            self.player.change_game()
        self.active_game = key, chosen
        self.names.clear()
        self.names.update(lib.EXTRA_CLASSES)
        self.names.update(lib.REVIEW)
        self.names.update(self.catalogs.get(key, {}))
        self.client_info.set(
            f"Client {chosen['client']}   /   {chosen['build']}"
            + ("" if key in self.catalogs else "  ·  unavailable")
            if chosen
            else "Build unavailable"
        )
        self.jobs.populate_classes()
        self.library.populate()
        match = self.player.match.get()
        if match.isdigit() and int(match) in self.records:
            selected = self.player.heroes.get(self.player.hero.get())
            self.player.hero_choices(int(match), selected)

    def classes(self):
        return self.jobs.selected()

    def refresh(self):
        def load():
            records = {r["match_id"]: r for r in lib.local()}
            versions, errors = lib.builds()
            profiles = lib.capture_profiles()
            catalogs = {}
            for key, info in versions.items():
                if profiles.get(info["build"]) != info["client"]:
                    errors.append(f"No capture profile for build {info['build']}.")
                    continue
                try:
                    roster = lib.targets(key)
                    lib.require(
                        (roster["build"], roster["client"])
                        == (info["build"], info["client"]),
                        "The game changed during discovery.",
                    )
                    catalogs[key] = roster["names"]
                except (OSError, ValueError, RuntimeError, KeyError) as error:
                    errors.append(f"Build {key} unavailable. {error}")
            return records, versions, catalogs, errors

        def display(result):
            first = not self.builds and not self.records
            self.records, self.builds, self.catalogs, errors = result
            self.buildlist.configure(values=list(self.builds) or ["installed"])
            if first and self.catalogs and self.build.get() not in self.catalogs:
                self.build.set(next(iter(self.catalogs)))
            else:
                self.change_build()
            self.player.set_records()
            for issue in errors:
                self.log(issue, "bad")
            if errors and not self.catalogs:
                self.report(" ".join(errors))
            elif errors:
                self.note(
                    f"Using {self.build.get()}. Some game versions are unavailable. See Activity.",
                    GOLD,
                )
            else:
                self.note(
                    f"{len(self.records)} local replays   ·   {len(lib.ENTITIES)} classes   ·   Choose a match to begin."
                )

        self.background("Reading local library", load, display)

    def log(self, line, tag=None):
        self.console.configure(state="normal")
        self.console.insert("end", str(line).rstrip() + "\n", tag or "")
        if int(self.console.index("end-1c").split(".")[0]) > 4000:
            self.console.delete("1.0", "500.0")
        self.console.see("end")
        self.console.configure(state="disabled")

    def note(self, text, color=SUB):
        line = " ".join(str(text).split())
        self.msg.set(line[:113] + "…" if len(line) > 114 else line)
        self.message.configure(foreground=color)

    def report(self, err):
        self.last_error = str(err)
        self.note(str(err), CORAL)
        self.log(err, "bad")

    def callback_exception(self, kind, error, tb):
        self.report(error)
        if not isinstance(error, (ValueError, OSError)):
            self.log("".join(traceback.format_exception(kind, error, tb)), "bad")

    def background(self, title, job, done=None, folder=None, release=False):
        if self.running or self.closing:
            self.note("A task is already running. See Activity for progress.", GOLD)
            return
        self.running = True
        self.last_error = ""
        self.indicator.start(14)
        self.note(title, SEA)
        self.log(f"\n{datetime.now():%H:%M:%S}   {title}", "ok")
        self.job_folder = folder

        def run():
            try:
                self.events.put(("done", job(), done))
            except Exception as error:
                self.events.put(("failed", str(error) or type(error).__name__, None))

        def start():
            threading.Thread(target=run, daemon=True).start()

        if release:
            self.player.close(then=start)
        else:
            start()

    def command(self, args, done=None, job=None, script="cli.py"):
        cmd = command_line(args, script)

        def run():
            self.events.put(("log", subprocess.list2cmdline(cmd), None))
            env = dict(os.environ, PYTHONIOENCODING="utf-8")
            with subprocess.Popen(
                cmd,
                cwd=lib.HERE,
                text=True,
                encoding="utf-8",
                errors="replace",
                env=env,
                creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0),
                stdin=subprocess.DEVNULL,
                stderr=subprocess.STDOUT,
                stdout=subprocess.PIPE,
            ) as task:
                line = ""
                for raw in task.stdout:
                    if raw.strip():
                        line = raw.strip()
                        self.events.put(("progress", line, None))
                if task.wait():
                    raise RuntimeError(line or f"Command exited with {task.returncode}")

        title = (
            "Checking saved masks"
            if script != "cli.py"
            else f"ReplayLab   /   {args[0]}"
        )
        self.background(
            title, run, lambda _r: done() if done else None, folder=job, release=True
        )

    def drain(self):
        try:
            for _ in range(100):
                if self.events.empty():
                    break
                kind, msg, fn = self.events.get_nowait()
                if kind in ("log", "progress"):
                    self.log(msg)
                    if kind == "progress":
                        self.note(msg)
                    continue
                self.running = False
                self.job_folder = None
                self.indicator.stop()
                if kind == "failed":
                    self.report(msg)
                else:
                    self.note("Finished. Details are in Activity.", SEA)
                    self.log("Finished", "ok")
                    if fn:
                        fn(msg)
        finally:
            if not self.closing:
                self.root.after(45, self.drain)

    def shutdown(self):
        if self.running:
            self.note(
                "Wait for the current task to finish or use Pause after batch.", GOLD
            )
            return
        if self.closing:
            return
        self.closing = True
        self.player.pause()
        self.player.waiting = self.player.desired = None
        self.player.reader.queue.put("exit")
        self.note("Closing offline replay…")

        def finish():
            if self.player.reader.thread.is_alive():
                self.root.after(100, finish)
            else:
                self.root.destroy()

        finish()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    source = parser.add_mutually_exclusive_group()
    source.add_argument("--view", metavar=("MATCH", "HERO", "TICK"), nargs=3, type=int)
    source.add_argument("--profile", type=Path)
    source.add_argument("--dataset", type=Path)
    parser.add_argument("--hidden", action="store_true")
    parser.add_argument("--width", type=int, choices=[640, 1280], default=640)
    args = parser.parse_args()
    lib.STORE.mkdir(parents=True, exist_ok=True)
    root = tk.Tk()
    app = Studio(root)

    def open_start():
        if app.running:
            root.after(100, open_start)
            return
        if args.view:
            mid, hero, tick = args.view
            lib.require(mid in app.records, "Import the requested match first.")
            app.tabs.select(app.player)
            app.player.select(mid, hero, tick)
            app.player.hidden.set(args.hidden)
            app.player.resolution.set(str(args.width))
            app.player.request()
        elif args.profile:
            app.jobs.load_profile(args.profile)
            app.tabs.select(app.jobs)
        elif args.dataset:
            app.review.open(args.dataset)

    root.after(80, open_start)
    root.mainloop()


if __name__ == "__main__":
    main()
