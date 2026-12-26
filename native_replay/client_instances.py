import ctypes as C
import math
import re
import struct
from dataclasses import dataclass
from typing import NamedTuple

from client_layout import addresses, match_variant
from client_plan import installed_variant, module_catalog, require_view
from client_start import B, integer, ptr
from client_view import class_id, current_members, entity
from engine_host import F, P, require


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


SUMMONS = {
    "CNPC_FamiliarHelper@@": b"npc_familiar_helper",
    "CNPC_NurseLeech@@": b"npc_nurse_leech",
}


def actor_kind(name, label, slot=None, serial=None):
    player = name == "C_CitadelPlayerPawn@@"
    require(player == (label == b"player"), "Changed player class")
    if player:
        return "CCitadelPlayerPawn"
    skull = name in ("CNecro_HauntingSkullEntity@@", "C_Necro_HauntingSkullEntity@@")
    require(skull == (label == b"npc_necro_hauntingskull"), "Changed Deadhead class")
    if skull:
        return "CNecro_HauntingSkullEntity"
    if name in SUMMONS:
        require(label == SUMMONS[name], "Changed summon label for " + name)
        return name[:-2]
    require(label not in SUMMONS.values(), "Changed summon class")
    if name.startswith("C_NPC_") and name.endswith("@@"):
        canonical = name[0] + name[2:]
        require(canonical not in SUMMONS, "Changed summon class")
        return canonical[:-2]
    if name.startswith("CNPC_") or label.startswith(b"npc_"):
        if " 0x" in name:
            name = "unresolved"
        require_view(
            False,
            f"Unrecognized NPC class #{slot} serial {serial} class={ascii(name)[:72]} label={ascii(label)[:84]}",
        )
    return None


def included(actor, selection):
    if actor.hero is not None:
        return f"hero_{actor.hero}" in selection["classes"]
    if actor.kind == "CNecro_HauntingSkullEntity":
        return "deadhead" in selection["classes"]
    return actor.team in selection["units"].get(str(actor.token), ())


def rear_camp(kind, token, team, model, pos, camera):
    models = {
        2433738403: "models/npc/neutral_drain_creature/neutral_drain_creature.vmdl",
        1599666197: "models/npc/neutral_drain_creature/neutral_drain_creature_large.vmdl",
    }
    if (
        camera is None
        or kind != "CNPC_TrooperNeutral"
        or team != 4
        or not model
        or models.get(token) != model
    ):
        return False
    dx, dy, dz = (p - c for p, c in zip(pos, camera[:3], strict=True))
    pitch, yaw = map(math.radians, camera[3:5])
    forward = dx * math.cos(yaw) + dy * math.sin(yaw)
    return forward * math.cos(pitch) - dz * math.sin(pitch) < -2048


def cast(p, public_camera=None, *, settled=True):
    members = current_members(p)
    result = []
    for i in range(members.bit_length()):
        if not (members >> i) & 1:
            continue
        obj, serial, label = entity(p, i)
        kind = actor_kind(class_id(p.runtime.modules, obj), label, i, serial)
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
        if not settled and not B.from_address(rc + 0xA8).value:
            enabled = False
        suppressed = bool(integer(obj + 0x528) & 0x20)
        team = C.c_ubyte.from_address(obj + 0x3EF).value
        token = None if player else C.c_uint32.from_address(obj + 0x388).value
        model = None
        if settled and (enabled or not suppressed):
            require_view(
                enabled
                or (
                    public_camera is not None
                    and kind == "CNPC_TrooperNeutral"
                    and team == 4
                    and integer(obj + 0x528) == 0
                ),
                "Unproven non-rendering actor " + str(i),
            )
            resource = ptr(node + 0x1E0)
            path = ptr(node + 0x1E8)
            require_view(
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
            require_view(
                enabled or rear_camp(kind, token, team, model, pos, public_camera),
                "Unverified off-camera actor " + str(i),
            )
        result.append(
            Instance(
                i,
                serial,
                kind,
                team,
                integer(obj + 0x1640) if player else None,
                token,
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
        f"Render component changed for actor {member.entity}",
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
