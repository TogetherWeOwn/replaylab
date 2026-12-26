"""ReplayLab local library, version check and opt-in immutable game copies."""

import hashlib
import json
import os
import re
import shutil
import stat
import subprocess
import tempfile
import time
import urllib.request
from collections import deque
from pathlib import Path

HERE = Path(__file__).resolve().parent
BIN = HERE.parent / "replaylab.exe"


def data_root():
    if "REPLAYLAB_HOME" in os.environ:
        return Path(os.environ["REPLAYLAB_HOME"]).resolve()
    local = os.environ.get("LOCALAPPDATA")
    if not local and os.name == "nt":
        import ctypes

        buffer = ctypes.create_unicode_buffer(260)
        if ctypes.windll.shell32.SHGetFolderPathW(None, 28, None, 0, buffer) == 0:
            local = buffer.value
    profile = (Path(local) if local else Path.home()) / "ReplayLab"
    settings = profile / "paths.json"
    if not settings.exists():
        return profile
    data = Path(json.loads(settings.read_bytes())["data"])
    if not data.is_absolute():
        raise ValueError("ReplayLab needs an absolute data directory")
    return data


HOME = data_root()
LIB = HOME / "library"
STORE = HOME / "Studio"
BUILDS = STORE / "builds"
CLASSES = json.loads((HERE / "classes.json").read_bytes())
EXTRA_CLASSES = json.loads((HERE / "extra-classes.json").read_bytes())
SELECTABLE = CLASSES + list(EXTRA_CLASSES)
CATALOG = json.loads((HERE / "catalog.json").read_bytes())
REVIEW = {r["key"]: r["name"] for r in CATALOG if r["key"] not in SELECTABLE}
ENTITIES = SELECTABLE + list(REVIEW)
EDITOR = HERE.parent / "replaylab-annotate.exe"
REGIONAL_PACKAGES = tuple(
    Path(f"citadel_{language}", filename)
    for language in (
        "brazilian czech french german indonesian italian koreana latam "
        "polish russian schinese spanish thai turkish ukrainian"
    ).split()
    for filename in ("pak01_dir.vpk", "pak01_000.vpk")
) + (Path("citadel_lv/maps/ui/hero_prefabs/drifter.vpk"),)


def require(ok, message):
    if not ok:
        raise ValueError(message)


def read(path):
    return json.loads(Path(path).read_bytes())


def atomic(path, data):
    path.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.NamedTemporaryFile(dir=path.parent, delete=False) as f:
        f.write(data)
    os.replace(f.name, path)


def save(path, data):
    atomic(path, (json.dumps(data, indent=2, allow_nan=False) + "\n").encode())


def sha(path):
    with open(path, "rb") as f:
        return hashlib.file_digest(f, "sha256").hexdigest()


def batch_program(folder, options):
    extended = BIN.with_name("replaylab-entities.exe")
    current = BIN.with_name("replaylab-studio.exe")
    fast = BIN.with_name("replaylab-batch.exe")
    if "--resume" in options:
        expected = read(Path(folder) / "batch.json")["producer_sha256"]
        for binary in (
            extended,
            current,
            fast,
            BIN,
            BIN.with_name("replaylab-previous.exe"),
        ):
            if binary.is_file() and sha(binary) == expected:
                return binary
        raise ValueError(
            "Restore the exact ReplayLab executable that began this batch."
        )
    if "--render-classes" in options:
        return BIN
    if "--extra-targets" in options:
        require(extended.is_file(), f"Install {extended} to capture objectives")
        return extended
    if current.is_file():
        return current
    if "--share-scene" in options and fast.is_file():
        return fast
    return BIN


def native(*args, build="installed", quiet=False):
    env = dict(os.environ, REPLAYLAB_HOME=str(HOME))
    if build != "installed":
        env["STEAM_ROOT"] = str(build_dir(build))
    program = batch_program(args[1], args[2:]) if args[0] == "client-batch" else BIN
    cmd = [str(program), *map(str, args)]
    if args[0] == "client-batch":
        tail = deque(maxlen=12)
        with subprocess.Popen(
            cmd,
            env=env,
            stdin=subprocess.DEVNULL,
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            text=True,
            errors="replace",
        ) as process:
            for line in process.stdout:
                tail.append(line)
                if not quiet or line.startswith(
                    ("Match ", "Sharing ", "Using a fresh", "Retrying ")
                ):
                    print(line.rstrip(), flush=True)
            if process.wait():
                raise RuntimeError("client-batch failed. " + "".join(tail)[-1300:])
        return "".join(tail)
    result = subprocess.run(
        cmd,
        check=False,
        env=env,
        stdin=subprocess.DEVNULL,
        capture_output=True,
        text=True,
        errors="replace",
    )
    if result.returncode:
        raise RuntimeError(
            f"{args[0]} failed. " + (result.stderr or result.stdout)[-1300:]
        )
    if not quiet and result.stdout.strip():
        print(result.stdout.strip(), flush=True)
    return result.stdout


