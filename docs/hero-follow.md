# Capture a hero's replay camera

Use these commands to follow the same hero across a finished replay. You can show the hero, hide the hero from the draw or capture both versions. ReplayLab saves review images without a HUD. It produces no annotations in this mode.

Use the Windows release executable, Python 3.11 or newer on PATH and a verified match in the local library. For rendering, close Deadlock and keep the matching Steam installation available. Put all output outside the game and repository. Use a fresh path for each run.

## Count the images first

Replace the example match and paths with your own. The first command reads the replay once. The second prints a count without loading the renderer.

```powershell
$lab = ".\target\release\replaylab.exe"
$work = "D:\ReplayLabReview"
$track = "$work\160831735.jsonl"
& $lab hero-track 160831735 $track
& $lab hero-batch $track --every 64 --visibility both
```

Keep a full-rate track if you want to try different intervals. To save space when collecting aim across many matches, use `hero-track ... --stride 64`. A sparse track only supports requests that fall on its grid.

* `--every 64` is the default. It samples once per replay second. Use `--every 1` for every eligible replay tick. A tick can span several display frames.
* `--offset 32 --every 64` samples halfway through each second. All heroes use the same grid, even after a gap.
* `--start` includes the given tick. `--stop` excludes it. `--heroes 52 15` selects two hero IDs. Omit the list to follow all eligible heroes.
* `--limit` caps the number of hero observations across the selection. Each observation requests two images with `--visibility both`. Counts include views the renderer may hold for inspection.
* The trace skips dead or absent heroes, pauses and incomplete observations. It requires the same identity for an eight-tick lead-in. See [the trace format](client-batch.md#trace-hero-positions-and-aim).

## Render a short sample

```powershell
$selection = @($track, "--start", "23685", "--stop", "23688", "--every", "1",
  "--heroes", "52", "--visibility", "both", "--width", "640")
& $lab hero-batch @selection --render --out "$work\pair"
& $lab hero-batch @selection --render --out "$work\pair" --resume
```

Use `visible` for ordinary spectator views, `hidden` to omit the followed character or `both` to check a pair. The default width is 1280. Use 640 for a smaller pilot. Both sizes use 16:9.

Inspect each output folder's PNGs beside its `review.json`. Check the warnings and missing resource names. A working camera can still show wall fades or spectator effects. Both versions follow the same pawn in the replay. Hiding affects the draw. It leaves movement, camera collision and the rest of the simulation intact. Projectiles, particles, shadows or equipment can have separate owners. Check their appearance before selecting frames.

Each worker checks the selected pawn, the replay clock, the camera and a repeat depth draw. In paired mode the two passes must agree on the camera and scene. Hiding must reveal at least one farther pixel and bring no depth pixel closer. A sequence uses separate workers for the two settings. A single pair starts hidden and restores the hero while the scene stays frozen. A change count alone does not establish a label. A failed view check splits a group for individual retries. A held observation records its reason without an image. The opening sequence may use a distant cinematic camera. ReplayLab holds those views if the camera is too far from the pawn. Invalid inputs and engine errors stop the run.

Restart with the same executable, track, recording, installation and options. Add `--resume` to reuse verified work. Each group holds up to eight views by default. Change `--chunk` to a number from 1 to 32 on a new run to trade restart cost against startup time. A gap larger than 128 ticks requires a new worker. Keep the two versions and every view of one match together in any later dataset split.

## Build a movement and camera map

```powershell
& $lab hero-heatmap $track --out "$work\aim"
& $lab hero-heatmap --captures "$work\pair" --out "$work\cameras"
```

Pass multiple track files, or a folder of JSON Lines files with one track per match. Historical versions work for movement and aim. Use `--client`, `--team` or `--hero` to narrow the sample. Keep the same tick interval across recordings for comparable maps.

With `--captures`, pass one or more batch directories. The command checks each saved result, skips held observations and counts each match, tick and pawn once. Conflicting views of the same observation stop the command. A partial batch describes only the saved observations.

Open `heatmap.svg` to inspect where heroes went and the directions they faced. Position always refers to the hero. A track measures recorded eye angles. A capture measures the spectator's view. Neither can prove exactly what appeared on the player's monitor.

Use `examples.json` for synthetic camera planning. Keep a sampled position and its angles together. A measured camera contains X, Y, Z, pitch, yaw, roll and field of view, in that order. Validate collisions and visibility in the new scene. Change `--samples` and `--seed` to choose another reproducible set.

In `distribution.json`, each match has equal total weight. Each `joint_weights` row holds the hero's three cell indices, the lower yaw and pitch bounds in degrees, and the weight. Cells span 512 world units. Bins span 30 degrees of yaw and 10 degrees of pitch. Positive pitch points down. Use the complete observations when a cell contains several directions.
