"""ReplayLab Studio preview, dataset letterbox projection and selection."""

import math
import tkinter as tk
from tkinter import font, ttk

BG = "#111921"
PANEL = "#1a2732"
DARK = "#0a1017"
LINE = "#30424e"
INK = "#e9f1f3"
SUB = "#a0b7c4"
SEA = "#5de2bf"
BLUE = "#79bfff"
GOLD = "#ffca77"
CORAL = "#ff9676"


def setup(root):
    root.configure(background=BG)
    root.option_add("*Font", "{Segoe UI} 10")
    root.option_add("*TCombobox*Listbox.background", PANEL)
    root.option_add("*TCombobox*Listbox.foreground", INK)
    root.option_add("*TCombobox*Listbox.selectBackground", "#285362")
    style = ttk.Style(root)
    style.theme_use("clam")
    style.configure(
        ".",
        font=("Segoe UI", 10),
        background=BG,
        foreground=INK,
        troughcolor=DARK,
        bordercolor=LINE,
        lightcolor=BG,
        darkcolor=BG,
        fieldbackground=DARK,
        insertcolor=INK,
        focuscolor=BLUE,
    )
    style.configure("TNotebook", tabmargins=(0, 0, 0, 6), borderwidth=0)
    style.configure(
        "TNotebook.Tab",
        padding=(19, 9),
        foreground=SUB,
        background=BG,
        borderwidth=0,
        font=("Segoe UI Semibold", 11),
    )
    style.map(
        "TNotebook.Tab",
        padding=[("selected", (19, 9)), ("!selected", (19, 9))],
        background=[("selected", PANEL), ("active", LINE)],
        foreground=[("selected", SEA), ("active", INK)],
    )
    style.configure(
        "TButton",
        background=LINE,
        borderwidth=0,
        anchor="center",
        padding=(10, 7),
        font=("Segoe UI Semibold", 10),
    )
    style.map(
        "TButton",
        background=[("disabled", PANEL), ("pressed", "#38717b"), ("active", "#365867")],
        foreground=[("disabled", SUB)],
    )
    style.configure("Primary.TButton", background=SEA, foreground=DARK)
    style.map(
        "Primary.TButton",
        background=[("disabled", LINE), ("pressed", "#46bca7"), ("active", "#93f8de")],
    )
    style.configure("TEntry", padding=6)
    style.configure("TCombobox", padding=5, arrowcolor=SEA)
    style.map(
        "TCombobox",
        fieldbackground=[("readonly", DARK)],
        foreground=[("readonly", INK)],
        selectbackground=[("readonly", DARK)],
        selectforeground=[("readonly", INK)],
        background=[("active", LINE)],
    )
    style.configure(
        "TCheckbutton",
        indicatorbackground=DARK,
        indicatorforeground=DARK,
        padding=(0, 5),
        indicatorsize=14,
    )
    style.map(
        "TCheckbutton",
        background=[("active", BG)],
        indicatorbackground=[("selected", SEA)],
    )
    style.configure("TScale", background=SEA)
    style.configure(
        "Treeview",
        background=DARK,
        fieldbackground=DARK,
        rowheight=31,
        foreground=INK,
        borderwidth=0,
    )
    style.map(
        "Treeview",
        background=[("selected", "#244f59")],
        foreground=[("selected", "#b3ffea")],
    )
    style.configure(
        "Treeview.Heading",
        foreground=SUB,
        background=PANEL,
        padding=6,
        borderwidth=0,
        font=("Segoe UI Semibold", 10),
        anchor="w",
    )
    style.map("Treeview.Heading", background=[("active", LINE)])
    style.configure("Vertical.TScrollbar", background=LINE, arrowcolor=SUB)
    style.configure("TProgressbar", background=SEA)


def label(parent, text="", color=INK, size=10, bold=False, **kw):
    return ttk.Label(
        parent,
        text=text,
        foreground=color,
        font=("Segoe UI Semibold" if bold else "Segoe UI", size),
        **kw,
    )


def btn(parent, text, command, primary=False, **kw):
    return ttk.Button(
        parent,
        text=text,
        command=command,
        style="Primary.TButton" if primary else "TButton",
        **kw,
    )


def combo(parent, variable, values, width=18):
    return ttk.Combobox(
        parent, textvariable=variable, values=values, state="readonly", width=width
    )


def listbox(parent, multi=False, **kw):
    return tk.Listbox(
        parent,
        bg=DARK,
        fg=INK,
        font=("Segoe UI", 10),
        selectbackground="#244f59",
        selectforeground="#c2ffed",
        bd=0,
        highlightthickness=1,
        highlightbackground=LINE,
        highlightcolor=BLUE,
        exportselection=False,
        selectmode="multiple" if multi else "browse",
        activestyle="none",
        **kw,
    )


def scrolled(parent, widget):
    bar = ttk.Scrollbar(parent, orient="vertical", command=widget.yview)
    widget.configure(yscrollcommand=bar.set)
    bar.pack(side="right", fill="y")
    widget.pack(side="left", fill="both", expand=True)
    return widget


def short_name(key, names):
    if not key:
        return "Other model"
    name = names.get(key)
    if name:
        return name.removeprefix("Neutral ") if key.startswith("neutral_") else name
    return (
        key.removeprefix("neutral_").removeprefix("trooper_").replace("_", " ").title()
    )


def tint(key):
    if not key:
        return SUB
    return {"hero": SEA, "neutral": GOLD, "trooper": BLUE, "summon": CORAL}.get(
        key.split("_")[0], SUB
    )


