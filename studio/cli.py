"""ReplayLab Studio for Windows. Run from the installed studio folder."""

import argparse
import json
import subprocess
import sys
from pathlib import Path

import dataset
import library as lib


def previews(folder):
    helper = lib.HERE.parent / "replaylab-previews.exe"
    lib.require(
        helper.is_file(),
        f"Missing {helper}. Install the preview helper or use --no-previews.",
    )
    result = subprocess.run([helper, folder])
    lib.require(
        result.returncode == 0,
        f'Preview export failed. Retry with previews "{folder}".',
    )
    print("Previews", folder / "previews")


def main():
    if len(sys.argv) > 1 and (
        sys.argv[1] in ("expand", "coverage", "states", "export")
        or (
            sys.argv[1] == "collect"
            and len(sys.argv) > 2
            and not sys.argv[2].isdecimal()
        )
    ):
        sys.exit(subprocess.run([lib.EDITOR, "studio", *sys.argv[1:]]).returncode)

    parser = argparse.ArgumentParser(
        description="Build YOLO datasets from offline public Deadlock replays."
    )
    sub = parser.add_subparsers(dest="action", required=True)
    for name in ("local", "builds", "save-build"):
        sub.add_parser(name)
    sub.add_parser("entities", help="List every class and how its labels are made")
    p = sub.add_parser(
        "annotate", help="Review or draw boxes in an image folder or job"
    )
    p.add_argument("folder", type=Path, nargs="?")
    p = sub.add_parser("platform", help="Create an Ultralytics detection ZIP")
    p.add_argument("folder", type=Path)
    p.add_argument("zip", type=Path)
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
            p.add_argument(
                "--no-previews", action="store_true", help="Skip marked PNG copies"
            )
    p = sub.add_parser("collect", help="Fetch the next compatible public matches")
    p.add_argument("count", type=int)
    p.add_argument("--budget-gib", type=int, default=48)
    p.add_argument("--build", default="installed")
    p = sub.add_parser("filter")
    p.add_argument("source", type=Path)
    p.add_argument("output", type=Path)
    p.add_argument("names", nargs="+")
    p.add_argument("--no-previews", action="store_true", help="Skip marked PNG copies")
    p = sub.add_parser(
        "previews", aliases=["preview"], help="Draw saved YOLO boxes on separate PNGs"
    )
    p.add_argument("dataset", type=Path, help="Job folder or dataset folder")
    p = sub.add_parser("verify")
    p.add_argument("dataset", type=Path)
    args = parser.parse_args()
    action = args.action
    if action == "entities":
        names = lib.read(lib.HERE / "titles-6965.json") | lib.EXTRA_CLASSES | lib.REVIEW
        for key in lib.ENTITIES:
            print(
                key,
                names[key],
                "review" if key in lib.REVIEW else "automatic",
                sep=" / ",
            )
    elif action in ("platform", "annotate"):
        cmd = [lib.EDITOR]
        if action == "platform":
            cmd.extend(["platform", args.folder, args.zip])
        elif args.folder:
            cmd.append(args.folder.resolve())
        sys.exit(subprocess.run(cmd, check=False).returncode)
    elif action == "local":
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
        roster = roster | lib.EXTRA_CLASSES
        for name in lib.SELECTABLE:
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
        c = dataset.capture_config(dataset.check(lib.read(args.profile)))
        source, records = dataset.resolve(c)
        for mid, digest in records.items():
            if c.get("events"):
                import tempfile

                with tempfile.TemporaryDirectory() as work:
                    list(
                        dataset.event_batches(
                            mid, c, source, digest, Path(work), plan_only=True
                        )
                    )
            if not c.get("fight_views", True):
                continue
            path, ids = dataset.plan_for(mid, c, source, digest)
            print(mid, path, len(ids), "planned views", ids[:32])
    else:
        if action == "filter":
            report = dataset.refilter(args.source, args.output, args.names)
            folder = args.output.resolve()
        elif action == "verify":
            report = dataset.verify(args.dataset)
        elif action in ("previews", "preview"):
            folder = dataset.current(args.dataset.resolve())
            if not (folder / "data.yaml").exists() and (folder / "dataset").is_dir():
                folder = folder / "dataset"
            dataset.verify(folder)
            previews(folder)
            return
        else:
            job = dataset.check(lib.read(args.profile))
            report = dataset.generate(job, args.output)
            if dataset.needs_review(job) and (args.output / "for-review").exists():
                print(
                    "Export verified measurements or open Annotate to review outstanding candidates."
                )
                print(f'replaylab.cmd annotate "{args.output.resolve()}"')
                return
            folder = dataset.current(args.output.resolve())
            print(folder / "data.yaml")
        if action in ("run", "filter") and not args.no_previews:
            previews(folder)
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
