"""Read the installed practice profiles and check the isolated server session."""

import ctypes as C
import hashlib
from contextlib import ExitStack, contextmanager
from pathlib import Path

from engine_host import F, I, P, S, require

from client_start import B, integer, invoke, ptr

PROFILES = {
    "citadel_local_botmatch": "0389f09fbeb1c152a34f1c2875017a4c690d144c66e41d8d2c189aed90d9aa3c",
    "citadel_botmatch_6v6_spectator": "7118d7b4a8e0181f2d73a26a40503dc3921769306943510a9e4c91d8b75cd082",
}
UNAVAILABLE = {"citadel_pre_match_wait", "citadel_bot_attack_enemies"}
CAPTURE = {
    "tv_enable_delta_frames": 0,
    "tv_transmitall": 1,
    "tv_record_immediate": 1,
    "tv_snapshotrate": 64,
}
LOCAL = {
    "sv_matchmaking_enabled",
    "tv_citadel_auto_record",
    "tv_enable",
    "tv_broadcast",
    "citadel_send_gc_match_info_s",
    "citadel_upload_replay_enabled",
    "spec_replay_enable",
}


def practice_options(game: Path):
    options = {}
    for name, digest in PROFILES.items():
        data = (game / "citadel" / "cfg" / (name + ".cfg")).read_bytes()
        require(
            hashlib.sha256(data).hexdigest() == digest,
            "Review changed practice profile " + name,
        )
        for line in data.decode("ascii").splitlines():
            line = line.partition("//")[0].strip()
            if line:
                key, raw = line.split()
                value = int(raw)
                require(
                    options.get(key, value) == value, "Conflicting practice setting"
                )
                options[key] = value
    require(
        all(options.get(key) == 0 for key in LOCAL)
        and options.get("citadel_spawn_practice_bots_count") == 6,
        "Practice profile is not local six-on-six",
    )
    return options


class _Variables:
    def __init__(self, rt):
        self.tier = rt.modules["tier0"]._handle
        self.cv = ptr(self.tier + 0x3A1768)
        require(
            self.cv and ptr(self.cv) == self.tier + 0x313208,
            "Unexpected variable service",
        )
        self.refs = {}

    def lookup(self, name):
        ref = C.c_uint64(0xFFFFFFFF)
        require(
            invoke(self.cv, 11, P, (P, C.addressof(ref)), (S, name.encode()), (I, 0))
            == C.addressof(ref),
            "Variable lookup failed",
        )
        if ref.value & 0xFFFF == 0xFFFF:
            return None
        obj = (C.c_uint64 * 2)()
        F(P, P, C.c_uint64, I)(self.tier + 0x20EBB0)(C.addressof(obj), ref.value, -1)
        require(
            obj[1] and S.from_address(obj[1]).value == name.encode(),
            "Unexpected variable",
        )
        return obj

    def current(self, name):
        ref = self.refs[name]
        if ref is None:
            return None
        kind = C.c_short.from_address(ref[1] + 0x28).value
        require(kind in (0, 5, 9), "Unexpected setting type")
        return {0: C.c_bool, 5: I, 9: C.c_float}[kind].from_address(ref[1] + 0x58).value

    def set_value(self, name, value):
        F(None, P, I, S)(self.tier + 0x210470)(
            C.addressof(self.refs[name]), 0, str(value).encode("ascii")
        )


GLOW_SETTINGS = ("citadel_player_glow_disabled", "citadel_trooper_glow_disabled")


@contextmanager
def without_spectator_glow(rt):
    variables = _Variables(rt)

    def check():
        for name in GLOW_SETTINGS:
            require(variables.current(name) is True, "Replay glow changed: " + name)

    def restore(name):
        variables.set_value(name, 0)
        require(variables.current(name) is False, "Could not restore " + name)

    with ExitStack() as cleanup:
        for name in GLOW_SETTINGS:
            variables.refs[name] = variables.lookup(name)
            value = variables.current(name)
            require(type(value) is bool, "Expected a replay display switch: " + name)
            if not value:
                cleanup.callback(restore, name)
                variables.set_value(name, 1)
        check()
        yield check
        check()


class PracticeSettings(_Variables):
    def __init__(self, rt, settings):
        super().__init__(rt)
        require(
            ptr(rt.modules.server.convars) == self.cv, "Unexpected server variables"
        )
        self.values = {}
        self.apply(settings)

    def apply(self, settings):
        self.values.update(settings)
        for name, value in settings.items():
            ref = self.lookup(name)
            self.refs[name] = ref
            if ref and self.current(name) != value:
                self.set_value(name, value)
        self.verify()

    def verify(self):
        require(
            {name for name, ref in self.refs.items() if not ref} == UNAVAILABLE,
            "Unexpected missing settings",
        )
        for name, value in self.values.items():
            if name not in UNAVAILABLE:
                require(
                    self.current(name) == value, "Practice option not applied: " + name
                )


def check_local(addr):
    require(
        addr
        and C.string_at(addr + 0x84, 2) == b"\1\1"
        and not B.from_address(addr + 0x72).value,
        "Local server mode not confirmed",
    )


def local_session(rt):
    sv = rt.modules.server
    tier = rt.modules["tier0"]
    cfg = rt.host.interfaces["GameConfigServerV001"]
    require(
        ptr(cfg) == sv.config_owner_type
        and ptr(ptr(cfg) + 21 * 8) == sv.configure_local,
        "Server configuration changed",
    )
    makekv = F(P, S, S, P)(("?FromString@KeyValues@@SAPEAV1@PEBD0PEAPEBD@Z", tier))
    kv = makekv(b"Game", b"", None)
    require(kv, "KeyValues service")
    setarg = F(None, P, S, S)(("?SetString@KeyValues@@QEAAXPEBD0@Z", tier))
    for k, v in (
        (b"mode", b"listenserver"),
        (b"levelname", b"dl_midtown"),
        (b"loadmap", b"1"),
        (b"localonly", b"1"),
        (b"no_steam_server", b"1"),
        (b"System/network", b"offline"),
    ):
        setarg(kv, k, v)
    storage = (C.c_uint64 * 20)()
    opts = C.addressof(storage)
    require(
        F(P, P, P, B)(sv.init_session)(opts, None, False) == opts
        and ptr(opts) == sv.session_message_type,
        "session config",
    )
    storage[0] = sv.base_options_type
    storage[2] |= 0x20
    empty = F(P, P, P)(sv.init_payload)(opts + 0x58, None)
    require(empty and not integer(empty + 0x10), "session data")
    storage[0] = sv.session_options_type
    require(invoke(cfg, 21, B, (P, kv), (P, opts)), "session refused")
    check_local(opts)
    return kv