def doctor(build="installed"):
    out = native("doctor", build=build, quiet=True)
    folder = Path(re.search(r"(?m)^Game (.*)$", out)[1].strip()).parent
    info = json.loads(out[out.index("{") :])
    if build != "installed":
        require(
            folder.resolve()
            == (build_dir(build) / "steamapps/common/Deadlock/game").resolve()
            and str(info["build"]) == build,
            "Wrong archived game",
        )
    return folder, info


def targets(build="installed"):
    raw = native("roster", "--targets", build=build, quiet=True)
    roster = json.loads(raw[raw.index("{") :])
    require(
        roster["order"] == CLASSES and set(CLASSES) <= set(roster["names"]),
        "The game's target catalogue changed. Check classes.json against roster --targets before exporting.",
    )
    return roster


def build_dir(build):
    require(re.fullmatch("[1-9][0-9]{0,18}", str(build)), "Invalid Steam build")
    root = BUILDS / str(build)
    require((root / "manifest.json").is_file(), f"Missing saved build {build}")
    return root


def capture_profiles():
    modules = read(HERE.parent / "native_replay" / "client_modules.json")
    return {
        pair["build"]: pair["version"]
        for variant in modules["variants"]
        if (pair := variant.get("extended_build"))
    }


def builds():
    """Keep the saved inventory available during a Steam update."""
    versions = {}
    errors = []
    try:
        versions["installed"] = doctor()[1]
    except (OSError, ValueError, RuntimeError) as error:
        errors.append(f"Installed game unavailable. {error}")
    paths = [
        path
        for path in BUILDS.glob("[0-9]*/manifest.json")
        if path.parent.name.isdigit()
    ]
    for path in sorted(paths, key=lambda p: int(p.parent.name), reverse=True):
        key = path.parent.name
        try:
            info = read(path)["source"]
            require(
                type(info["build"]) is int
                and str(info["build"]) == key
                and type(info["client"]) is int
                and info["client"] > 0,
                "The saved manifest has the wrong identity",
            )
            versions[key] = info
        except (OSError, ValueError, KeyError, TypeError) as error:
            errors.append(f"Saved build {key} unavailable. {error}")
    return versions, errors


def regional_packages(game):
    for rel in REGIONAL_PACKAGES:
        path = game
        for part in rel.parts:
            path = path / part
            try:
                info = path.lstat()
            except (FileNotFoundError, NotADirectoryError):
                break
            if stat.S_ISLNK(info.st_mode) or (
                getattr(info, "st_file_attributes", 0)
                & stat.FILE_ATTRIBUTE_REPARSE_POINT
            ):
                break
        else:
            if stat.S_ISREG(info.st_mode):
                yield rel


def stock_files(game):
    yield from regional_packages(game)
    for name in ("bin", "core", "citadel"):
        for f in sorted((game / name).rglob("*")):
            rel = f.relative_to(game)
            if not f.is_file() or f.is_symlink() or f.resolve() != f.absolute():
                continue
            if len(rel.parts) > 1 and rel.parts[1] in (
                "replays",
                "save",
                "rpt",
                "tools",
            ):
                continue
            if (
                f.suffix.lower()
                in (
                    ".dll",
                    ".exe",
                    ".vpk",
                    ".gi",
                    ".signatures",
                    ".ttf",
                    ".otf",
                    ".webm",
                    ".res",
                    ".conf",
                    ".bmp",
                )
                or f.name in ("steam.inf", "steam_appid.txt")
                or f.parent.name == "cfg"
                and not f.name.startswith(("user_", "machine_", "autoexec"))
                and f.suffix in (".cfg", ".vcfg", ".vdf")
                or "resource" in rel.parts
                and f.suffix == ".txt"
            ):
                yield rel


def verify_build(build):
    root = build_dir(build)
    receipt = read(root / "manifest.json")
    for rel, digest in receipt["files"].items():
        f = root / rel
        require(
            f.resolve().is_relative_to(root.resolve()) and sha(f) == digest,
            f"Changed file {rel}",
        )
    require(doctor(build)[1] == receipt["source"], "Snapshot identity changed")
    return receipt["bytes"]


