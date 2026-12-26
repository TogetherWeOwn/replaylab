"""Preview measurements for offline review. Training uses the native client export."""

from library import CLASSES, require


def unit_token(name):
    """Match the unit name tokens used by the native catalogue in src/npc.rs."""
    raw = name.encode("ascii")
    m = 0x5BD1E995
    h = 0x31415926 ^ len(raw)
    end = len(raw) & ~3
    for pos in range(0, end, 4):
        k = int.from_bytes(raw[pos : pos + 4], "little") * m & 0xFFFFFFFF
        h = (h * m ^ ((k ^ (k >> 24)) * m)) & 0xFFFFFFFF
    if end < len(raw):
        h = (h ^ int.from_bytes(raw[end:], "little")) * m & 0xFFFFFFFF
    h = (h ^ (h >> 13)) * m & 0xFFFFFFFF
    return h ^ (h >> 15)


def unit_classes():
    names = {
        "trooper_normal": "trooper_ranged",
        "trooper_melee": "trooper_melee",
        "trooper_medic": "trooper_medic",
        "npc_shielded_sentry": "summon_turret",
        "npc_necro_skele": "summon_skeleton",
        "npc_boss_tier1": "guardian_amber",
        "alt_npc_boss_tier1": "guardian_sapphire",
        "npc_barrack_boss_amber": "base_guardian_amber",
        "npc_barrack_boss_sapphire": "base_guardian_sapphire",
        "npc_boss_tier2": "walker_amber",
        "alt_npc_boss_tier2": "walker_sapphire",
        "npc_boss_tier2_weak": "walker_amber",
        "alt_npc_boss_tier2_weak": "walker_sapphire",
        "npc_boss_tier3": "patron_amber",
        "alt_npc_boss_tier3": "patron_sapphire",
        "neutral_library_weak": "neutral_bookmoth",
        "neutral_library_normal": "neutral_library_watcher",
        "neutral_library_strong": "neutral_library_watcher",
    }
    for k in CLASSES + ["neutral_trooper"]:
        if k.startswith("neutral_") and k not in (
            "neutral_bookmoth",
            "neutral_library_watcher",
        ):
            for tier in ("weak", "normal", "strong"):
                names[k + "_" + tier] = (
                    "neutral_drain_creature" if k == "neutral_trooper" else k
                )
    return {unit_token(k): v for k, v in names.items()}


UNITS = unit_classes()


def category(actor):
    if actor.hero is not None:
        return f"hero_{actor.hero}"
    name = UNITS.get(actor.token)
    if name and name.startswith("trooper_"):
        side = {2: "amber", 3: "sapphire"}.get(actor.team)
        return name + "_" + side if side else None
    if name and name.endswith(("_amber", "_sapphire")):
        side = {2: "amber", 3: "sapphire"}.get(actor.team)
        if not side or not name.endswith("_" + side):
            return None
        if name.startswith("walker_"):
            return "walker"
    return name


def identify(codes, candidates, width, height):
    require(
        len(codes) == 4 + 2 * len(candidates).bit_length(), "Incomplete actor codes"
    )
    pixels = codes[1]
    require(
        not codes[0] and not codes[-1] and pixels == codes[-2],
        "Depth changed during repeat",
    )
    owners = dict.fromkeys(pixels, 0)
    for bit, (a, b) in enumerate(zip(codes[2:-2:2], codes[3:-2:2], strict=True)):
        require(a.isdisjoint(b) and a | b == pixels, "Ambiguous actor depth")
        for pixel in a:
            owners[pixel] |= 1 << bit
    rects = {}
    for pixel, index in owners.items():
        require(
            0 < index <= len(candidates) and 0 <= pixel < width * height,
            "Invalid owner or pixel",
        )
        y, x = divmod(pixel, width)
        rect = rects.get(index)
        if rect is None:
            rects[index] = [x, y, x + 1, y + 1, 1]
        else:
            rect[0] = min(rect[0], x)
            rect[1] = min(rect[1], y)
            if x >= rect[2]:
                rect[2] = x + 1
            if y >= rect[3]:
                rect[3] = y + 1
            rect[4] += 1
    objects = []
    for index, rect in sorted(rects.items()):
        actor = candidates[index - 1]
        objects.append(
            {
                "class": category(actor),
                "id": actor.entity,
                "bbox": rect[:4],
                "team": actor.team,
                "pixels": rect[4],
                "model": actor.model,
            }
        )
    return objects
