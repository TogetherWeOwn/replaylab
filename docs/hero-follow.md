# Capture a hero's replay camera

Use these commands to follow the same hero across a finished replay. You can show the hero, hide the hero from the draw or capture both versions. ReplayLab saves review images without a HUD. It produces no annotations in this mode.

Use the Windows release executable and a verified match in the local library. For rendering, close Deadlock and keep the matching Steam installation available. Put all output outside the game and repository. Use a fresh path for each run.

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

Each worker checks the selected pawn, the replay clock, the camera and a repeat depth draw. In paired mode the two passes must agree on the camera and scene. Hiding must reveal at least one farther pixel and bring no depth pixel closer. A sequence uses separate workers for the two settings. A single pair starts hidden and restores the hero while the scene stays frozen. A change count alone does not establish a label. ReplayLab checks the original player and camera for each repeated draw. The Rust heatmap reader accepts previously sealed review folders. Resume a capture with the version that created it. A failed view check splits a group for individual retries. A held observation records its reason without an image. The opening sequence may use a distant cinematic camera. ReplayLab holds those views if the camera is too far from the pawn. Invalid inputs and engine errors stop the run.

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

## Move a measured view to a practice replay

Use a camera map from `hero-heatmap --captures` and a [local practice recording](local-practice.md). The distribution from the aim map has no measured field of view or camera position. The planner refuses it. The practice recording and camera examples must use the installed client version.

```powershell
$practice = "$work\practice"
$map = "$work\cameras"
& $lab practice-cameras $practice $map "$work\ideas"
if ($LASTEXITCODE) { throw 'No plan' }
$plan = Get-Content "$work\ideas\plan.json" -Raw | ConvertFrom-Json
$plan.views | Select-Object -First 5 tick, players, pose, score
```

The planner samples practice every 16 ticks. It checks the replay tick and the hero's identity against the recorded server roster. The camera travels with the same hero. It rotates the horizontal offset by the change in aim and preserves the difference between the recorded aim and spectator angles. It keeps the height relative to the hero. An example must fit the practice camera's zero roll and 106.26° field of view within 0.05°.

Each suggestion has an opponent near the proposed view. The search uses nearby positions within 2,400 world units and 200 vertical units. It limits pitch changes to 18°. The other player must be 180 to 1,350 horizontal units away, within 40° horizontally and 24° vertically of the view center. These are selection heuristics. Walls, geometry fades and effects can still hide a player.

Lower scores favor similar locations, smaller rotations and a centered opponent. The list keeps one choice per one-second time bin. An empty list means no example met the criteria. Collect more camera views or try another practice match.

If the list has a first entry, render it in a fresh directory. Ranks start at 1. The command recomputes the plan, holds the clock and renders twice. Both draws must agree on camera placement, visibility, field of view and tick. Color can vary.

```powershell
& $lab practice-cameras $practice $map "$work\pick" --render 1
if ($LASTEXITCODE) { throw 'No verified pair' }
& $lab client-review "$work\pick\capture\view-000" "$work\inspection" --practice $practice
```

Open `capture/view-000/frame.png` beside `capture/view-001/frame.png`. Read `plan.json` for the practice tick, two entity numbers, requested pose and the original camera example. Use the existing [review process](client-dataset.md) to check visible targets. Neither planning nor rendering approves a label.
