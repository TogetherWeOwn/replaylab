import hashlib
import zlib
from dataclasses import asdict

from engine_host import require, sha

import client_glass
from client_color import color_patches
from client_demo import WARMUP
from client_depth import read_depth
from client_instances import cast, measurement_layout, show
from client_plan import read_document
from practice_config import GLOW_SETTINGS

STRIDE = 8
FIRST = WARMUP + 4 * STRIDE
SCHEMA = 4
NO_GLOW_SCHEMA = 5


def omissions(count):
    require(0 < count <= 1024, "No measurable cast")
    everyone = list(range(1, count + 1))
    yield []
    yield everyone
    for bit in range(count.bit_length()):
        yield [i for i in everyone if i >> bit & 1]
        yield [i for i in everyone if not i >> bit & 1]
    yield everyone
    yield []


def delta(a, b):
    require(len(a) == len(b), "Depth changed size")
    return (int.from_bytes(a, "little") ^ int.from_bytes(b, "little")).to_bytes(
        len(a), "little"
    )


class Measurements:
    def __init__(self, game, destination, check_display=None):
        self.layout = measurement_layout(game)
        self.check_display = check_display
        self.directory = destination / "depth"
        self.directory.mkdir()
        self.plan = []
        self.passes = []
        self.colors = []
        self.hidden = []
        self.primary = None

    def steps(self):
        yield from range(FIRST + 1)
        require(len(self.passes) == 1, "Primary depth not captured")
        yield from range(FIRST + 1, FIRST + 1 + STRIDE * (len(self.plan) - 1))
        require(len(self.plan) == len(self.passes), "Incomplete visibility sequence")

    @staticmethod
    def sampled(step):
        return step >= FIRST and (step - FIRST) % STRIDE == 0

    def begin(self, p, step):
        require(not self.hidden, "Unrestored render components")
        if not self.sampled(step):
            return
        if self.check_display:
            self.check_display()
        actors = cast(p)
        if step == FIRST:
            self.inventory = actors
            self.enabled = [a for a in actors if a.drawable]
            self.plan = list(omissions(len(self.enabled)))
        require(actors == self.inventory, "View actor state changed")
        omitted = self.plan[len(self.passes)]
        self.hidden = [self.enabled[i - 1] for i in omitted]
        show(p, self.hidden, self.layout, False)

    def restore(self, p):
        if self.hidden:
            show(p, self.hidden, self.layout, True)
            self.hidden = []

    def measure(self, p, step, frame, rgba):
        require(
            self.sampled(step)
            and step == FIRST + len(self.passes) * STRIDE
            and not self.hidden
            and cast(p) == self.inventory,
            "Probe identity changed",
        )
        raw = read_depth(p.runtime)
        if self.check_display:
            self.check_display()
        if step == FIRST:
            self.primary = frame
            self.depth = raw
            data = raw
        else:
            require(
                frame == self.primary,
                "Inconsistent camera, replay tick or entity history",
            )
            data = delta(raw, self.depth)
        index = len(self.passes)
        if index == 1:
            self.depth_delta = data
        self.colors.append(rgba)
        path = self.directory / f"{index}.z"
        with path.open("xb") as f:
            f.write(zlib.compress(data, 1))
        self.passes.append(
            {
                "step": step,
                "removed": self.plan[index],
                "z_sha256": sha(path),
                "d24s8_sha256": hashlib.sha256(raw).hexdigest(),
            }
        )

    def report(self, width, build):
        require(
            self.primary and not self.hidden and len(self.plan) == len(self.passes),
            "Visibility measurements unavailable",
        )
        record = {
            "schema": SCHEMA,
            "actors": list(map(asdict, self.inventory)),
            "passes": self.passes,
            "color_patches": color_patches(
                width, self.colors, self.depth_delta, [a.entity for a in self.enabled]
            ),
        }
        if self.check_display:
            self.check_display()
            record.update(
                schema=NO_GLOW_SCHEMA, display=dict.fromkeys(GLOW_SETTINGS, True)
            )
        if build == client_glass.BUILD:
            client_glass.save(self.directory.parent, record, width, self.colors)
        return record


def verify_probe(directory, receipt, *, no_glow=False):
    proof = directory / "visibility.json"
    require(receipt["visibility_sha256"] == sha(proof), "Changed depth evidence")
    record = read_document(proof)
    actors = record["actors"]
    require(
        record["schema"] in (NO_GLOW_SCHEMA if no_glow else SCHEMA, client_glass.SCHEMA)
        and 0 < len(actors) <= 1024
        and all(type(a["drawable"]) is bool for a in actors),
        "Unexpected client inventory",
    )
    if no_glow:
        display = record.get("display")
        require(
            isinstance(display, dict)
            and display.keys() == set(GLOW_SETTINGS)
            and all(value is True for value in display.values()),
            "Missing or inconsistent spectator display settings",
        )
    else:
        require("display" not in record, "Unexpected replay display settings")
    require(isinstance(record.get("color_patches"), list), "Missing color check")
    if record["schema"] == client_glass.SCHEMA:
        client_glass.verify(directory, record, receipt)
    else:
        require(
            "glass" not in record and not any(directory.glob("glass-*.rgba")),
            "Unexpected glass evidence",
        )
    active = sum(a["drawable"] for a in actors)
    plan = list(omissions(active))
    files = directory / "depth"
    require(
        len(plan) == len(record["passes"])
        and {f.name for f in files.iterdir()} == {f"{n}.z" for n in range(len(plan))}
        and receipt["endpoint_checks"]
        == 4 + 2 * (FIRST + 1 + STRIDE * (len(plan) - 1)),
        "Mismatched measurement files or offline checks",
    )
    size = receipt["width"] * receipt["height"] * 4
    for n, (removed, data) in enumerate(zip(plan, record["passes"], strict=True)):
        file = files / f"{n}.z"
        require(
            data["step"] == FIRST + n * STRIDE
            and removed == data["removed"]
            and file.is_file()
            and not file.is_symlink()
            and file.stat().st_size <= size + 65536
            and sha(file) == data["z_sha256"],
            "Mismatched visibility pass",
        )
        reader = zlib.decompressobj()
        diff = reader.decompress(file.read_bytes(), size + 1)
        require(
            reader.eof and not reader.unused_data and len(diff) == size,
            "Corrupt depth data",
        )
        if n == 0:
            raw = first = diff
        else:
            raw = delta(first, diff)
        require(
            data["d24s8_sha256"] == hashlib.sha256(raw).hexdigest(),
            "Depth digest mismatch",
        )
        if n == 1:
            background = raw
        if n >= len(plan) - 2:
            reference = first if not removed else background
            require(
                all(raw[c::4] == reference[c::4] for c in range(3)),
                "Scene depth did not repeat",
            )
    return record
