"""Compare the packaged Studio commands using temporary, synthetic files."""

import json
import os
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path


def main():
    native = Path(sys.argv[1]).resolve()
    old = [sys.executable, "-B", Path(__file__).with_name("cli.py").resolve()]
    new = [native, "studio"]
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        env = dict(os.environ, REPLAYLAB_HOME=tmp, PYTHONUTF8="1")
        env.pop("STEAM_ROOT", None)

        def run(program, *args, valid=True):
            result = subprocess.run(
                [*program, *args], env=env, capture_output=True, encoding="utf-8"
            )
            if (result.returncode == 0) != valid:
                raise RuntimeError(f"{program} {args} {result.stderr}")
            return result.stdout

        def compare(*args):
            a = run(old, *args)
            b = run(new, *args)
            if a != b:
                raise ValueError(f"{args} differ: {a[:200]} vs {b[:200]}")

        if sys.platform == "linux":
            binary = root / "replaylab-annotate"
            shutil.copy2(native, binary)
            new = [binary, "studio"]
            saved = root / "Studio/builds/27678042"
            saved.mkdir(parents=True)
            source = {"client": 6965, "build": 27678042}
            (saved / "manifest.json").write_text(json.dumps({"source": source}))
            (saved.parent / "1").mkdir()
            (saved.parent / "1/manifest.json").write_text("{}")
            if (
                run(new, "builds").strip()
                != "Saved Steam build 27678042 client 6965 capture profile available"
            ):
                raise ValueError("Missing saved build during update")
            game = root / "fixture/game/citadel"
            game.mkdir(parents=True)
            (game / "pak01_dir.vpk").write_bytes(b"synthetic")
            helper = root / "replaylab.exe"
            helper.write_text("""#!/bin/sh
set -eu
test "$1" = doctor
echo "Game ${STEAM_ROOT:-$REPLAYLAB_HOME/fixture}/game/citadel" | sed 's@/27678043/game@/27678043/steamapps/common/Deadlock/game@'
echo '{"build":27678043,"client":6965}'
""")
            helper.chmod(0o700)
            for _ in range(2):
                if run(new, "save-build").strip() != "Verified saved bytes 9":
                    raise ValueError("Invalid snapshot size")
            snapshot = saved.parent / "27678043"
            if (
                "steamapps/appmanifest_1422450.acf"
                not in json.loads((snapshot / "manifest.json").read_bytes())["files"]
            ):
                raise ValueError("Missing archived manifest")
            (
                snapshot / "steamapps/common/Deadlock/game/citadel/pak01_dir.vpk"
            ).write_bytes(b"changed")
            run(new, "save-build", valid=False)
        compare("entities")
        compare("local")
        for program, name in [(old, "old"), (new, "new")]:
            target = root / name
            run(program, "init", target, "11", "25")
            run(program, "init", target, "34", valid=False)
        if json.loads((root / "old").read_bytes()) != json.loads(
            (root / "new").read_bytes()
        ):
            raise ValueError("Different profile")
        for mid in [11, 25]:
            folder = root / "library" / str(mid)
            folder.mkdir(parents=True)
            demo = folder / f"{mid}.dem"
            prefix = b"PBDEMS2\0" + bytes(8)
            header = b"\x0a\x08PBDEMS2\0\x32\x15citadel_v6965/citadel"

            def write(data):
                demo.write_bytes(prefix + bytes([1, 0, len(data)]) + data)

            write(header)
            (folder / "verified.json").write_text(
                json.dumps(
                    {
                        "match_id": mid,
                        "client": 6965,
                        "hero_ids": [1, 2],
                        "bytes": demo.stat().st_size,
                        "sha256": "0" * 64,
                    }
                )
            )
            compare("inspect", demo)
            compare("local")
        for bad in [
            header[:-1],
            header + header,
            header + b"\x00",
            header + b"\x80",
            header.replace(b"6965", b"0000"),
        ]:
            write(bad)
            for program in [old, new]:
                run(program, "inspect", demo, valid=False)
                run(program, "local", valid=False)
        print(
            "Studio CLI parity passed for catalogue, profiles, inspection and library"
        )


if __name__ == "__main__":
    main()
