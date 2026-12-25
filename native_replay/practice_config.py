"""Read the installed practice profiles and check the isolated server session."""

import ctypes as C
import hashlib
import os
import struct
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


class Endpoints:
    def __init__(self):
        self.checks = 0
        self.buffer = C.create_string_buffer(1 << 20)

    def check(self):
        for proto, af, kind, width, pidoff in [
            ("Udp", 2, 1, 12, 8),
            ("Udp", 23, 1, 28, 24),
            ("Tcp", 2, 5, 24, 20),
            ("Tcp", 23, 5, 56, 52),
        ]:
            fn = getattr(C.windll.iphlpapi, "GetExtended" + proto + "Table")
            length = C.c_ulong(len(self.buffer))
            rv = fn(self.buffer, C.byref(length), 0, af, kind, 0)
            require(
                rv == 0 and 4 <= length.value <= len(self.buffer),
                "Cannot check local server endpoints",
            )
            n = struct.unpack_from("<I", self.buffer, 0)[0]
            require(n * width + 4 <= length.value, "Invalid endpoint report")
            if any(
                struct.unpack_from("<I", self.buffer, 4 + i * width + pidoff)[0]
                == os.getpid()
                for i in range(n)
            ):
                os._exit(51)
        self.checks += 1


class PracticeSettings:
    def __init__(self, rt, settings):
        self.cv = ptr(rt.modules["server"]._handle + 0x4815A48)
        self.tier = rt.modules["tier0"]._handle
        require(
            self.cv
            and ptr(self.cv) == self.tier + 0x313208
            and ptr(self.tier + 0x3A1768) == self.cv,
            "Unexpected variable service",
        )
        self.values = {}
        self.refs = {}
        self.apply(settings)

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

    def apply(self, settings):
        self.values.update(settings)
        for name, value in settings.items():
            ref = self.lookup(name)
            self.refs[name] = ref
            if ref and self.current(name) != value:
                F(None, P, I, S)(self.tier + 0x210470)(
                    C.addressof(ref), 0, str(value).encode("ascii")
                )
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
    sv = rt.modules["server"]._handle
    tier = rt.modules["tier0"]
    cfg = rt.host.interfaces["GameConfigServerV001"]
    require(
        ptr(cfg) == sv + 0x2D19AA0 and ptr(ptr(cfg) + 21 * 8) == sv + 0x1D9D7D0,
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
        F(P, P, P, B)(sv + 0x1BE7B50)(opts, None, False) == opts
        and ptr(opts) == sv + 0x311D5E0,
        "session config",
    )
    storage[0] = sv + 0x3178C80
    storage[2] |= 0x20
    empty = F(P, P, P)(sv + 0x236E0A0)(opts + 0x58, None)
    require(empty and not integer(empty + 0x10), "session data")
    storage[0] = sv + 0x3178D10
    require(invoke(cfg, 21, B, (P, kv), (P, opts)), "session refused")
    check_local(opts)
    return kv
