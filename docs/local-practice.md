# Record and watch a local bot match

Create a new replay with the installed Deadlock server, then render a spectator view through the installed client. This path needs no downloaded match, camera study, in-game command or custom model. The replay is the only scene input. The two processes also read the installed game files. A separate audit checks the client against the server.

This is a Windows research command. The default render produces a review image. Add `--measure` to save the depth evidence required for [paired training images](client-dataset.md). Keep the results private. The original replay header can contain a Steam display name and local path.

## Record

Build `replaylab.exe` with `cargo build --release --locked --bin replaylab`. The native commands find the active Steam installation automatically. An optional `--game` must point to the same installation.

Use the [client prerequisites](client-playback.md#before-running). Check that Steam has finished any update and the game is closed. Run from the repository root with an empty destination name on a local disk. Leave the staging directory and installation alone while the worker runs.

```powershell
$game = 'C:\Program Files (x86)\Steam\steamapps\common\Deadlock\game'
$match = Join-Path $env:LOCALAPPDATA 'replaylab-practice'
& .\target\release\replaylab.exe practice record --game $game --seconds 24 --output $match
if ($LASTEXITCODE) { throw 'Could not verify local practice' }
& .\target\release\replaylab.exe practice inspect --match $match
```

Valve's practice server starts Midtown and assigns the twelve bots. The server runs rules, map loading, navigation, bot decisions and hero selection. ReplayLab advances the server tick events and calls the server job scheduler. It creates a private observer and asks the built-in recorder to capture full frames at 64 Hz. The duration is simulated time. Use 8 to 300 whole seconds. The default is 24. Repeating the command in another folder can produce different heroes and decisions.

Longer recordings can include neutral camps. In two build 6961 practice matches, the first observed camp appeared just after two minutes. Neither recording showed a confirmed fight with those units. Keep idle and combat examples separate. Use the combat evidence from a verified match when you need an attack animation.

ReplayLab checks the two installed practice profiles, applies their registered integer settings in memory and verifies local-only mode. Two keys in the installed text, `citadel_pre_match_wait` and `citadel_bot_attack_enemies`, have no registered setting in the verified build. The recorder reports both. It changes four capture settings in the worker to request an immediate recording with all actors, 64 snapshots a second and no delta frames. It leaves matchmaking, public TV, broadcasting and replay upload disabled.

The worker still uses a signed-in local Steam client to verify game access. Steam may indicate activity. The worker samples the Windows IPv4 and IPv6 TCP and UDP tables for its own process. An observed endpoint stops the worker and prevents publication. These samples cannot establish that no network traffic ever occurred or describe traffic from Steam itself.

On success the supervisor verifies and publishes three files together.

* `practice.dem` is the unmodified output from Valve's recorder. ReplayLab checks its header, packet sequence, sign-on, seek points, duration and trailer.
* `audit.json` holds the server clock and twelve player observations at every tick from the fourth second. It includes full serials, teams, hero IDs, model availability, health status and positions.
* `match.json` records the build, source files, libraries found in the recording process, recording options, endpoint check count, hashes and timing. Hashes detect changed inputs. They cannot establish who created an untrusted recording.

Keep the three files together. The loader checks the game build, the map and package hashes, the profile files and the loaded libraries. Receipts from before the library check lack that evidence. Preserve the old match for inspection and record a new one for this workflow. A different supported build still needs a fresh match.

## Render

On Steam build 27678042, the local client loads `dl_midtown` followed by six `maps/dl_midtown` groups. Earlier supported practice builds load only `dl_midtown`. Capture and export check this order. Public recordings still require `start` first.

```powershell
$view = Join-Path $env:LOCALAPPDATA 'replaylab-practice-view'
& .\target\release\replaylab.exe practice render --game $game --match $match --tick 1472 --output $view
```

Choose a tick from 264 through one before the last packet. The console also prints an example tick after recording. The default camera looks across a pair of living players. It can land behind a wall or clip a player. To set a specific view use `--players A B` with two entity numbers from the audit and `--camera X Y Z PITCH YAW` with world coordinates and degrees. The options can be used separately. Widths 640 and 1280 give 16:9 review images.

The client opens a private byte-identical copy through the [same playback path](client-playback.md) as the downloaded recordings. It checks all twelve server observations eight ticks before the requested frame. The comparison uses the entity slot, ten transmitted serial bits, hero, team and position. The chosen pair must retain their full server identity across the sampled endpoints. The audit never places an actor. Rendering uses the positions and poses computed by the client as it advances. A moving actor's displayed position can differ from its current server position. The report lists each tick in the lead-in and target with an exact position match. Stationary players may match more than once. Interpolated positions may have no exact match.

The suggested example tick falls a quarter second past the last whole second before the end. In the two longer recordings, troopers first appeared in the lead-in to that whole second. Their models had loaded but the client was still preparing them for drawing. If you see `Unsettled drawable actor`, try a new capture 16 ticks later if the recording has room. An explicit `--tick` always selects the requested moment.

`frame.png` contains the client output. `frame.json` includes the server comparison tick, camera, entity digest, four clocks, two subject positions, warnings and file hashes. A matching position does not guarantee visibility. Spectator outlines can show a hidden player. For [label review](client-dataset.md), inspect the measured image at both training sizes. Reject frames with visible wall silhouettes or unexplained objects. Never use a failed or blank capture as an empty example.

## Turn off spectator glow for a measured practice view

The replay viewer can show a player through a solid wall. On practice build 6961 (Steam 27669078), 6962 (Steam 27671643), or 6965 (Steam 27678042), add `--no-spectator-glow` to a measured render to turn off player and trooper glow in the replay client. The default keeps the viewer's settings. The switch also works with `--tick` and `--also-view`.

```powershell
$out = Join-Path $env:LOCALAPPDATA 'practice-without-glow'
& .\target\release\replaylab.exe practice render --game $game --match $match --pick 1 --width 1280 --measure --no-spectator-glow --output $out
if ($LASTEXITCODE) { throw 'No verified measurement' }
& .\target\release\replaylab.exe client-review $out "$out-review" --practice $match
if ($LASTEXITCODE) { throw 'No review candidate' }
```

The worker sets the two switches after the replay loads because loading a map can reset them. It checks both before and after each sampled draw, then restores the settings it changed when it leaves the replay. If either switch fails, the worker withholds the capture. The game files and source recording stay unchanged. Review [color effects and visibility](client-dataset.md#check-for-spectator-highlights) as usual.

## Measure several cameras at one tick

Add `--also-view A B X Y Z PITCH YAW` once for each extra camera. Use `--measure`. All views share the same practice recording, tick, and image size. Read the player entity numbers from your audit. Replace the sample positions and angles with values for your recording.

```powershell
$batch = Join-Path $env:LOCALAPPDATA 'practice-angles'
& .\target\release\replaylab.exe practice render --game $game --match $match --tick 1450 --width 1280 --measure --output $batch `
    --players 2837 2843 --camera -6911 2168 426 15 13 `
    --also-view 2837 2843 -6340 2210 400 16 153 `
    --also-view 2837 2843 -6911 2168 426 15 13
if ($LASTEXITCODE) { throw 'No verified batch' }
```

The example returns to the first camera to check repeatability. ReplayLab advances the recording once and keeps the clock fixed during camera changes. Each later view starts drawing after the eight setup steps. The primary measurement follows 32 draws at the target tick by default. With `--no-spectator-glow`, it follows 64 draws. In a practice scene on build 27678042, 1,390 background pixels still changed after the first 32 draws. They matched the last control at 64. The four checks around startup and shutdown apply to every view. Each view also has its own offline checks, including the identity check at a camera change.

Open `view-000`, `view-001`, and `view-002` under the output folder. Each has a separate frame and depth evidence. ReplayLab publishes the folder only after all views pass. A repeated pose must reproduce the complete visibility file, including the actor list and depth hashes. Lighting may vary. A single view without `--also-view` keeps the original folder layout.

Run [client-review](client-dataset.md) on each distinct view. Leave the repeat out of training. A successful capture can still fail review for a conflicting pixel or a spectator outline.

## Let ReplayLab choose a moment and camera

Use `--pick 1` in place of `--tick` for the first suggestion. Use a new folder for each rank. You can try another rank if an object blocks the camera or the client rejects the capture.

```powershell
$rank = 2
$out = Join-Path $env:LOCALAPPDATA "practice-pick-$rank"
& .\target\release\replaylab.exe practice render --game $game --match $match --pick $rank --width 1280 --measure --output $out
if ($LASTEXITCODE) { throw 'No verified capture' }
& .\target\release\replaylab.exe client-review $out "$out-review" --practice $match
if ($LASTEXITCODE) { throw 'No review candidate' }
```

ReplayLab samples the recorded player positions four times per second. It looks for two living players near the same height and prefers opponents, new heroes and different seconds. It tries camera positions above places those players recently crossed. If neither trail gives enough separation, it tries a side view. Each suggestion uses a distinct tick. The ranking is deterministic for the same recording and selector version.

The audit records player positions. A pillar can still hide a player, and other actors can enter the frame. Review the [two training sizes](client-dataset.md#decide-at-training-size) before selecting any image. A failed view never counts as a negative example. The rank starts at one and must exist in the recording. Keep `--players`, `--camera` and `--also-view` for manual renders with `--tick`.

### Try the other side of a suggested view

Use `--side reverse` with `--pick` to look back across the same pair at the same tick. The camera moves to the opposite side of the midpoint between their lead-in positions. It keeps its height and turns 180 degrees. A reverse view can land inside scenery. Use `--tilt -12` to look 12 degrees higher, or a positive value to look down. The final pitch must stay between −89 and 89 degrees.

```powershell
$other = Join-Path $env:LOCALAPPDATA "practice-reverse-$rank"
& .\target\release\replaylab.exe practice render --game $game --match $match --pick $rank --side reverse --tilt -12 --width 1280 --measure --output $other
if ($LASTEXITCODE) { throw 'No verified reverse view' }
```

To try both sides in one playback, use `--side both --measure`. Any tilt applies to both. The suggested view goes in `view-000` and the reverse in `view-001`. Both must pass the capture checks before either is published. Review each separately and keep the original recording in one dataset split.

```powershell
$pair = Join-Path $env:LOCALAPPDATA "practice-pair-$rank"
& .\target\release\replaylab.exe practice render --game $game --match $match --pick $rank --side both --measure --width 1280 --output $pair
if ($LASTEXITCODE) { throw 'No verified pair' }
foreach ($view in 'view-000', 'view-001') {
    $frame = Join-Path $pair $view
    & .\target\release\replaylab.exe client-review $frame "$frame-review" --practice $match
    if ($LASTEXITCODE) { throw "No review candidate for $view" }
}
```
