"""Private child of engine-render. No game executable, screen or console."""

import ctypes
import hashlib
import json
import sys
from array import array
from bisect import bisect_right
from pathlib import Path

from actors import hide
from engine_host import engine, load_hash, note, require, sha
from environment import metadata, snow_material
from layers import FOG_MATERIAL, LIGHT_MATERIAL, LIGHTMAP_CHANNELS, NPR_MATERIAL
from scene import ReadbackError, at_tick, frame, load_map, update


def material_textures(path, motion, world, actors, sky, props=()):
    entries = {}
    targets = {".vmdl_c", ".vmat_c", ".vtex_c", ".vmesh_c", ".vagrp_c", ".vmatgrp_c", ".vmatcfg_c"}
    order = world["package_order"]
    with open(path, "rb") as f:
        for line in f:
            r = json.loads(line)
            if r["package"] not in order:
                continue
            name = r["path"].lower()
            if not any(name.endswith(suffix) for suffix in targets):
                continue
            if name in entries and order.index(entries[name][0]) < order.index(r["package"]):
                continue
            entries[name] = (
                r["package"],
                (r.get("resource") or {}).get("references", []),
                r["preload"] + r["size"],
                r["crc32"],
            )
    assets = {motion["assets"][r["assets"]]["model"] for r in actors}
    assets.update(props)
    if snow := snow_material(sky):
        assets.add(snow)
    pending = [v + "_c" for v in assets]
    pending.extend(m + "_c" for m in (sky, LIGHT_MATERIAL, FOG_MATERIAL, NPR_MATERIAL))
    missing = set()
    found = set()
    textures = {k for k in world["world"]["files"] if k.endswith(".vtex_c")}
    while pending:
        k = pending.pop()
        if k in found:
            continue
        found.add(k)
        if k not in entries:
            missing.add(k)
            continue
        if k.endswith(".vtex_c"):
            textures.add(k)
        for ref in entries[k][1]:
            rel = ref.replace("\\", "/").lower() + "_c"
            if Path(rel).suffix in targets:
                pending.append(rel)
    extra = {
        name: entries[name][2:]
        for name in found
        if name in entries and name not in world["world"]["files"]
    }
    return sorted(textures), sorted(missing), extra


def verify_mount(app, world, extra):
    buf = ctypes.create_string_buffer(1024 * 1024)
    app.verified_models = set()

    def check(files, map_inputs):
        digest = hashlib.sha256()
        total = 0
        for name, info in sorted(files.items()):
            length, crc, sha256 = load_hash(app, name, buf)
            if map_inputs:
                expected = info["size"] + info["preload"], info["crc32"]
                require(sha256 == info["sha256"], "Map entry changed " + name)
            else:
                expected = info
            require(length > 0 and (length, crc) == expected, "Unexpected mounted payload " + name)
            if name.endswith(".vmdl_c"):
                app.verified_models.add(name)
            total += length
            digest.update(name.encode() + b"\x00" + bytes.fromhex(sha256))
        return dict(files=len(files), bytes=total, sha256=digest.hexdigest())

    receipt = check(world["files"], True)
    require(
        receipt["sha256"] == world["sha256_files"] and receipt["bytes"] == world["bytes"],
        "Map package set changed",
    )
    result = dict(midtown=receipt, additional=check(extra, False))
    note("mounted", **result)
    return result


def world_material_gaps(world):
    missing = set(world["unresolved"])
    return {
        name: sorted(gaps)
        for name, file in world["files"].items()
        if name.endswith(".vmat_c") and (gaps := missing.intersection(file["references"]))
    }


def depth_words(raw, size):
    require(len(raw) == size * 8 and sys.byteorder == "little", "Invalid depth stride")
    words = array("I", raw)[::2]
    require(max(words) <= 0x3F800000, "Invalid reverse depth")
    return words


def groups(placed, codes):
    if not codes:
        return [{eid} for eid in placed]
    require(
        len(placed) == len(codes)
        and len(set(codes)) == len(codes)
        and min(codes) > 0
        and max(codes) < 2**20
        and len({c.bit_count() for c in codes}) == 1,
        "Invalid actor signatures",
    )
    return [
        {eid for eid, code in zip(placed, codes) if code & (1 << bit)}
        for bit in range(max(codes).bit_length())
    ]


