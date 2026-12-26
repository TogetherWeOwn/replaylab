"""Replay library and dataset profile editors shared with the command-line workflow."""

import datetime
import json
import re
import subprocess
import tkinter as tk
from pathlib import Path
from tkinter import filedialog, ttk

import dataset
import library as lib
from display import (
    BLUE,
    GOLD,
    INK,
    SEA,
    SUB,
    btn,
    combo,
    label,
    listbox,
    scrolled,
    short_name,
)


def numbers(s):
    return [int(i) for i in re.split(r"[\s,]+", s.strip()) if i]


def ids_text(ids):
    return ", ".join(map(str, ids))


class Library(ttk.Frame):
    def __init__(self, parent, app):
        super().__init__(parent, padding=(12, 8))
        self.app = app
        self.choose = tk.StringVar()
        self.query = tk.StringVar()
        self.count = tk.StringVar(value="2")
        self.info = tk.StringVar()
        self.remote = False
        self.public = []
        self.columns = ("ID", "Client", "Duration", "Size", "Heroes", "Source")
        ribbon = ttk.Frame(self)
        ribbon.pack(fill="x", pady=(0, 12))
        btn(ribbon, "Local library", self.local).pack(side="left")
        btn(ribbon, "Browse public replays", self.browse).pack(side="left", padx=6)
        self.search = ttk.Entry(ribbon, textvariable=self.query, width=17)
        self.search.pack(side="right")
        label(ribbon, "Find match", SUB).pack(side="right", padx=10)
        btn(ribbon, "Import .dem files…", self.ingest).pack(side="left")
        btn(ribbon, "Inspect file build…", self.inspect).pack(side="left", padx=6)
        self.query.trace_add("write", lambda *_: self.populate())
        bottom = ttk.Frame(self)
        bottom.pack(side="bottom", fill="x", pady=(10, 0))
        label(bottom, color=SUB, textvariable=self.info).pack(anchor="w", pady=(0, 9))
        buttons = ttk.Frame(bottom)
        buttons.pack(fill="x")
        self.replay_btn = btn(buttons, "Open in player", self.replay)
        self.replay_btn.pack(side="right")
        self.add = btn(buttons, "Use in dataset", self.use, True)
        self.add.pack(side="right", padx=7)
        self.get = btn(buttons, "Download selected", self.download)
        self.get.pack(side="left")
        label(buttons, "or collect", SUB).pack(side="left", padx=10)
        ttk.Spinbox(buttons, textvariable=self.count, from_=1, to=100, width=4).pack(
            side="left", ipady=4
        )
        btn(buttons, "compatible matches", self.collect).pack(side="left", padx=6)
        label(
            bottom,
            "Download by match ID   ·   separate multiple IDs with commas",
            SUB,
            9,
        ).pack(anchor="w", pady=(14, 4))
        exact = ttk.Frame(bottom)
        exact.pack(fill="x")
        ttk.Entry(exact, textvariable=self.choose).pack(
            side="left", fill="x", expand=True
        )
        btn(exact, "Download", lambda: self.download(numbers(self.choose.get()))).pack(
            side="right", padx=(8, 0)
        )
        pane = ttk.Frame(self)
        pane.pack(fill="both", expand=True)
        self.tree = scrolled(
            pane,
            ttk.Treeview(
                pane,
                columns=self.columns,
                show="headings",
                selectmode="extended",
                height=6,
            ),
        )
        for col, width in zip(self.columns, (150, 87, 115, 102, 255, 162)):
            self.tree.heading(col, text="Match" if col == "ID" else col, anchor="w")
            self.tree.column(
                col,
                width=width,
                minwidth=60,
                anchor="w",
                stretch=col in ("Source", "Heroes"),
            )
        self.tree.tag_configure("ready", foreground=SEA)
        self.tree.tag_configure("older", foreground=GOLD)
        self.tree.bind(
            "<Double-1>", lambda e: self.download() if self.remote else self.replay()
        )
        self.tree.bind("<<TreeviewSelect>>", lambda _e: self.update_info())
        self.tree.bind(
            "<Control-a>", lambda _e: self.tree.selection_set(self.tree.get_children())
        )

    def update_info(self):
        n = len(self.tree.get_children())
        checked = len(self.tree.selection())
        msg = (
            "Availability depends on the replay host."
            if self.remote
            else "Use Ctrl or Shift to select more than one. Gold rows need another client."
        )
        self.info.set(f"{checked} selected   /   {n:,} replays     ·     {msg}")

    def populate(self):
        self.tree.delete(*self.tree.get_children())
        look = self.query.get().strip()
        choice = self.app.client()
        available = {
            entry["client"]: key
            for key, entry in reversed(self.app.builds.items())
            if key in self.app.catalogs
        }
        data = self.public if self.remote else self.app.records.values()
        for row in data:
            mid = row["match_id"]
            if look and look not in str(mid):
                continue
            local = self.app.records.get(mid)
            client = local["client"] if local else "Check on fetch"
            names = (
                ", ".join(
                    short_name(f"hero_{i}", self.app.names)
                    for i in local.get("hero_ids", [])[:5]
                )
                if local
                else ""
            )
            if local and len(local.get("hero_ids", [])) > 5:
                names += f"  +{len(local['hero_ids']) - 5}"
            dur = row.get("duration_s")
            duration = f"{dur // 60}m {dur % 60:02}s" if dur else "—"
            size = f"{local['bytes'] / 1048576:.1f} MB" if local else "—"
            if not local:
                status = datetime.datetime.fromtimestamp(row["start_time"]).strftime(
                    "%b %d   %H:%M"
                )
                tag = "public"
            elif client == choice and self.app.build.get() in self.app.catalogs:
                status, tag = "On disk", "ready"
            else:
                status = (
                    f"Use {available[client]}"
                    if client in available
                    else f"Needs {client}"
                )
                tag = "older"
            self.tree.insert(
                "",
                "end",
                iid=str(mid),
                values=(mid, client, duration, size, names, status),
                tags=(tag,),
            )
        self.update_info()

    def local(self):
        self.remote = False
        self.query.set("")
        self.app.refresh()

    def browse(self):
        def show(rows):
            self.remote = True
            self.public = rows
            self.query.set("")
            self.populate()

        self.app.background(
            "Loading completed public replays", lambda: lib.recent(100), show
        )

    def options(self):
        return [
            "--build",
            self.app.build.get(),
            "--budget-gib",
            self.app.jobs.fields["budget_gib"].get(),
        ]

    def collect(self):
        self.app.command(["collect", self.count.get(), *self.options()], self.local)

    def download(self, ids=None):
        ids = self.chosen() if ids is None else ids
        lib.require(ids, "Select replays or enter match IDs first.")
        self.app.command(["download", *ids, *self.options()], self.local)

    def files(self):
        return filedialog.askopenfilenames(
            parent=self,
            title="Select public Deadlock replays",
            filetypes=[("Replay files", "*.dem")],
        )

    def ingest(self):
        paths = self.files()
        if paths:
            self.app.command(["import", *paths, *self.options()], self.local)

    def inspect(self):
        paths = self.files()
        if paths:
            self.app.command(
                ["inspect", *paths], lambda: self.app.tabs.select(self.app.activity)
            )

    def chosen(self):
        return [int(i) for i in self.tree.selection()]

    def replay(self):
        ids = self.chosen()
        lib.require(
            len(ids) == 1 and ids[0] in self.app.records,
            "Select one downloaded recording.",
        )
        mid = ids[0]
        self.app.player.select(mid)
        self.app.tabs.select(self.app.player)

    def use(self):
        ids = self.chosen()
        lib.require(ids, "Select one or more matches first.")
        known = [i for i in ids if i in self.app.records]
        mismatch = [
            str(i)
            for i in known
            if self.app.client() and self.app.records[i]["client"] != self.app.client()
        ]
        lib.require(
            not mismatch,
            "Choose the matching build before using " + ", ".join(mismatch),
        )
        jobs = self.app.jobs
        jobs.new(ids)
        jobs.download.set(len(known) < len(ids))
        self.app.tabs.select(jobs)


