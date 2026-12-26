"""Read hero-track output and select consecutive, identity-stable camera jobs."""

import json
import math
import re
from dataclasses import dataclass

from engine_host import require


def number(x, low=0, high=2**32):
    return type(x) is int and low <= x < high


def vector(x, n, bound):
    return (
        isinstance(x, list)
        and len(x) == n
        and all(
            type(a) in (float, int) and math.isfinite(a) and abs(a) <= bound for a in x
        )
    )


def validate_header(h):
    play = h["play"]
    require(
        h["schema"] == 1
        and h["tick_rate"] == 64
        and number(h["match"], 1)
        and number(h["client"], 1)
        and re.fullmatch("[0-9a-f]{64}", h["recording"])
        and number(play["start"], 1)
        and number(play["end_exclusive"], play["start"] + 1)
        and play["winner"] in (2, 3)
        and number(h["stride"], 1)
        and number(h["offset"], 0, h["stride"]),
        "Invalid hero track header",
    )


def validate_frame(row, h, previous):
    tick = row["tick"]
    require(
        number(
            tick, max(9, previous + 1, h["play"]["start"]), h["play"]["end_exclusive"]
        )
        and tick % h["stride"] == h["offset"]
        and number(row["engine_tick"], tick)
        and 1 <= len(row["heroes"]) <= 12,
        "Invalid hero track tick",
    )
    seen = set()
    for a in row["heroes"]:
        require(
            number(a["entity"], 1, 16384)
            and a["entity"] not in seen
            and number(a["serial"], 0, 131072)
            and number(a["hero"], 1)
            and a["team"] in (2, 3)
            and vector(a["origin"], 3, 65536)
            and vector(a["eye"], 2, 360),
            "Invalid or duplicate hero",
        )
        seen.add(a["entity"])


def header(path):
    with path.open("rb") as f:
        h = json.loads(f.readline())
    validate_header(h)
    return h


def rows(path, h):
    with path.open("rb") as f:
        require(json.loads(f.readline()) == h, "Track changed")
        previous = 0
        for line in f:
            frame = json.loads(line)
            validate_frame(frame, h, previous)
            previous = frame["tick"]
            yield frame
        require(previous > 0, "Empty track")


@dataclass(frozen=True)
class Sampling:
    every: int = 64
    offset: int = 0
    start: int = 0
    stop: int = 2**32
    heroes: tuple[int, ...] = ()
    limit: int | None = None
    chunk: int = 8

    def __post_init__(self):
        require(
            number(self.every, 1)
            and number(self.offset, 0, self.every)
            and number(self.start)
            and number(self.stop, self.start + 1, 2**32 + 1)
            and (self.limit is None or number(self.limit, 1))
            and number(self.chunk, 1, 33)
            and len(set(self.heroes)) == len(self.heroes)
            and all(number(i, 1) for i in self.heroes),
            "Invalid sampling range, hero list or interval",
        )

    def check_grid(self, h):
        require(
            self.every % h["stride"] == 0 and self.offset % h["stride"] == h["offset"],
            "Requested ticks missing from this grid. Use a stride-one track.",
        )


def selected(frames, options):
    count = 0
    for frame in frames:
        tick = frame["tick"]
        if tick >= options.stop:
            break
        if tick < options.start or tick % options.every != options.offset:
            continue
        for hero in frame["heroes"]:
            if not options.heroes or hero["hero"] in options.heroes:
                yield {**hero, "tick": tick, "engine_tick": frame["engine_tick"]}
                count += 1
                if count == options.limit:
                    return


def chunks(events, options):
    pending = {}
    for event in events:
        key = event["entity"]
        batch = pending.setdefault(key, [])
        if batch:
            last = batch[-1]
            if (
                len(batch) >= options.chunk
                or options.every > 128
                or any(event[k] != last[k] for k in ("serial", "hero", "team"))
                or any(
                    event[k] - last[k] != options.every for k in ("tick", "engine_tick")
                )
            ):
                yield batch
                pending[key] = batch = []
        batch.append(event)
    yield from pending.values()