def archive():
    game, info = doctor()
    key = str(info["build"])
    target = BUILDS / key
    if target.exists():
        return verify_build(key)
    BUILDS.mkdir(parents=True, exist_ok=True)
    items = list(stock_files(game.resolve()))
    total = sum((game / r).stat().st_size for r in items)
    require(
        shutil.disk_usage(BUILDS).free > total + 2**30,
        "Insufficient space for snapshot",
    )
    print(f"Saving {len(items)} files, {total:,} bytes for build {key}", flush=True)
    with tempfile.TemporaryDirectory(dir=BUILDS) as tmp:
        stage = Path(tmp) / "build"
        dest = stage / "steamapps/common/Deadlock/game"
        dest.mkdir(parents=True)
        meta = stage / "steamapps/appmanifest_1422450.acf"
        fields = {
            "appid": "1422450",
            "StateFlags": "4",
            "buildid": key,
            "TargetBuildID": key,
            "installdir": "Deadlock",
        }
        meta.write_text(
            '"AppState"\n{\n'
            + "".join(f'\t"{k}"\t\t"{v}"\n' for k, v in fields.items())
            + "}\n"
        )
        hashes = {meta.relative_to(stage).as_posix(): sha(meta)}
        for rel in items:
            src, dst = game / rel, dest / rel
            dst.parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(src, dst)
            digest = sha(dst)
            require(digest == sha(src), f"Source changed {rel}")
            hashes[dst.relative_to(stage).as_posix()] = digest
        require(doctor()[1] == info, "Steam updated during backup")
        save(stage / "manifest.json", {"source": info, "files": hashes, "bytes": total})
        stage.rename(target)
    return total


def header(path):
    with open(path, "rb") as f:
        data = f.read(65536)
    require(data[:8] == b"PBDEMS2\0", "Expected a Source 2 replay")
    pos = 16

    def varint():
        nonlocal pos
        value = 0
        for shift in range(0, 70, 7):
            require(pos < len(data), "Truncated demo")
            byte = data[pos]
            pos += 1
            value |= (byte & 127) << shift
            if byte < 128:
                return value
        raise ValueError("Malformed header")

    require(varint() == 1, "Expected a demo file header")
    varint()
    size = varint()
    end = pos + size
    require(end <= len(data), "Unsupported header length")
    fields = {}
    while pos < end:
        tag = varint()
        k, w = divmod(tag, 8)
        require(k > 0 and w in (0, 1, 2, 5), "Invalid header field")
        if w == 0:
            val = varint()
        else:
            n = varint() if w == 2 else (8 if w == 1 else 4)
            val = data[pos : pos + n]
            pos += n
        require(k not in (1, 6, 15) or k not in fields, "Ambiguous demo")
        fields[k] = val
    require(pos == end and fields.get(1) == b"PBDEMS2\0", "Bad demo header")
    match = re.search(rb"(?:^|/)citadel_v(\d+)/citadel$", fields.get(6, b""))
    require(match and int(match[1]) > 0, "No matching public client version")
    return int(match[1])


def local():
    for path in sorted(LIB.glob("*/verified.json"), reverse=True):
        if not path.parent.name.isdigit():
            continue
        r = read(path)
        mid = r["match_id"]
        demo = path.parent / f"{mid}.dem"
        require(
            path.parent.name == str(mid)
            and demo.stat().st_size == r["bytes"]
            and header(demo) == r["client"],
            f"Wrong or incomplete replay {mid}",
        )
        yield r


def recent(limit=50):
    req = urllib.request.Request(
        "https://api.deadlock-api.com/v1/matches/recently-fetched",
        headers={
            "User-Agent": "ReplayLab/0.1 (offline replay research)",
            "Accept": "application/json",
        },
    )
    with urllib.request.urlopen(req, timeout=25) as f:
        rows = json.loads(f.read(16 * 1024 * 1024))
    now = time.time()
    pool = {
        r["match_id"]: {k: int(r[k]) for k in ("match_id", "duration_s", "start_time")}
        for r in rows
        if r["match_mode"] == r["game_mode"] == 1
        and r["duration_s"] >= 600
        and r["start_time"] + r["duration_s"] <= now - 900
    }
    return sorted(pool.values(), key=lambda x: x["start_time"], reverse=True)[:limit]


def fetch(ids, build, budget):
    require(all(type(i) is int and 0 < i < 2**32 for i in ids), "Invalid match ID")
    pending = sorted(set(ids) - {r["match_id"] for r in local()})
    for i in range(0, len(pending), 100):
        batch = pending[i : i + 100]
        native(
            "fetch",
            "--ids",
            ",".join(map(str, batch)),
            "--npcs",
            "--count",
            len(batch),
            "--max-lookups",
            len(batch),
            "--budget-gib",
            budget,
            build=build,
        )
    missing = set(ids) - {r["match_id"] for r in local()}
    require(not missing, f"Not downloaded or incompatible: {sorted(missing)}")


def ingest(paths, build, budget):
    if not paths:
        return
    known = {r["sha256"]: r["match_id"] for r in local()}
    client = doctor(build)[1]["client"]
    for path in paths:
        require(header(path) == client, f"{path} requires a different replay client")
        digest = sha(path)
        if digest not in known:
            native(
                "import-replay",
                Path(path).resolve(),
                "--budget-gib",
                budget,
                build=build,
            )
            known = {r["sha256"]: r["match_id"] for r in local()}
        require(digest in known, "Replay did not enter the library")
        yield known[digest]