class Jobs(ttk.Frame):
    def __init__(self, parent, app):
        super().__init__(parent, padding=(12, 8))
        self.app = app
        self.fields = {
            k: tk.StringVar()
            for k in (
                "matches",
                "validation",
                "test",
                "start",
                "stop",
                "min_gap",
                "max_views",
                "study_stride",
                "size",
                "encounters",
                "budget_gib",
                "reserve_gib",
            )
        }
        self.download = tk.BooleanVar()
        self.shared = tk.BooleanVar()
        self.output = tk.StringVar()
        self.detail = tk.StringVar()
        self.advanced = {}
        self.grid_columnconfigure(0, weight=4)
        self.grid_columnconfigure(1, weight=2)
        self.grid_rowconfigure(1, weight=1)
        title = ttk.Frame(self)
        title.grid(row=0, column=0, columnspan=2, sticky="ew", pady=(0, 9))
        label(title, "Batch export", INK, 14, True).pack(side="left")
        for text, action in [
            ("Ultralytics ZIP…", self.platform),
            ("Annotate…", self.annotate),
            ("Save profile…", self.save),
            ("Load profile…", self.load),
            ("Advanced", self.edit),
            ("New", self.new),
        ]:
            btn(title, text, action).pack(side="right", padx=(5, 0))
        body = ttk.Frame(self)
        body.grid(row=1, column=0, sticky="nsew", padx=(0, 20))
        body.grid_columnconfigure(1, weight=1)
        body.grid_columnconfigure(3, weight=1)

        def field(row, col, key, title, options=(), wide=False):
            label(body, title, SUB).grid(
                row=row, column=col, sticky="w", padx=(8 if col else 0, 7), pady=4
            )
            var = self.fields[key]
            widget = (
                combo(body, var, options, width=10)
                if options
                else ttk.Entry(body, textvariable=var, width=11)
            )
            widget.grid(
                row=row,
                column=col + 1,
                columnspan=3 if wide else 1,
                sticky="ew",
                pady=4,
            )

        field(0, 0, "matches", "Match IDs", wide=True)
        field(1, 0, "validation", "Validation IDs", wide=True)
        field(2, 0, "test", "Test IDs", wide=True)
        ttk.Checkbutton(
            body, text="Fetch missing matches", variable=self.download
        ).grid(row=3, column=0, columnspan=2, sticky="w")
        ttk.Checkbutton(
            body, text="Share scenes across cameras", variable=self.shared
        ).grid(row=3, column=2, columnspan=2, sticky="w")
        field(
            4, 0, "encounters", "Encounters", ("all", "neutrals", "troopers", "summons")
        )
        field(4, 2, "size", "Image width", ("320", "640", "1280"))
        field(5, 0, "max_views", "Views / match")
        field(5, 2, "study_stride", "Study stride")
        field(6, 0, "start", "Start tick")
        field(6, 2, "stop", "Before tick")
        field(7, 0, "min_gap", "Min. gap (ticks)")
        field(7, 2, "budget_gib", "Library GiB")
        field(8, 0, "reserve_gib", "Keep free (GiB)")
        label(body, "0 views means all eligible cameras.", BLUE, 9).grid(
            row=8, column=2, columnspan=2, sticky="w", padx=8
        )
        self.advice = label(body, "", SUB, 9)
        self.advice.grid(row=9, column=0, columnspan=4, sticky="w", pady=(8, 0))
        side = ttk.Frame(self)
        side.grid(row=1, column=1, sticky="nsew")
        label(side, color=SEA, size=11, bold=True, textvariable=self.detail).pack(
            anchor="w"
        )
        keys = ttk.Frame(side)
        keys.pack(fill="x", pady=6)
        for text, k in [
            ("All", ""),
            ("Auto", "auto"),
            ("None", None),
            ("Heroes", "hero_"),
            ("NPCs", "npc"),
            ("Objectives", "objectives"),
        ]:
            btn(keys, text, lambda prefix=k: self.group(prefix)).pack(
                side="left", padx=(0, 4)
            )
        presets = ttk.Frame(side)
        presets.pack(fill="x")
        for text, key in [
            ("Shootable", "shootable"),
            ("Small only", "shootable-small"),
            ("Small + souls", "shootable-small-with-souls"),
            ("Open souls", "souls"),
            ("Exclude large", "exclude"),
        ]:
            btn(presets, text, lambda key=key: self.preset(key)).pack(side="left")
        find = ttk.Frame(side)
        find.pack(fill="x", pady=(0, 6))
        label(find, "Find class", SUB).pack(side="left", padx=(0, 6))
        self.query = tk.StringVar()
        self.query.trace_add("write", self.find_class)
        ttk.Entry(find, textvariable=self.query).pack(
            side="left", fill="x", expand=True
        )
        pane = ttk.Frame(side)
        pane.pack(fill="both", expand=True)
        self.classbox = scrolled(pane, listbox(pane, True, width=34, height=7))
        self.classbox.bind("<<ListboxSelect>>", lambda _: self.selection_info())
        self.populate_classes()
        bottom = ttk.Frame(self)
        bottom.grid(row=2, column=0, columnspan=2, sticky="ew", pady=(12, 0))
        dest = ttk.Frame(bottom)
        dest.pack(fill="x")
        label(dest, "Job folder", SUB).pack(side="left", padx=(0, 8))
        ttk.Entry(dest, textvariable=self.output).pack(
            side="left", fill="x", expand=True
        )
        btn(dest, "Browse…", self.folder).pack(side="left", padx=(8, 0))
        ops = ttk.Frame(bottom)
        ops.pack(fill="x", pady=(8, 0))
        self.run_button = btn(ops, "Generate / resume", self.run, True)
        self.run_button.pack(side="right")
        btn(ops, "Pause after batch", self.pause).pack(side="right", padx=6)
        btn(ops, "Plan cameras", lambda: self.run(plan=True)).pack(side="right")
        btn(
            ops, "Review", lambda: self.app.review.open(self.destination() / "dataset")
        ).pack(side="left")
        btn(ops, "Filter export…", self.filter).pack(side="left", padx=6)
        btn(ops, "Check masks", self.audit).pack(side="left")
        self.new()

    def find_class(self, *_args):
        query = self.query.get().strip().casefold()
        for i, k in enumerate(lib.ENTITIES):
            if query in k or query in short_name(k, self.app.names).casefold():
                self.classbox.yview(i)
                self.classbox.activate(i)
                self.selection_info()
                return
        self.detail.set("No class with that name")

    def hints(self):
        views = self.advanced["views"]
        if views:
            count = sum(len(ids) for ids in views.values())
            self.advice.configure(
                foreground=GOLD,
                text=f"Advanced fixes {count} camera choices across {len(views)} matches.\nThose choices override timing, spacing and view limits.",
            )
        elif self.advanced["plans"]:
            self.advice.configure(
                foreground=GOLD,
                text="Using the saved camera plans in Advanced.\nTheir study stride and encounter choices are fixed.",
            )
        else:
            self.advice.configure(
                foreground=SUB,
                text="All other matches go to training. Each match stays in one split.\nA higher study stride samples fewer fight moments.",
            )

    def populate_classes(self):
        current = self.selected() if self.classbox.size() else lib.CLASSES
        self.classbox.delete(0, "end")
        for i, k in enumerate(lib.ENTITIES):
            suffix = "  [review]" if k in lib.REVIEW else ""
            self.classbox.insert(
                "end", f"  {short_name(k, self.app.names)}{suffix}   ·   {k}"
            )
            if k in current:
                self.classbox.selection_set(i)
        self.selection_info()

    def preset(self, name):
        spec = lib.read(lib.HERE / "targets.json")
        keys = set(
            self.selected()
            if name == "exclude"
            else spec["shootable_for_souls" if name == "souls" else "shootable"]
        )
        if name == "shootable-small-with-souls":
            keys.add("soul_ready")
        if name in ("exclude", "shootable-small", "shootable-small-with-souls"):
            keys.difference_update(spec["large"])
        self.classbox.selection_clear(0, "end")
        for i, k in enumerate(lib.ENTITIES):
            if k in keys:
                self.classbox.selection_set(i)
        self.selection_info()

    def group(self, prefix):
        self.classbox.selection_clear(0, "end")
        for i, k in enumerate(lib.ENTITIES):
            if prefix is not None and (
                prefix == ""
                or (prefix == "hero_" and k in lib.CLASSES and k.startswith(prefix))
                or (prefix == "auto" and k in lib.SELECTABLE)
                or (prefix == "npc" and k in lib.CLASSES and not k.startswith("hero_"))
                or (prefix == "objectives" and k in lib.EXTRA_CLASSES)
            ):
                self.classbox.selection_set(i)
        self.selection_info()

    def selected(self):
        return [lib.ENTITIES[i] for i in self.classbox.curselection()]

    def selection_info(self):
        self.detail.set(
            f"{len(self.selected())} of {len(lib.ENTITIES)} selected  ·  "
            f"{sum(k in lib.REVIEW for k in self.selected())} need review"
        )

    def new(self, ids=()):
        fresh = dataset.DEFAULT | {
            "matches": list(ids),
            "validation": list(ids[-1:]) if len(ids) > 1 else [],
            "build": self.app.build.get(),
            "study_stride": 16,
        }
        self.apply(fresh)
        self.output.set(
            str(
                lib.STORE
                / "exports"
                / datetime.datetime.now().strftime("batch-%Y%m%d-%H%M%S-%f")
            )
        )

    def apply(self, config):
        c = dataset.DEFAULT | config
        for key, var in self.fields.items():
            value = c[key]
            if key == "stop" and value == dataset.DEFAULT["stop"]:
                value = "end"
            var.set(ids_text(value) if isinstance(value, list) else str(value))
        self.app.build.set(c["build"])
        self.download.set(c["download"])
        self.shared.set(c["share_scene"])
        self.profile_keys = list(c["classes"])
        names = dataset.requested(self.profile_keys)
        self.classbox.selection_clear(0, "end")
        for i, name in enumerate(lib.ENTITIES):
            if name in names:
                self.classbox.selection_set(i)
        self.selection_info()
        self.advanced = {k: c[k] for k in ("files", "plans", "views")}
        self.hints()

    def profile(self):
        result = self.advanced | {
            "build": self.app.build.get(),
            "download": self.download.get(),
            "share_scene": self.shared.get(),
            "classes": self.selected(),
        }
        for name, val in self.fields.items():
            raw = val.get().strip()
            if name == "stop" and raw.lower() in ("end", ""):
                result[name] = dataset.DEFAULT["stop"]
            elif isinstance(dataset.DEFAULT[name], list):
                result[name] = numbers(raw)
            elif isinstance(dataset.DEFAULT[name], int):
                result[name] = int(raw)
            else:
                result[name] = raw
        if result["classes"] == dataset.requested(self.profile_keys):
            result["classes"] = self.profile_keys
        elif result["classes"] == lib.CLASSES:
            result["classes"] = ["*"]
        elif result["classes"] == lib.SELECTABLE:
            result["classes"] = ["all"]
        elif result["classes"] == lib.ENTITIES:
            result["classes"] = ["everything"]
        return dataset.check(result)

    def load(self):
        file = filedialog.askopenfilename(
            parent=self,
            title="Open dataset profile",
            initialdir=lib.HERE,
            filetypes=[("ReplayLab profile", "*.json")],
        )
        if file:
            self.load_profile(Path(file))

    def load_profile(self, path):
        self.apply(dataset.check(lib.read(path)))
        self.app.note(
            f"Profile loaded from {path.name}. Check the job folder before starting."
        )
        if path.name == "job.json" and (path.parent / "work").exists():
            self.output.set(str(path.parent))

    def save(self):
        profile = self.profile()
        file = filedialog.asksaveasfilename(
            parent=self,
            title="Save profile",
            defaultextension=".json",
            filetypes=[("ReplayLab profile", "*.json")],
        )
        if file:
            lib.save(Path(file), profile)
            self.app.note(f"Saved {file}")

    def edit(self):
        popup = tk.Toplevel(self)
        popup.title("Replay files and camera plans")
        popup.geometry("610x450")
        popup.configure(background="#111921")
        popup.transient(self)
        label(
            popup, "Files, saved plans and explicit camera indices", INK, 12, True
        ).pack(anchor="w", padx=14, pady=10)
        editor = tk.Text(
            popup,
            bg="#0a1017",
            fg=INK,
            insertbackground=INK,
            font=("Consolas", 10),
            height=9,
        )
        editor.pack(fill="both", expand=True, padx=14)
        editor.insert("1.0", json.dumps(self.advanced, indent=2))

        def commit():
            obj = json.loads(editor.get("1.0", "end"))
            lib.require(
                obj.keys() == self.advanced.keys()
                and isinstance(obj["files"], list)
                and isinstance(obj["plans"], dict)
                and isinstance(obj["views"], dict),
                "Use files, plans and views.",
            )
            self.advanced = obj
            self.hints()
            popup.destroy()

        btn(popup, "Apply", commit, True).pack(anchor="e", padx=14, pady=12)

    def folder(self):
        path = filedialog.askdirectory(
            parent=self,
            title="Choose a new job folder or an existing job to resume",
            mustexist=False,
        )
        if path:
            self.output.set(path)
            profile = Path(path) / "job.json"
            if profile.is_file():
                self.load_profile(profile)

    def destination(self):
        value = self.output.get().strip()
        lib.require(
            value and Path(value).is_absolute(), "Choose an absolute job folder."
        )
        return Path(value)

    def annotate(self, path=None):
        lib.require(
            lib.EDITOR.is_file(), "Install replaylab-annotate.exe beside replaylab.exe"
        )
        if not path:
            path = filedialog.askdirectory(
                parent=self, title="Open a job, dataset or image folder"
            )
        if path:
            subprocess.Popen(
                [lib.EDITOR, Path(path).resolve()],
                creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0),
            )

    def platform(self):
        path = filedialog.askdirectory(
            parent=self, title="Choose a completed job or dataset"
        )
        if path:
            output = filedialog.asksaveasfilename(
                parent=self,
                title="Choose a new Ultralytics ZIP",
                defaultextension=".zip",
                filetypes=[("Training dataset", "*.zip")],
                initialfile=Path(path).name + ".zip",
            )
            if output:
                self.app.command(["platform", path, output])

    def run(self, plan=False):
        profile = self.profile()
        root = self.destination()
        incoming = (
            lib.STORE
            / "profiles"
            / (datetime.datetime.now().strftime("%Y%m%d-%H%M%S-%f") + ".json")
        )
        lib.save(incoming, profile)
        if plan:
            self.app.command(["plan", incoming])
        else:
            self.app.command(
                ["run", incoming, root],
                (lambda: self.annotate(root))
                if dataset.needs_review(profile)
                else (lambda: self.app.review.open(root / "dataset")),
                job=root,
            )

    def pause(self):
        lib.require(
            self.app.job_folder is not None, "There is no active dataset batch."
        )
        (self.app.job_folder / "pause.request").touch()
        self.app.note("Requested pause after the current native batch.")

    def filter(self):
        source = self.destination() / "dataset"
        lib.require(
            self.selected() and (source / "report.json").is_file(),
            "Select classes and an existing job.",
        )
        path = filedialog.askdirectory(
            parent=self,
            mustexist=False,
            title="Select a new destination for the subset",
        )
        if path:
            self.app.command(
                ["filter", source, path, *self.selected()],
                lambda: self.app.review.open(Path(path)),
            )

    def audit(self):
        self.app.command([self.destination()], script="check_export.py")
