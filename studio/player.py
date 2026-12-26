"""Offline Studio player. The native process owns the replay. The controller owns the cache."""

import argparse
import json
import math
import multiprocessing
import os
import re
import tempfile
import time
from dataclasses import asdict, dataclass
from pathlib import Path

import library as lib
from library import require


def move(pose, key, distance=40, turn=5):
    x, y, z, pitch, yaw, roll = pose
    a = math.radians(yaw)
    f = distance * ((key == "w") - (key == "s"))
    r = distance * ((key == "d") - (key == "a"))
    x += math.cos(a) * f + math.sin(a) * r
    y += math.sin(a) * f - math.cos(a) * r
    z += distance * ((key == "e") - (key == "q"))
    yaw += turn * ((key == "Left") - (key == "Right"))
    pitch += turn * ((key == "Down") - (key == "Up"))
    return (
        x,
        y,
        z,
        min(89.0, max(-89.0, (pitch + 180) % 360 - 180)),
        (yaw + 180) % 360 - 180,
        roll,
    )


@dataclass(frozen=True)
class View:
    match: int
    tick: int
    hero: int
    build: str = "installed"
    boxes: bool = True
    mode: str = "visible"
    pose: tuple | None = None
    width: int = 640

    def follows(self, prev):
        if not prev or (self.match, self.build, self.width) != (
            prev.match,
            prev.build,
            prev.width,
        ):
            return False
        if self.pose is not None:
            return prev.pose is not None and 0 <= self.tick - prev.tick <= 128
        return (
            prev.pose is None
            and self.hero == prev.hero
            and 0 < self.tick - prev.tick <= 128
        )


def track(mid, rec):
    root = lib.STORE / "tracks"
    root.mkdir(exist_ok=True, parents=True)
    file = root / f"{mid}.jsonl"
    if not file.exists():
        with tempfile.TemporaryDirectory(dir=root) as tmp:
            stage = Path(tmp) / "heroes.jsonl"
            lib.native("hero-track", mid, stage, quiet=True)
            stage.rename(file)
    offsets = {}
    with file.open("rb") as f:
        h = json.loads(f.readline())
        require(
            h["match"] == mid
            and h["recording"] == rec["sha256"]
            and h["client"] == rec["client"]
            and h["stride"] == 1
            and h["offset"] == 0,
            "This hero track belongs to another replay",
        )
        pos = f.tell()
        for line in f:
            found = re.match(rb'\{"tick":([0-9]+),', line)
            tick = int(found[1]) if found else json.loads(line)["tick"]
            require(tick not in offsets, "Duplicate tick in hero track")
            offsets[tick] = pos
            pos += len(line)

    def row_at(tick):
        require(tick in offsets, f"No live hero at tick {tick}. Pick a different tick.")
        with file.open("rb") as f:
            f.seek(offsets[tick])
            return json.loads(f.readline())

    return h, row_at


def render_process(folder, match, build, channel):
    os.chdir(folder)
    import preview_worker

    preview_worker.run(match, build, channel)