def caption_bounds(rect, size, canvas, occupied):
    """Keep a label beside its box and out of every measured silhouette."""
    left, top, right, bottom = rect
    width, height = size
    cw, ch = canvas
    if width > cw:
        return None
    for y in (top - height - 3, bottom + 3):
        for origin in ((left + right - width) / 2, left, right - width):
            x = max(0, min(cw - width, origin))
            if 0 <= y <= ch - height and all(
                x + width + 2 <= l or x >= r + 2 or y + height + 2 <= t or y >= b + 2
                for l, t, r, b in occupied
            ):
                return (x, y, x + width, y + height)
    return None


class Canvas(tk.Canvas):
    def __init__(self, parent, names, empty):
        super().__init__(
            parent,
            background=DARK,
            width=380,
            height=235,
            highlightthickness=0,
            takefocus=True,
        )
        self.names = names
        self.empty = empty
        self.raw = self.photo = None
        self.show_boxes = True
        self.objects = []
        self.face = font.Font(self, family="Segoe UI Semibold", size=9)
        self.bind("<Configure>", lambda _e: self.refresh())
        self.bind("<Button-1>", lambda _e: self.focus_set())
        self.splits = False

    def link_objects(self, rows, note):
        def highlight(index):
            rects = self.find_withtag("rect")
            for i, rect in enumerate(rects):
                self.itemconfigure(rect, width=4 if i == index else 2)
            if index is None or index >= len(self.objects):
                return
            item = self.objects[index]
            name = short_name(item["class"], self.names)
            l, t, r, b = item["bbox"]
            native = 1280 if self.splits else self.raw.width()
            note(
                f"{name}  ·  #{item['id']}  ·  {item['pixels']:,} visible pixels"
                f"  ·  X [{l}, {r})  Y [{t}, {b})  ·  {native} × {native * 9 // 16}"
            )

        def pick(event):
            if not self.show_boxes or not self.raw:
                return
            hits = []
            for i, rect in enumerate(self.find_withtag("rect")):
                left, top, right, bottom = self.coords(rect)
                if left <= event.x < right and top <= event.y < bottom:
                    hits.append(((right - left) * (bottom - top), i))
            rows.selection_clear(0, "end")
            index = min(hits)[1] if hits else None
            if index is not None:
                rows.selection_set(index)
                rows.see(index)
            highlight(index)

        rows.bind(
            "<<ListboxSelect>>",
            lambda _e: highlight(next(iter(rows.curselection()), None)),
        )
        self.bind("<Button-1>", pick, add="+")

    def frame(self, png, objects, *, exported=False):
        self.raw = tk.PhotoImage(master=self, data=png, format="png")
        self.photo = None
        self.splits = exported
        self.objects = objects
        self.refresh()

    def refresh(self):
        self.delete("all")
        cw, ch = self.winfo_width(), self.winfo_height()
        if self.raw is None:
            self.create_text(
                cw / 2,
                ch / 2,
                text=self.empty,
                fill=SUB,
                font=("Segoe UI", 12),
                justify="center",
                width=max(200, cw - 80),
            )
            return
        w, h = self.raw.width(), self.raw.height()
        pad = (h - w * 9 // 16) // 2 if self.splits else 0
        height = h - pad * 2
        k = min(cw / w, ch / height)
        zoom, sub = next(
            (
                (a, b)
                for a, b in (
                    (5, 1),
                    (4, 1),
                    (3, 1),
                    (5, 2),
                    (2, 1),
                    (3, 2),
                    (4, 3),
                    (1, 1),
                    (3, 4),
                    (2, 3),
                    (1, 2),
                    (1, 3),
                )
                if a / b <= k and a * a * height * w <= 9_000_000
            ),
            (1, max(1, math.ceil(1 / max(k, 0.01)))),
        )
        scale = zoom / sub
        if self.photo is None or self.scale != scale:
            self.scale = scale
            if not pad and scale == 1:
                self.photo = self.raw
            else:
                enlarged = tk.PhotoImage(master=self)
                self.tk.call(
                    str(enlarged),
                    "copy",
                    str(self.raw),
                    "-from",
                    0,
                    pad,
                    w,
                    h - pad,
                    "-zoom",
                    zoom,
                    zoom,
                )
                self.photo = enlarged.subsample(sub) if sub > 1 else enlarged
        x0 = (cw - self.photo.width()) // 2
        y0 = (ch - self.photo.height()) // 2
        self.create_image(x0, y0, image=self.photo, anchor="nw")
        if not self.show_boxes:
            return
        scale *= w / 1280 if self.splits else 1
        rects = [
            (x0 + l * scale, y0 + t * scale, x0 + r * scale, y0 + b * scale)
            for l, t, r, b in (obj["bbox"] for obj in self.objects)
        ]
        occupied = rects.copy()
        ht = self.face.metrics("linespace") + 4
        for obj, rect in zip(self.objects, rects, strict=True):
            key = obj["class"]
            color = tint(key)
            self.create_rectangle(*rect, outline=color, width=2, tags="rect")
            caption = short_name(key, self.names)
            width = self.face.measure(caption) + 10
            bounds = caption_bounds(rect, (width, ht), (cw, ch), occupied)
            if bounds is None:
                # The full name, entity and pixel count remain in the object list.
                continue
            occupied.append(bounds)
            x, y, _, _ = bounds
            self.create_rectangle(*bounds, fill=color, outline="", tags="name")
            self.create_text(
                x + 5,
                y + ht / 2,
                text=caption,
                fill=DARK,
                font=self.face,
                anchor="w",
                tags="name",
            )
        self.tag_raise("name")