def ownership(full, empty, omissions, codes=()):
    require(0 < len(full) == len(empty), "Depth length mismatch")
    labels = array("H", [0]) * len(full)
    signatures = array("I", [0]) * len(full) if codes else labels
    invalid = overlaps = 0
    compared = 0
    block = 2048
    reference = full.tobytes()
    for i, depth in enumerate(omissions):
        require(len(depth) == len(full), "Partial depth")
        compared += 1
        data = depth.tobytes()
        if data == reference:
            continue
        stamp = 1 << i if codes else i + 1
        for start in range(0, len(data), 4 * block):
            end = start + 4 * block
            if data[start:end] == reference[start:end]:
                continue
            left = start // 4
            for j in range(left, min(left + block, len(full))):
                after = depth[j]
                if after == full[j]:
                    continue
                if after > full[j] or after < empty[j] < full[j]:
                    invalid += 1
                    continue
                if codes:
                    signatures[j] |= stamp
                else:
                    if labels[j]:
                        overlaps += 1
                    labels[j] = stamp
    if codes:
        require(compared == max(codes).bit_length(), "Missing omission group")
        decoder = {word: i for i, word in enumerate(codes, 1)}
    outside = unowned = foreground = 0
    for j, (a, b, word) in enumerate(zip(full, empty, signatures)):
        if a < b:
            invalid += 1
        if a > b:
            foreground += 1
            if not word:
                unowned += 1
            elif codes:
                label = decoder.get(word)
                if label is None:
                    overlaps += 1
                else:
                    labels[j] = label
        elif word:
            outside += 1
    return labels, dict(
        nearer=invalid, overlaps=overlaps, unowned=unowned, outside=outside, foreground=foreground
    )


def digest(raw):
    return hashlib.sha256(raw).hexdigest()


def color_channels(raw):
    require(len(raw) % 8 == 0 and sys.byteorder == "little", "Invalid RGBA16F stride")
    words = array("H", raw)
    return [digest(words[i::4]) for i in range(4)]


class Display:
    """Use the exact thresholds the parent uses to convert the HDR surface to PNG."""

    def __init__(self, data, pixels):
        require(
            sys.byteorder == "little" and len(data) == 255 + 65536 + pixels,
            "Missing presentation data",
        )
        self.cuts = data[:255]
        self.linear = data[255 : 255 + 65536]
        self.exposure = memoryview(data)[255 + 65536 :]

    def rgb(self, raw, j, gain):
        def channel(bits):
            v = self.linear[bits]
            return 256 if v < 0 else bisect_right(self.cuts, v * gain)

        return channel(raw[j]), channel(raw[j + 1]), channel(raw[j + 2])