class Session:
    def __init__(self):
        self.proc = self.last = self.temp = self.channel = None

    def close(self):
        if self.proc is None:
            return
        proc, tmp, channel = self.proc, self.temp, self.channel
        self.proc = self.last = self.temp = self.channel = None
        try:
            if proc.is_alive():
                try:
                    channel.send_bytes(b"null")
                except (BrokenPipeError, OSError):
                    pass
            proc.join(20)
            if proc.is_alive():
                proc.terminate()
                proc.join(10)
                raise TimeoutError("Preview did not close normally")
            if proc.exitcode:
                if channel.poll():
                    try:
                        message = json.loads(channel.recv_bytes())
                        raise RuntimeError(
                            message.get("error", "Preview worker failed")
                        )
                    except (EOFError, OSError):
                        pass
                raise RuntimeError(f"Preview worker exited with code {proc.exitcode}")
        finally:
            channel.close()
            tmp.cleanup()

    def draw(self, view):
        continuing = bool(self.proc and view.pose and view.follows(self.last))
        try:
            return self._draw(view)
        except ValueError as error:
            if not continuing or not str(error).startswith(
                "Camera differs from requested pose"
            ):
                raise
            data, png = self._draw(view)
            data["reopened_for_pose"] = True
            return data, png

    def _draw(self, view):
        require(
            0 < view.match < 2**32 and 9 <= view.tick < 2**32,
            "Select a match and an active tick",
        )
        if not view.follows(self.last):
            self.close()
        if self.proc is None:
            lib.STORE.mkdir(parents=True, exist_ok=True)
            self.temp = tempfile.TemporaryDirectory(prefix="preview-", dir=lib.STORE)
            context = multiprocessing.get_context("spawn")
            self.channel, worker = context.Pipe()
            self.proc = context.Process(
                target=render_process,
                args=(self.temp.name, view.match, view.build, worker),
            )
            self.proc.start()
            worker.close()
        try:
            self.channel.send_bytes(json.dumps(asdict(view), allow_nan=False).encode())
            if not self.channel.poll(150):
                raise TimeoutError("No frame in 150 seconds")
            try:
                data = json.loads(self.channel.recv_bytes(1024 * 1024))
            except (EOFError, OSError) as exc:
                self.proc.join(2)
                if self.proc.exitcode == 51:
                    raise ValueError(
                        "An unexpected endpoint stopped offline playback"
                    ) from exc
                raise RuntimeError(f"Renderer stopped ({self.proc.exitcode})") from exc
            if "error" in data:
                raise ValueError(data["error"])
            require(
                (data["match"], data["tick"], data["hero"], data["mode"], data["width"])
                == (view.match, view.tick, view.hero, view.mode, view.width)
                and (data["objects"] is not None) == view.boxes,
                "Preview request mismatch",
            )
            path = Path(self.temp.name) / f"{int(data['sequence'])}.png"
            require(lib.sha(path) == data["png"], "Preview bytes changed")
            image = path.read_bytes()
            path.unlink()
            self.last = view
            return data, image
        except Exception:
            try:
                self.close()
            except Exception:
                pass
            raise


def main():
    parser = argparse.ArgumentParser(
        description="Review native replay frames, separate from training exports"
    )
    parser.add_argument("match", type=int)
    parser.add_argument("tick", type=int)
    parser.add_argument("hero", type=int)
    parser.add_argument("output", type=Path)
    parser.add_argument("--build", default="installed")
    parser.add_argument("--frames", type=int, default=1)
    parser.add_argument("--step", type=int, default=1)
    parser.add_argument("--boxes", action="store_true")
    parser.add_argument("--hidden", action="store_true")
    parser.add_argument(
        "--camera", type=float, nargs=5, metavar=("X", "Y", "Z", "PITCH", "YAW")
    )
    parser.add_argument("--width", type=int, choices=[640, 1280], default=640)
    args = parser.parse_args()
    require(args.frames > 0 and args.step > 0, "Frames and tick step must be positive")
    args.output.mkdir(parents=True)
    session = Session()
    try:
        for i in range(args.frames):
            t = args.tick + i * args.step
            pose = tuple(args.camera + [0]) if args.camera else None
            v = View(
                args.match,
                t,
                args.hero,
                args.build,
                args.boxes,
                "hidden" if args.hidden else "visible",
                pose,
                args.width,
            )
            start = time.monotonic()
            data, png = session.draw(v)
            lib.atomic(args.output / f"{t}.png", png)
            lib.save(args.output / f"{t}.json", data)
            print(
                t,
                round(time.monotonic() - start, 3),
                "s",
                data["camera"],
                data["objects"],
                flush=True,
            )
    finally:
        session.close()


if __name__ == "__main__":
    main()
