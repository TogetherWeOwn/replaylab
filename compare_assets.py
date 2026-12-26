"""Independent check of two ReplayLab preparations. Only reads on-disk files."""
import argparse
import hashlib
import json
from pathlib import Path
import re


def digest(path):
    if path.is_symlink() or not path.is_file():
        raise ValueError(f"Expected regular file {path}")
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def read(path):
    return json.loads(path.read_bytes())


def require(condition, message):
    if not condition:
        raise ValueError(message)


def member(root, name):
    file = (root / name).resolve(strict=True)
    require(file.is_relative_to(root.resolve(strict=True)), f"Invalid member {name}")
    return file


def one(home, group, name, matches):
    found = [p for p in (home / group).glob("*/" + name)
             if re.fullmatch("[0-9a-f]{64}", p.parent.name) and matches(read(p))]
    require(len(found) == 1, f"Expected exactly one matching {group} cache, got {len(found)}")
    return found[0].parent


def snapshot(home):
    tag = (home / "current").read_text().strip()
    require(re.fullmatch("build-[1-9][0-9]*-[1-9][0-9]*", tag), "Invalid generation")
    base = member(home, tag)
    manifest = read(base / "manifest.json")
    source = manifest["source"]
    require(tag.split("-")[1] == str(source["build"]), "Generation and source differ")
    require(read(base / "complete.json") == source, "Incomplete generation")
    recipe = read(base / "recipe.json")
    staged = read(base / "digests.json")
    require(staged and staged == recipe["source_geometry"], "Map file list differs")
    require(recipe["spawns"]["map_sha256"] == source["hashes"]["maps/dl_midtown.vpk"],
            "Map and spawns differ")
    hashes = {}

    def add(key, file, expected=None):
        value = digest(file)
        if expected is not None:
            require(value == expected, f"Changed file {key}")
        hashes[key] = value

    artifacts = manifest["artifacts"]
    require({"triangles", "nodes", "recipe.json", "materials.json", "heroes.vdata",
             "abilities.vdata", "misc.vdata"} <= artifacts.keys(), "Incomplete map")
    for group in [artifacts, staged]:
        for name, expected in group.items():
            add("map/" + name, member(base, name), expected)
    for name in ("manifest.json", "digests.json", "complete.json"):
        add("map/" + name, base / name)
    unit = one(home, "units", "game.json", lambda s: s == source)
    require(read(unit / "definition-sha256.json") == recipe["unit_definition_sha256"],
            "Stale unit definitions")
    add("units/npc_units.vdata", unit / "scripts/npc_units.vdata", recipe["unit_definition_sha256"])
    index = one(home, "content", "content.json", lambda c: c["source"] == source)
    summary = read(index / "content.json")
    add("inventory/content.json", index / "content.json", read(index / "seal.json"))
    for name, key in [("entries.jsonl", "ledger"), ("graphs.json", "graph"),
                      ("animation.json", "animation"), ("tracks.bin", "tracks")]:
        add("inventory/" + name, index / name, summary[key + "_sha256"])
    actors = one(home, "actors", "actors.json",
                 lambda a: a["source"] == source and a["ledger"] == summary["ledger_sha256"])
    roster = read(actors / "actors.json")
    add("actors/actors.json", actors / "actors.json")
    models = roster["models"]
    names = {name for group in (roster["classes"], roster["ability_models"])
             for items in group.values() for name in items}
    require(names and names == models.keys(), "Actor roster differs from model set")
    unresolved = set()
    warnings = []
    for name, key in models.items():
        require(re.fullmatch("[0-9a-f]{16}", key), "Bad model identifier")
        folder = member(actors, key)
        model = read(folder / "model.json")
        prefix = f"actors/{key}/"
        receipt = read(folder / "seal.json")
        require(receipt[:2] == [actors.name, key], "Mismatched model receipt")
        add(prefix + "model.json", folder / "model.json", receipt[2])
        require(model["name"] == name and model["id"] == key and model["glb"] in model["hashes"],
                f"Bad model mapping {name}")
        for path, expected in model["hashes"].items():
            add(prefix + path, member(folder / "data", path), expected)
        unresolved.update(model["unresolved"])
        if model["warnings"] or model["unresolved"]:
            warnings.append(name)
    require((home / "current").read_text().strip() == tag, "Generation changed")
    return {"generation": tag, "source": source, "layers": manifest["layers"],
            "classes": sorted(roster["classes"]), "models": len(models),
            "map_inputs": len(staged), "map_warnings": recipe["warnings"],
            "flagged_models": sorted(warnings), "unresolved": sorted(unresolved),
            "hashes": hashes}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("home", type=Path)
    parser.add_argument("second", type=Path)
    parser.add_argument("out", type=Path)
    args = parser.parse_args()
    require(not args.home.samefile(args.second), "Choose two distinct data directories")
    require(not args.out.exists(), "Use a new report file")
    a, b = snapshot(args.home), snapshot(args.second)
    require(a["generation"] != b["generation"], "Same generation. Prepare another clean copy.")
    require(a["source"] == b["source"], "Installations differ")
    changed = sorted(k for k in a["hashes"].keys() | b["hashes"].keys()
                     if a["hashes"].get(k) != b["hashes"].get(k))
    result = {"first": a, "second": b, "differences": changed}
    with args.out.open("x", encoding="utf-8") as output:
        json.dump(result, output, indent=2, sort_keys=True)
    print(f'{len(a["hashes"])} files in first run, {len(b["hashes"])} in second, '
          f'{len(changed)} differences. {len(a["classes"])} classes, {a["models"]} models, '
          f'{len(a["flagged_models"])} flagged, {len(a["unresolved"])} unresolved names.')
    if changed:
        raise SystemExit("Differences found: " + ", ".join(changed[:5]))


if __name__ == "__main__":
    main()
