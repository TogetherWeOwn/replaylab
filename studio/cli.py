"""ReplayLab Studio for Windows. Run from the installed studio folder."""

import argparse
import json
import sys
from pathlib import Path

import dataset
import library as lib


def main():
    parser = argparse.ArgumentParser(
        description="Build YOLO datasets from offline public Deadlock replays."
    )
    sub = parser.add_subparsers(dest="action", required=True)
    for name in ("local", "builds", "save-build"):
        sub.add_parser(name)
    sub.add_parser("classes").add_argument("--build", default="installed")
    p = sub.add_parser("browse")
    p.add_argument("--limit", type=int, default=30)
    p = sub.add_parser("inspect")
    p.add_argument("files", type=Path, nargs="+")
    for action in ("download", "import"):
        p = sub.add_parser(action)
        p.add_argument("items", type=int if action == "download" else Path, nargs="+")
        p.add_argument("--build", default="installed")
        p.add_argument("--budget-gib", type=int, default=48)
    p = sub.add_parser("init")
    p.add_argument("profile", type=Path)
    p.add_argument("matches", type=int, nargs="*")
    for action in ("run", "plan"):
        p = sub.add_parser(action)
        p.add_argument("profile", type=Path)
        if action == "run":
            p.add_argument("output", type=Path)
    p = sub.add_parser("collect", help="Fetch the next compatible public matches")
    p.add_argument("count", type=int)
    p.add_argument("--budget-gib", type=int, default=48)
    p.add_argument("--build", default="installed")
    p = sub.add_parser("filter")
    p.add_argument("source", type=Path)
    p.add_argument("output", type=Path)
    p.add_argument("names", nargs="+")
    p = sub.add_parser("verify")
    p.add_argument("dataset", type=Path)
    args = parser.parse_args()
    action = args.action
    if action == "local":
        for r in lib.local():
            print(
                r["match_id"],
                "client",
                r["client"],
                r["bytes"],
                "bytes",
                r.get("hero_ids", []),
            )
    elif action == "inspect":
        profiles = lib.capture_profiles()
        for path in args.files:
            client = lib.header(path)
            builds = [str(n) for n, v in profiles.items() if v == client]
            hint = ", ".join(builds) if builds else "none"
            print(path, "client", client, "known Steam build profiles", hint)
    elif action == "classes":
        roster = lib.targets(args.build)["names"]
        for name in lib.CLASSES:
            print(name, roster.get(name, ""))
    elif action == "builds":
        versions, errors = lib.builds()
        profiles = lib.capture_profiles()
        for error in errors:
            print(error, file=sys.stderr)
        lib.require(versions, "No installed or saved game found")
        for key, info in versions.items():
            origin = "Installed" if key == "installed" else "Saved"
            supported = profiles.get(info["build"]) == info["client"]
            print(
                origin,
                "Steam build",
                info["build"],
                "client",
                info["client"],
                "capture profile available" if supported else "no capture profile",
            )
    elif action == "save-build":
        print("Verified saved bytes", lib.archive())
    elif action == "browse":
        for row in lib.recent(args.limit):
            print(row["match_id"], row["duration_s"], "seconds")
    elif action == "collect":
        lib.require(1 <= args.count <= 100, "Choose 1 to 100 matches per request")
        before = {r["match_id"] for r in lib.local()}
        lib.native(
            "fetch",
            "--count",
            args.count,
            "--npcs",
            "--budget-gib",
            args.budget_gib,
            "--max-lookups",
            min(args.count * 12, 500),
            build=args.build,
        )
        new = {r["match_id"] for r in lib.local()} - before
        print("Downloaded", sorted(new))
        lib.require(
            len(new) >= args.count, "Requested count unavailable in the public feed"
        )
    elif action == "download":
        lib.fetch(args.items, args.build, args.budget_gib)
        print("Available", args.items)
    elif action == "import":
        print("Available", list(lib.ingest(args.items, args.build, args.budget_gib)))
    elif action == "init":
        with args.profile.open("x", encoding="utf-8") as f:
            json.dump(dataset.DEFAULT | {"matches": args.matches}, f, indent=2)
    elif action == "plan":
        c = dataset.check(lib.read(args.profile))
        source, records = dataset.resolve(c)
        for mid, digest in records.items():
            path, ids = dataset.plan_for(mid, c, source, digest)
            print(mid, path, len(ids), "planned views", ids[:32])
    else:
        if action == "filter":
            report = dataset.refilter(args.source, args.output, args.names)
        elif action == "verify":
            report = dataset.verify(args.dataset)
        else:
            report = dataset.generate(lib.read(args.profile), args.output)
            print(args.output.resolve() / "dataset/data.yaml")
        print(
            json.dumps({k: report[k] for k in ("images", "boxes", "skipped")}, indent=2)
        )
        if not report["images"].get("val"):
            print("No validation images. Use a separate match for validation.")
        if not report["images"].get("train"):
            sys.exit("No training split. Select a training match.")


if __name__ == "__main__":
    try:
        main()
    except (ValueError, RuntimeError, OSError, KeyError, TypeError) as error:
        sys.exit(f"ReplayLab: {error}")
