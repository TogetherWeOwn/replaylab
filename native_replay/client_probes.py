import hashlib
import zlib
from dataclasses import asdict

import client_glass
from client_color import color_patches
from client_demo import WARMUP
from client_depth import read_depth
from client_instances import cast, included, measurement_layout, rear_camp, show
from client_plan import extended_builds, read_document, require_view, supports_extended
from engine_host import require, sha
from practice_config import GLOW_SETTINGS

STRIDE = 8
FIRST = WARMUP + 4 * STRIDE
EXTENDED_FIRST = WARMUP + 8 * STRIDE
SCHEMA = 4
NO_GLOW_SCHEMA = 5
PUBLIC_SCHEMA = 7
PUBLIC_NO_GLOW_SCHEMA = 8
PRACTICE_NO_GLOW_SCHEMA = 9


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
    def __init__(
        self,
        game,
        destination,
        check_display=None,
        *,
        public_camera=None,
        practice=False,
        selection=None,
    ):
        self.selection = selection
        self.layout = measurement_layout(game)
        self.public_camera = public_camera
        self.settled_practice = practice and check_display is not None
        self.first = (
            EXTENDED_FIRST
            if public_camera is not None or self.settled_practice
            else FIRST
        )
        self.check_display = check_display
        self.directory = destination / "depth"
        self.directory.mkdir()
        self.plan = []
        self.passes = []
        self.colors = []
        self.hidden = []
        self.primary = None

    def steps(self):
        yield from range(self.first + 1)
        require(len(self.passes) == 1, "Primary depth not captured")
        yield from range(self.first + 1, self.first + 1 + STRIDE * (len(self.plan) - 1))
        require(len(self.plan) == len(self.passes), "Incomplete visibility sequence")

    def sampled(self, step):
        return step >= self.first and (step - self.first) % STRIDE == 0

    def begin(self, p, step):
        require(not self.hidden, "Unrestored render components")
        if not self.sampled(step):
            if self.selection is not None:
                self.hidden = [
                    a
                    for a in cast(p, self.public_camera, settled=False)
                    if a.drawable and not included(a, self.selection)
                ]
                show(p, self.hidden, self.layout, False)
            return
        if self.check_display:
            self.check_display()
        actors = cast(p, self.public_camera)
        if step == self.first:
            self.inventory = actors
            self.enabled = [a for a in actors if a.drawable]
            self.plan = list(omissions(len(self.enabled)))
            self.excluded = {
                a.entity
                for a in self.enabled
                if self.selection is not None and not included(a, self.selection)
            }
        require(actors == self.inventory, "View actor state changed")
        omitted = set(self.plan[len(self.passes)])
        self.hidden = [
            a
            for i, a in enumerate(self.enabled, 1)
            if i in omitted or a.entity in self.excluded
        ]
        show(p, self.hidden, self.layout, False)

    def restore(self, p):
        if self.hidden:
            show(p, self.hidden, self.layout, True)
            self.hidden = []

    def measure(self, p, step, frame, rgba):
        require(
            self.sampled(step)
            and step == self.first + len(self.passes) * STRIDE
            and not self.hidden
            and cast(p, self.public_camera) == self.inventory,
            "Probe identity changed",
        )
        raw = read_depth(p.runtime)
        if self.check_display:
            self.check_display()
        if step == self.first:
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
        if self.selection is not None:
            record["selection"] = {
                "classes": self.selection["classes"],
                "excluded": sorted(self.excluded),
            }
        if build in extended_builds():
            client_glass.save(self.directory.parent, record, width, self.colors)
        if self.public_camera is not None:
            record["schema"] = (
                PUBLIC_NO_GLOW_SCHEMA if self.check_display else PUBLIC_SCHEMA
            )
        elif self.settled_practice:
            record["schema"] = PRACTICE_NO_GLOW_SCHEMA
        return record


def verify_probe(directory, receipt, *, no_glow=False):
    proof = directory / "visibility.json"
    require(receipt["visibility_sha256"] == sha(proof), "Changed depth evidence")
    record = read_document(proof)
    actors = record["actors"]
    rear = [a for a in actors if not a["drawable"] and a.get("model") is not None]
    schema = NO_GLOW_SCHEMA if no_glow else SCHEMA
    if "glass" in record:
        schema = client_glass.SCHEMA
    start_step = FIRST
    if record["schema"] == PRACTICE_NO_GLOW_SCHEMA:
        source = receipt.get("source", {})
        require(
            no_glow
            and not rear
            and "match" in source
            and source["match"] is None
            and supports_extended(source.get("build"), source.get("version"))
            and source.get("original")
            and source["original"] == source.get("recording"),
            "Expected an unmodified local practice recording with verified display controls",
        )
        schema = PRACTICE_NO_GLOW_SCHEMA
        start_step = EXTENDED_FIRST
    elif rear or record["schema"] in (PUBLIC_SCHEMA, PUBLIC_NO_GLOW_SCHEMA):
        source = receipt.get("source", {})
        require(
            source.get("match") is not None
            and supports_extended(source["build"], source["version"])
            and source["original"] == source["recording"]
            and all(
                rear_camp(
                    a["kind"],
                    a["token"],
                    a["team"],
                    a["model"],
                    a["origin"],
                    receipt["frame"]["camera"],
                )
                for a in rear
            ),
            "Unverified public recording or off-camera group",
        )
        schema = PUBLIC_NO_GLOW_SCHEMA if no_glow else PUBLIC_SCHEMA
        start_step = EXTENDED_FIRST
    require(
        record["schema"] == schema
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
    if "glass" in record:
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
        == 4 + 2 * (start_step + 1 + STRIDE * (len(plan) - 1)),
        "Mismatched measurement files or offline checks",
    )
    size = receipt["width"] * receipt["height"] * 4
    for n, (removed, data) in enumerate(zip(plan, record["passes"], strict=True)):
        file = files / f"{n}.z"
        require(
            data["step"] == start_step + n * STRIDE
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
            require_view(
                all(raw[c::4] == reference[c::4] for c in range(3)),
                "Scene depth did not repeat",
            )
    return record
