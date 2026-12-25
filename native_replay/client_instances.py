import ctypes as C
import math
import re
import struct
from dataclasses import dataclass
from typing import NamedTuple

from engine_host import F, P, require

from client_layout import addresses, match_variant
from client_plan import installed_variant, module_catalog
from client_start import B, integer, ptr
from client_view import class_id, current_members, entity


class Component(NamedTuple):
    render_type: int
    enable_rendering: int


def measurement_layout(game):
    hashes = installed_variant(game)
    _, _, variants = module_catalog()
    component = match_variant(variants, hashes).get("measurement")
    require(isinstance(component, dict), "No reviewed depth layout for this client")
    return addresses(Component, component)


@dataclass(frozen=True)
class Instance:
    entity: int
    serial: int
    kind: str
    team: int
    hero: int | None
    token: int | None
    model: str | None
    origin: tuple[float, float, float]
    drawable: bool


def actor_kind(name, label):
    player = name == "C_CitadelPlayerPawn@@"
    require(player == (label == b"player"), "Changed player class")
    if player:
        return "CCitadelPlayerPawn"
    helper = name == "CNPC_FamiliarHelper@@"
    require(
        helper == (label == b"npc_familiar_helper"), "Changed Familiar Helper identity"
    )
    if helper:
        return "CNPC_FamiliarHelper"
    if name.startswith("C_NPC_") and name.endswith("@@"):
        return name[0] + name[2:-2]
    require(
        not name.startswith("CNPC_") and not label.startswith(b"npc_"),
        "Unrecognized NPC class",
    )
    return None


def cast(p):
    members = current_members(p)
    result = []
    for i in range(members.bit_length()):
        if not (members >> i) & 1:
            continue
        obj, serial, label = entity(p, i)
        kind = actor_kind(class_id(p.runtime.modules, obj), label)
        if kind is None:
            continue
        player = kind == "CCitadelPlayerPawn"
        node = ptr(obj + 0x330)
        rc = ptr(obj + 0x338)
        require(
            node and ptr(node + 0x30) == obj and rc and ptr(rc + 8) == obj,
            "Unknown scene node",
        )
        pos = struct.unpack("<fff", C.string_at(node + 0xC8, 12))
        require(all(math.isfinite(x) for x in pos), "Invalid actor position")
        enabled = bool(B.from_address(rc + 0x58).value)
        suppressed = bool(integer(obj + 0x528) & 0x20)
        model = None
        if enabled:
            resource = ptr(node + 0x1E0)
            path = ptr(node + 0x1E8)
            require(
                not suppressed
                and resource
                and ptr(resource)
                and path
                and B.from_address(rc + 0xA8).value
                and not B.from_address(node + 0x103).value,
                "Unsettled drawable actor " + str(i),
            )
            model = C.string_at(path, 256).split(b"\0", 1)[0].decode("ascii")
            require(
                re.fullmatch(r"[a-zA-Z0-9._/-]{1,244}\.vmdl", model)
                and ".." not in model,
                "Unrecognized actor model",
            )
        else:
            require(suppressed, "Unproven non-rendering actor " + str(i))
        result.append(
            Instance(
                i,
                serial,
                kind,
                C.c_ubyte.from_address(obj + 0x3EF).value,
                integer(obj + 0x1640) if player else None,
                None if player else C.c_uint32.from_address(obj + 0x388).value,
                model,
                pos,
                enabled,
            )
        )
    require(
        0 < len(result) <= 1024 and sum(a.hero is not None for a in result) == 12,
        "Incomplete actor list",
    )
    return result


def render_component(p, member, layout, enabled):
    base = p.runtime.modules["client"]._handle
    obj, serial, _ = entity(p, member.entity)
    rc = ptr(obj + 0x338)
    require(
        serial == member.serial
        and rc
        and ptr(rc) == base + layout.render_type
        and ptr(rc + 8) == obj
        and B.from_address(rc + 0x58).value == enabled
        and B.from_address(rc + 0xA8).value,
        "Render component changed",
    )
    children = integer(rc + 0x38)
    require(
        0 <= children <= 48 and (not children or ptr(rc + 0x40)),
        "Invalid render attachment list",
    )
    return rc


def show(p, subjects, layout, enable):
    if not subjects:
        return
    apply = F(None, P, B)(p.runtime.modules["client"]._handle + layout.enable_rendering)
    for member in subjects:
        rc = render_component(p, member, layout, not enable)
        apply(rc, enable)
        require(
            B.from_address(rc + 0x58).value == enable, "Rendering state did not change"
        )
