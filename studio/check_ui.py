"""Exercise the installed app on a completed Studio job with a real Tk event loop."""

import argparse
import time
import tkinter as tk
from pathlib import Path

import dataset
import library as lib
from gui import Studio


def check_captions(canvas):
    protected = [canvas.coords(i) for i in canvas.find_withtag("rect")]
    for label in canvas.find_withtag("name"):
        if canvas.type(label) != "rectangle":
            continue
        x1, y1, x2, y2 = canvas.coords(label)
        lib.require(
            all(x2 <= x or y2 <= y or x1 >= r or y1 >= b for x, y, r, b in protected),
            "A caption overlaps another label or a measured target",
        )
        protected.append((x1, y1, x2, y2))


def trial(app, root, job, native, public):
    yield lambda: not app.running
    lib.require(not app.last_error, app.last_error)
    source = dataset.check(lib.read(job / "job.json"))
    mids = source["matches"]
    app.library.tree.selection_set([str(i) for i in mids])
    app.library.add.invoke()
    lib.require(
        app.jobs.profile()["matches"] == sorted(mids, reverse=True)
        or set(app.jobs.profile()["matches"]) == set(mids),
        "Multi-selection failed",
    )
    app.jobs.group("hero_")
    lib.require(len(app.classes()) == 44, "Unexpected hero list")
    app.jobs.group("npc")
    lib.require(len(app.classes()) == 19, "Unexpected NPC list")
    app.jobs.group("objectives")
    lib.require(app.classes() == list(lib.EXTRA_CLASSES), "Wrong objective selection")
    app.jobs.group("auto")
    lib.require(app.jobs.profile()["classes"] == ["all"], "Auto changed")
    app.jobs.group("")
    lib.require(
        app.jobs.profile()["classes"] == ["everything"], "Incomplete All profile"
    )
    app.jobs.load_profile(job / "job.json")
    lib.require(app.jobs.profile() == source, "GUI changed the CLI profile")
    app.jobs.shared.set(not source["share_scene"])
    lib.require(
        app.jobs.profile() == source | {"share_scene": not source["share_scene"]},
        "Shared scene toggle changed other settings",
    )
    app.jobs.shared.set(source["share_scene"])
    print(
        "PASS library, build, classes, profile",
        len(app.records),
        len(app.names),
        flush=True,
    )
    app.jobs.run_button.invoke()
    yield lambda: not app.running
    lib.require(
        not app.last_error and app.review.records, app.last_error or "No review"
    )
    for i in range(min(6, len(app.review.records))):
        rec = app.review.records[i]
        canvas = app.review.canvas
        lib.require(
            len(canvas.find_withtag("rect")) == len(rec["objects"]), "Overlay count"
        )
        check_captions(canvas)
        app.review.toggle.invoke()
        lib.require(not canvas.find_withtag("rect"), "Overlay still visible")
        app.review.toggle.invoke()
        lib.require(canvas.find_withtag("rect"), "Overlay did not return")
        print("PASS export", i, rec["id"], len(rec["objects"]), flush=True)
        app.review.step(1)
    if public:
        app.library.browse()
        yield lambda: not app.running
        lib.require(
            app.library.remote and app.library.tree.get_children(), "No public rows"
        )
        print("PASS API", len(app.library.tree.get_children()), flush=True)
    for tab in [app.library, app.jobs, app.player, app.review, app.activity]:
        app.tabs.select(tab)
        yield lambda: True
        print(
            "PASS layout",
            app.tabs.tab(tab, "text"),
            tab.winfo_width(),
            tab.winfo_reqwidth(),
            tab.winfo_height(),
            tab.winfo_reqheight(),
            flush=True,
        )
    if native:
        player = app.player
        app.tabs.select(player)
        player.select(160831926, 76, 37120)
        player.resolution.set("1280")
        player.hidden.set(True)
        player.render.invoke()
        yield lambda: not player.busy
        lib.require(
            player.packet and len(player.canvas.find_withtag("rect")) == 4,
            player.status.get(),
        )
        lib.require(3296 in [o["id"] for o in player.canvas.objects], "Missing Watcher")
        check_captions(player.canvas)
        ix = next(i for i, o in enumerate(player.canvas.objects) if o["id"] == 3296)
        rect = player.canvas.find_withtag("rect")[ix]
        left, top, right, bottom = player.canvas.coords(rect)
        player.canvas.event_generate(
            "<Button-1>", x=round((left + right) / 2), y=round((top + bottom) / 2)
        )
        lib.require(
            player.items.curselection() == (ix,) and "#3296" in app.msg.get(),
            "Click did not identify the Library Watcher",
        )
        print("PASS Watcher details", app.msg.get(), flush=True)
        player.overlay_check.invoke()
        lib.require(not player.canvas.find_withtag("rect"), "Boxes not hidden")
        player.overlay_check.invoke()
        lib.require(
            len(player.canvas.find_withtag("rect")) == 4 and not player.busy,
            "Cached overlay unavailable",
        )
        print("PASS Watcher overlay", player.status.get(), flush=True)
        player.overlay_check.invoke()
        player.step.set("16")
        player.preload.set("3")
        played = []

        def watch_frame(*_):
            if player.preview and player.preview.started is not None:
                data = player.packet[0]
                selected = [o for o in data["objects"] if o["class"] in app.classes()]
                played.append(
                    (
                        player.shown.tick,
                        data["tick"],
                        player.canvas.objects == selected,
                        len(player.canvas.find_withtag("rect")),
                        len(selected) if player.overlay.get() else 0,
                        time.monotonic(),
                    )
                )

        watch = player.tick.trace_add("write", watch_frame)
        player.play_button.invoke()
        yield lambda: played or not player.playing
        lib.require(played and not player.busy, player.status.get())
        first = player.packet
        player.overlay_check.invoke()
        lib.require(
            player.packet is first
            and len(player.canvas.find_withtag("rect")) == 4
            and not player.busy,
            "Toggling a preloaded frame changed the image or requested another draw",
        )
        yield lambda: not player.playing
        player.tick.trace_remove("write", watch)
        lib.require(
            [row[0] for row in played] == [37120, 37136, 37152]
            and all(
                a == b and aligned and n == expected
                for a, b, aligned, n, expected, _ in played
            )
            and not player.busy,
            f"Preloaded playback mismatch {played} {player.status.get()}",
        )
        elapsed = played[-1][-1] - played[0][-1]
        lib.require(
            0.4 <= elapsed < 1, f"Expected 0.5 s of playback, got {elapsed:.3f} s"
        )
        print("PASS preloaded playback and boxes", played, flush=True)
        player.preload.set("Off")
        player.overlay_check.invoke()
        player.step.set("1")
        player.play_button.invoke()
        yield (
            lambda: (
                player.shown.tick >= 37155 or (not player.playing and not player.busy)
            )
        )
        player.pause()
        yield lambda: not player.busy
        lib.require(player.shown.tick >= 37155, player.status.get())
        old = player.shown.tick
        player.jump(-1)
        yield lambda: not player.busy
        lib.require(player.shown.tick == old - 1, "Backward step failed")
        player.jump(1)
        yield lambda: not player.busy
        lib.require(player.shown.tick == old, "Forward step failed")
        print("PASS playback and cached stepping", old, flush=True)
        player.roam.invoke()
        yield lambda: not player.busy
        lib.require(player.shown.pose, player.status.get())
        original = player.shown.pose
        from player import move

        player.move_to(move(original, "d"))
        yield lambda: not player.busy
        lib.require(player.shown.pose != original, player.status.get())
        print("PASS free camera", player.packet[0]["camera"], flush=True)
    lib.require(not app.last_error, app.last_error)


def main(args):
    root = tk.Tk()
    root.attributes("-alpha", 0.0)
    root.geometry("1220x785")
    app = Studio(root)
    root.geometry(args.geometry)
    steps = trial(app, root, args.job, args.native, args.public)
    start = time.monotonic()
    errors = []

    def run(ready):
        try:
            if time.monotonic() - start > 235:
                raise TimeoutError(app.msg.get() + " / " + app.player.status.get())
            if ready():
                ready = next(steps)
            root.after(40, run, ready)
        except StopIteration:
            print("PASS UI", flush=True)
            app.shutdown()
        except Exception as error:
            errors.append(error)
            print(
                "FAILED", str(error), app.msg.get(), app.player.status.get(), flush=True
            )
            app.shutdown()
            root.after(15000, root.destroy)

    root.after(100, run, lambda: True)
    root.mainloop()
    if errors:
        raise errors[0]


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("job", type=Path)
    parser.add_argument("--native", action="store_true")
    parser.add_argument("--public", action="store_true")
    parser.add_argument("--geometry", default="1220x785")
    main(parser.parse_args())
