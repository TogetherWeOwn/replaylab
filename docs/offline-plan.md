# Plan a recording without opening Deadlock

ReplayLab can prepare a verified recording, calculate poses and choose free cameras in one command. The recording must match the game files. A plan describes potential views. It does not contain pictures or labels.

```powershell
$lab = 'D:\GameStudio\replaylab\target\release\replaylab.exe'
$env:REPLAYLAB_HOME = 'D:\GameStudio\ReplayLabData'
$plan = Join-Path $env:REPLAYLAB_HOME 'study-159887428'
& $lab offline-plan 159887428 $plan
if ($LASTEXITCODE) { throw 'Planning failed' }
(Get-Content "$plan\queue.json" -Raw | ConvertFrom-Json).rows |
    Select-Object tick, engine, study_view, position, angles
```

Choose a new output directory. Replace the example match ID with one in the verified library for the installed client. Use `import-replay` to validate a local recording first. The fetcher rejects a known client mismatch before the full indexing pass. Use `--encounters neutrals` (the default), `troopers`, `summons` or `all`. To inspect damage directly, use `combat MATCH OUT.json` with the same optional `--prepared` argument. A direct hero bullet hit on a summon supplies its own time. It does not imply a counterattack. Neutrals and lane troopers require a matching return hit. Recording identity and the final parsed client are still checked.

## Split a large study

Use `--study-part 1/4` to verify one part of a recording first. Keep the same match, installation and encounter settings for each part. Choose a new directory each time.

```powershell
& $lab offline-plan 160651608 "${plan}-part1" --encounters all --study-part 1/4
& $lab offline-plan 160651608 "${plan}-part2" --encounters all --study-part 2/4
```

ReplayLab scans the match and groups all supported camera angles by tick. Part 1 of 4 takes the first, fifth and ninth distinct ticks and keeps going in that order. Part 2 takes the second, sixth and tenth. Parts 3 and 4 cover the rest. The selected views retain all actors and pass the same pose and visibility checks as a full study. A part without a candidate tick stops before publication. Omit the option for a full study.

`study.json` records the part as `N/M`. Both values must be positive decimal integers without leading zeros. M ranges from 2 to 65535. N cannot exceed M. Match and exchange counts describe the full scan. Camera counts, view numbers, pose checks and the queue belong to this directory. The queue applies its spacing and zone limits within each part. Combining the short queues can give different choices from a single full study.

## What changes on a game update

The live command checks the installation, extractor, recording and local cache. If a derived map file is missing, ReplayLab can rebuild it from verified map inputs for the same source. A new Steam build also qualifies for reuse when the map, extractor, shader indexes, search paths and compiled Midtown dependencies still match. ReplayLab compares the package priority, name, size, CRC, dependencies, shadowed names and unresolved names. It decodes the retained scene textures and verifies the hashes of all copied scene inputs. It re-extracts the three gameplay definition files for the new build. If the check fails, the extractor runs on the whole map again. Actor and NPC definition checks run when the map is reusable too. A successful generation is published only after the consistency checks pass. The command stops if Steam has a patch pending. Let Steam finish and rerun it. Verified earlier generations stay available for analysis. An incompatible recording never becomes current by being reindexed.

Run `prepare` to repair inputs without planning, `content --verify` to read every package payload, or `world NEW_FILE.json` to verify the Midtown resources in mount order. Compiled dependencies can contain obsolete, optional or dynamically resolved names. A list of names alone cannot prove how a frame looks.

A verified earlier generation can be studied with `offline-plan MATCH NEW_DIRECTORY --prepared build-BUILD-GENERATION`. This reads its sealed inventory and does not repair it. A sealed study cannot render against an unrelated installation. The installed renderer needs a live study that verifies the current VPK contents.

## Inspect the results

* `study.json` identifies the match, game files and hashes of the five inputs below.
* `exchanges.json` and `views.json` identify combat episodes and camera candidates.
* `plan.json` and `motion.json` link each angle to its replay and engine clock, actor serials, joint transforms and checks for repeated or stationary poses. If a selected actor uses an unsupported animation encoding, the plan holds the entire tick and records the identity under `unsupported_poses`. A later usable pose for that same actor can still qualify.
* `world.json` resolves compiled dependencies in priority order, reports missing and shadowed names, and hashes the mounted payloads for a live study.
* `queue.json` selects up to one view per zone by default. Change the budget with `--per-zone 1` through `--per-zone 32`. The selection uses the studied tick, no delayed pause, and a minimum interval of 128 ticks.
* `visibility.json` explains incomplete measurements and compares alternative cameras at the same replay instant. An empty set of surviving ray samples is insufficient evidence for a negative example.

New live plans use the full HUD-free surface. Four of the thirteen zones target the physical left, right, top and bottom edges. Each needs a visible sample on the last row or column of its four-pixel sampling grid and a projected triangle that extends beyond the edge. Prior studies and plans made with `--prepared` keep the calibrated inset, so their camera requests can still be checked. The viewport in the study records which rectangle was measured. The original `inset_rect` and `inset_xyxy_in_source` fields in a projection refer to that rectangle.

The native camera must clear the near plane. A conservative sphere around the eye must avoid opaque map triangles, including their edges. Sightlines to two subjects alone cannot catch a camera slicing through the ground.

For each zone, the first pass through a new plan favors distinct subjects that are easier to label at 320. ReplayLab assigns scarce zones first and rotates target classes. It first favors views where the two main subjects are separated. It estimates how much of each sampled box would remain after moving every edge inward by one pixel at training size. It ranks the view by the smallest surviving fraction across all visible subjects, including bystanders, then by the smaller fraction for the fighting pair. Views with fewer additional actors break ties. Later passes keep the ordinary ranking to retain occlusions and small targets. These sampled boxes only affect selection. [Native rendering](native-replay.md) measures the full HUD-free surface again using individual pixels. The original [screenshot dataset checks](paired-dataset.md) remain available for existing captures.

For independent verification use an empty ReplayLab home and run `prepare --force` there. Run `python -I compare_assets.py FIRST_HOME CLEAN_HOME REPORT.json` in the source checkout. The comparison reopens both generations and checks each referenced input, derived artifact, model, inventory file and definition against its receipt. A missing file, a changed seal, the same generation twice, or different builds cannot yield a passing comparison. Keep the two homes separate. On machines with limited memory run the two preparations one after the other.