class ColorOwnership:
    """Identify actors from the visible RGB change alone, without reading depth."""

    def __init__(self, base, codes, table):
        require(sys.byteorder == "little" and base and len(base) % 8 == 0, "Invalid base color")
        require(len(table.exposure) == len(base) // 8, "Wrong presentation dimensions")
        self.base = base
        self.table = table
        self.codes = codes
        self.words = array("I", [0]) * (len(base) // 8)
        self.hashes = []
        self.nonfinite = 0

    def observe(self, raw):
        require(len(raw) == len(self.base), "Wrong omission dimensions")
        index = len(self.hashes)
        self.hashes.append(digest(raw))
        if raw == self.base:
            return
        stamp = (1 << index) if self.codes else index + 1
        table = self.table
        lhs = memoryview(self.base).cast("H")
        rhs = memoryview(raw).cast("H")
        a = memoryview(self.base).cast("Q")
        b = memoryview(raw).cast("Q")
        block = 2048
        words = self.words
        for start in range(0, len(raw), block):
            if raw[start : start + block] == self.base[start : start + block]:
                continue
            for i in range(start // 8, min((start + block) // 8, len(a))):
                if a[i] == b[i]:
                    continue
                j = 4 * i
                gain = table.exposure[i]
                hidden = table.rgb(rhs, j, gain)
                if 256 in hidden:
                    self.nonfinite += 1
                if hidden == table.rgb(lhs, j, gain):
                    continue
                if self.codes:
                    words[i] |= stamp
                else:
                    words[i] = stamp if not words[i] else 0xFFFFFFFF

    def decode(self):
        require(
            self.hashes and (not self.codes or len(self.hashes) == max(self.codes).bit_length()),
            "Missing color passes",
        )
        mapping = {c: i for i, c in enumerate(self.codes or range(1, len(self.hashes) + 1), 1)}
        found = array("H", [0]) * len(self.words)
        ambiguous = 0
        for i, word in enumerate(self.words):
            if word:
                label = mapping.get(word)
                if label is None:
                    ambiguous += 1
                else:
                    found[i] = label
        return found, ambiguous


def breakables(motion, row, actors):
    study = motion["breakables"]
    frame = study["frames"][str(row["tick"])]
    require(frame["engine"] == row["engine"], "Breakable clock mismatch")
    models = {(m["model_id"], m["mesh_mask"]): m for m in study["models"]}
    require(len(models) == len(study["models"]), "Duplicate breakable model")
    used = {actor["entity"] for actor in actors}
    props = []
    skinned = 0
    vaults = []
    for p in frame["active"]:
        require(p["entity"] > 0 and p["entity"] not in used, "Duplicate breakable entity")
        used.add(p["entity"])
        kind = p.get("kind", "standard")
        require(kind in ("standard", "vault"), "Unknown prop class")
        if kind == "vault":
            vaults.append([p["entity"], p["serial"]])
        key = (p["model"], p["mesh_mask"])
        require(key in models, "Unknown breakable model or mesh group")
        model = models[key]
        require(model["model"].endswith(".vmdl"), "Invalid prop model")
        props.append((model["model"], p))
        skinned += int(model["bind_pose"])
    return props, dict(
        engine=frame["engine"],
        active=len(props),
        vaults=len(vaults),
        vault_actors=vaults,
        held=len(frame["held"]),
        inactive=frame["inactive"],
        other_subclasses=frame["other_subclasses"],
        bind_pose=skinned,
    )


def capture(app, job, item, rows, assets, dest, table, background_objects):
    w = job["width"]
    require(w in (640, 1280, 2560), "Unsupported output width")
    h = w * 9 // 16
    row = item["view"]
    require(
        row["mode"] == "fly" and len(row["angles"]) == 2 and len(row["position"]) == 3,
        "Invalid camera type",
    )
    require(
        0 < len(rows) < 65535
        and all(r["tick"] == row["tick"] and r["net"] == row["engine"] for r in rows),
        "Replay clock mismatch",
    )
    require(
        item["identities"] == [[r["entity"], r["serial"], r["kind"]] for r in rows],
        "Replay identity mismatch",
    )
    base = dest / str(item["index"])
    save_omissions = job["save_omissions"]
    require(not save_omissions or not item["omission_codes"], "Individual omissions required")
    props, receipt = background_objects
    with at_tick(app, rows, assets, props) as placed:

        def render(missing, color=False):
            hide(app, placed, missing)
            rgb, z = frame(app, row, w, h, color)
            update(app)
            return rgb, depth_words(z, w * h)

        hdr, full = render(set(), True)
        background, empty = render(placed, True)
        codes = item["omission_codes"]
        exclusions = groups(placed, codes)
        colors = ColorOwnership(hdr, codes, table)

        def omissions():
            for index, missing in enumerate(exclusions, 1):
                rgb, depth = render(missing, True)
                colors.observe(rgb)
                if save_omissions and rgb != hdr:
                    with base.with_suffix(f".without-{index}.hdr").open("xb") as f:
                        f.write(rgb)
                yield depth

        labels, stats = ownership(full, empty, omissions(), codes)
        color_ids, ambiguous = colors.decode()
        again, restored = render(set(), True)
        stats.update(restored_color=hdr == again, restored_depth=full == restored)
    with base.with_suffix(".empty").open("xb") as f:
        f.write(background)
    with base.with_suffix(".hdr").open("xb") as f:
        f.write(hdr)
    with base.with_suffix(".ids").open("xb") as f:
        labels.tofile(f)
    with base.with_suffix(".colorids").open("xb") as f:
        color_ids.tofile(f)
    channels = color_channels(hdr)
    result = dict(
        breakables=receipt,
        snow=app.snow_receipt,
        color_ids=digest(color_ids),
        omission_colors=colors.hashes,
        ambiguous_color=ambiguous,
        nonfinite_omissions=colors.nonfinite,
        channels=channels,
        restored_channels=channels if hdr == again else color_channels(again),
        index=item["index"],
        passes=len(exclusions) + 3,
        omission_codes=codes,
        check=stats,
        color=digest(hdr),
        depth=digest(full),
        restored_color=digest(again),
        restored_depth=digest(restored),
        background_depth=digest(empty),
        background_color=digest(background),
        ids=digest(labels),
    )
    note("captured", **result)
    return result


def run(root, target, begin, end):
    job = json.loads((root / "job.json").read_bytes())
    require(job["schema"] == 1 and job["rows"], "No render requests")
    require(0 <= begin < end <= len(job["rows"]), "Invalid segment")
    world = json.loads((root / "world.json").read_bytes())
    motion = json.loads((root / "motion.json").read_bytes())
    require(
        world["verified_payloads"] and world["ledger"] == motion["ledger"] == sha(job["entries"]),
        "Unverified ledger",
    )
    require(world["source"] == motion["source"], "World and motion build mismatch")
    entities = metadata((root / "entities.txt").read_text(encoding="utf-8-sig"))
    sky = next(e["skyname"] for e in entities if e["classname"] == "env_sky")
    ticks = {r["view"]["tick"] for r in job["rows"]}
    actors = [r for r in motion["snapshots"] if r["tick"] in ticks]
    snapshots = {}
    for actor in actors:
        snapshots.setdefault(actor["tick"], []).append(actor)
    objects = {}
    for item in job["rows"]:
        row = item["view"]
        tick = row["tick"]
        objects[tick] = breakables(motion, row, snapshots[tick])
    names = {name for props, _ in objects.values() for name, _ in props}
    files, missing, extra = material_textures(job["entries"], motion, world, actors, sky, names)
    require(not missing, "Unresolved actor, sky or lighting inputs: " + ", ".join(missing[:8]))
    for asset in motion["assets"].values():
        asset["cache"] = job["cache"]
    report = dict(
        schema=1,
        frames=[],
        requested_textures=len(files),
        unresolved=missing,
        world_material_gaps=world_material_gaps(world["world"]),
        world_unresolved=len(world["world"]["unresolved"]),
        profile=sha(Path(__file__).with_name("profile.json")),
    )
    color = job["display"]
    require(
        world["world"]["files"][color["asset"]]["sha256"] == color["asset_sha256"],
        "Wrong display source",
    )
    payload = (root / "display.bin").read_bytes()
    require(digest(payload) == color["display_sha256"], "Display changed")
    table = Display(array("d", payload), job["width"] ** 2 * 9 // 16)
    del payload
    with engine(Path(job["game"]), world["package_order"]) as app:
        report["mounted"] = verify_mount(app, world["world"], extra)
        report["adapter"] = app.adapter_name
        require(
            all(
                f"maps/dl_midtown/lightmaps/{name}.vtex_c" in world["world"]["files"]
                for name in LIGHTMAP_CHANNELS
            ),
            "Missing verified lightmap",
        )
        with load_map(app, files, entities, world["world"]["files"]):
            report["lightmaps"] = sorted(app.lightmaps)
            for item in job["rows"][begin:end]:
                row = item["view"]
                note("request", row=item["index"], tick=row["tick"])
                result = capture(
                    app,
                    job,
                    item,
                    snapshots[row["tick"]],
                    motion["assets"],
                    target,
                    table,
                    objects[row["tick"]],
                )
                report["frames"].append(result)
    with (target / "result.json").open("x") as f:
        json.dump(report, f, sort_keys=True)


def main(root, argv):
    folder, start, end = argv
    target = root / folder
    require(target.is_dir() and target.resolve().parent == root, "Invalid segment folder")
    try:
        run(root, target, int(start), int(end))
    except ReadbackError as exc:
        print(str(exc), file=sys.stderr)
        raise SystemExit(74) from exc
