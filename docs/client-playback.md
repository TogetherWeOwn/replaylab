# Capture an offline replay through the installed client

Use [client-batch](client-batch.md) for a set of measured views, a limited download or a restart after an interruption.

Use `replaylab.exe replay-frame` to review one spectator frame from a trusted local Deadlock match. The worker loads Valve's Windows client libraries and local demo player in its own process. It leaves `deadlock.exe` closed. It does not drive the desktop, send console commands, join a match or draw replacement actors.

For this path the only visual input from a study is the requested camera pose. The match, clocks and two entity identities in the study are checks. Valve supplies the scene, actual camera, animation and effects. The earlier [scene assembly experiment](native-replay.md) remains separate. It has different acceptance criteria. Its label export must never ingest these review images.

For measured depth and reviewed YOLO images from this client path, follow [Measure a client frame](client-dataset.md). The optional `--measure` flag records a complete color draw before any diagnostic omissions. Without the flag the capture has no instance evidence.

To create a new replay with Valve's local practice server and watch it without a downloaded match, follow [Record and watch a local bot match](local-practice.md).

## Before running

* Use 64-bit Windows, a D3D11 desktop and a running Steam client with access to Deadlock. Leave the game closed. Steam may show the client as active during playback.
* Keep the original game installation, local replay, camera study and output on the same machine. Use stock content with no custom addons. The study must contain matching `motion.json` (schema 12) and `views.json` files from the native camera planner. Use the zero-based index of a candidate in `views.json`.
* Finish any pending Steam update first. Both playback and recording check that Steam has completed the selected build. The worker samples Windows TCP and UDP tables for its own process before startup, after opening the replay, before and after each frame step, after drawing and after shutdown. If an endpoint appears, the worker leaves a stop marker in its private directory. The parent refuses to publish the frame even if process cleanup changes the exit code. These samples do not cover the separate Steam process or every instant between checks.
* Treat game files, studies and recordings as trusted input. An isolated child limits the impact of a failed call on the supervisor. The child can access files with your account's permissions. Valve supplies the libraries. ReplayLab maintains the version-specific calls into them.
* The example below uses an existing local camera study and an existing parent directory. Pick a fresh output name each time. Each worker copies the recording into temporary storage next to the output, then discards its temporary copy.

```powershell
cargo build --release --locked --bin replaylab
$game = 'C:\Program Files (x86)\Steam\steamapps\common\Deadlock\game'
$library = 'D:\GameStudio\ReplayLabData'
$study = Join-Path $library 'quality-v1\update-6956\plan39x497'
$demo = Join-Path $library 'library\160128497\160128497.dem'
$folder = Join-Path $library 'quality-v1\client-fidelity'
& .\target\release\replaylab.exe replay-frame --game $game --plan $study --demo $demo --view 463 --width 640 --output "$folder\review-463"
if ($LASTEXITCODE) { throw 'Stopped before publication' }
```

Widths of 640 and 1280 produce 16:9 images. These are native render sizes, separate from the square training inputs. No pixel corrections, drawn boxes or generated overlays are applied. A spectator effect, including an outline behind a wall, can still appear in the client output.

### Turn off spectator highlights

For an original public match on client 6961 (Steam 27669078), 6962 (Steam 27671643), or 6965 (Steam 27678042), add `--measure --no-spectator-glow` to the capture command. Omit `--rewrite`. The client turns off the player and trooper outlines for this worker only. Review any remaining color changes under [client dataset checks](client-dataset.md#check-for-spectator-highlights). The option leaves the installation and camera plan unchanged.

## Frame processing

The standalone host advances Valve's replay, simulation, scene and output events. At the end of each step it runs the registered script, body, physics, shadow, job and spawn callbacks in the order the client supplies, followed by the render service. It omits the general peer startup, coordinator and controller callbacks. An unrecognized frame listener or a changed table stops playback. A full desktop client can run additional systems.

## Inspect one offline frame

Add `--record-playback` to a single original `replay-frame` invocation. Use the same build, recording, view, display flags, resolution and measurement settings on every repeat. Supply a new output directory each time. This option rejects rewritten recordings, shared views and practice captures.

The worker writes `playback.json` beside `frame.json`. The latter identifies the recording, camera, loaded modules and PNG. The history identifies the launch, executable and frame receipt by their original values or SHA-256 digests. The saved pixel digest identifies the first color sample. A depth run can continue for many draws after that sample.

Steps start at zero after the seek and end after the last presentation. Each contains the relative demo tick, engine tick, client clock in ticks, last effect interval in seconds, action, draw status and elapsed microseconds since capture began. The interval field records seconds per demo tick. The wall time includes checks and readback. It excludes process startup and the seek.

* `tick` simulates a demo tick without requesting a separate effect clock advance.
* `replay` also advances the replay frame clock.
* `pause` sends a zero interval to that clock.
* `held` presents without a new simulation. A previous effect interval can remain visible during a hold.

Compare the first differing step in runs that entered playback the same way. Keep color arrival, the first measured image and later visibility passes separate. These observations cannot establish which effect drew a pixel. A valid history establishes consistency with the requested capture. Comparing it with original replay playback is a separate check.

## After a Steam update

Before starting the client, ReplayLab checks the installed libraries against `profile.json` and `client_modules.json`. The second file selects one layout from the hashes of the client, server and two Panorama DLLs. It covers 6957, 6959, 6960, 6961 and 6962. The observer pawn changed its method order in 6960, so ReplayLab checks its type before requesting the spectator view. For 6961 and 6962 the same catalog entry also records the Steam build and client version that support extended visibility checks. A partial update or an older library pair under a newer Steam build fails before playback. Rebuild the Rust reviewer after updating the catalog. Completed captures still require matching saved definitions and a catalog that recognized the original libraries.

An update that keeps those binaries and changes game content can reuse the same layout. Recheck the map, model and replay data separately. When extending the catalog, keep its previous SHA-256 in `archived_profiles` only for layouts it already described. The exporter uses that history to verify previously measured frames. It cannot authorize a different library combination.

A new combination stops before startup. Check every changed interface and data layout against the installed files before adding a complete profile. Never substitute addresses from the nearest build. Verify a downloaded replay and a fresh practice recording on the updated installation.

`loaded_modules` lists the profiled libraries the worker found in its process. ReplayLab checks their installed paths and file hashes, then checks the four variable hashes against the current installation again before publishing. The list excludes system and graphics driver libraries. It cannot prove every game feature ran or every asset contributed pixels.

## What to check

Open `frame.png` together with `frame.json`. Both appear in the new output directory only after a successful worker exit and a separate check by the supervisor.

1. `source` identifies the requested demo, match, camera, recorded tick, client and actor pair. `index` records the engine's seek points, ability count and map groups. The worker compares the engine's keyframe offsets with the file.
2. The worker activates the game loop, opens the local DEMO channel and seeks eight ticks before the request. It advances the client, lets the spectator initialize, requests free camera and draws the last three frames. In ordinary review mode it discards the first two draws. Measurement mode holds the requested tick for additional draws. It checks the device, surface, clip range and camera before drawing. The renderer must identify itself as Citadel.
3. `frame.camera` is the actual camera, including field of view. The rendering session must report the same seven numbers. The client can quantize a requested position or wrap an angle. A capture requires free-camera mode, no followed entity, an inactive director and four matching engine clocks.
4. `frame.entities` counts current network members. It cannot establish visibility. `subjects` records the identity, recorded origin and displayed scene origin for two requested actors. Interpolation can separate those origins. Neither origin is a visible box. A valid frame can contain additional actors.
5. The client produces the image on a hidden swap chain. ReplayLab reads that buffer through the engine and encodes a lossless PNG. `rgba_sha256` hashes the decoded RGBA bytes and `png_sha256` hashes the encoded file. Compare both when transferring a picture. Matching camera and actor state does not guarantee byte-identical shading or particles on a repeat run.
6. Read `warnings` and `missing_resources` even after a successful run. A startup warning does not identify which assets contribute pixels to this camera. The worker leaves substitution and fallback choices to the installed client. `review_only` and `labels_produced: false` apply even if the warnings list is empty.

If graphics initialization, submission or readback fails, stop and check the graphics device before another attempt. The worker has no automatic GPU retry. During early development two experiments lost their device. The playback worker requests D3D11 multithread protection, uses the engine's frame boundaries and waits for the engine before readback.

## Test a locally rewritten file

This optional example rewrites the packet envelopes of a recording and verifies the result. It preserves the entire recorded sequence of messages, snapshots and other commands. It exercises the replay input format without creating a new match. Use the same camera study for both files.

```powershell
$copy = Join-Path $folder 'repacked.dem'
$receipt = Join-Path $folder 'repacked.json'
if ((Test-Path $copy) -or (Test-Path $receipt)) { throw 'Choose fresh output names' }
$report = cargo run --quiet --locked --example replay_roundtrip -- --source $demo --output $copy
if ($LASTEXITCODE) { throw 'Rewrite failed' }
$check = cargo run --quiet --locked --example replay_roundtrip -- --source $demo --output $copy --verify-only
if ($LASTEXITCODE -or ($check -cne $report)) { throw 'Reverification failed' }
[IO.File]::WriteAllText($receipt, $report, [Text.UTF8Encoding]::new($false))
& .\target\release\replaylab.exe replay-frame --game $game --plan $study --demo $copy --rewrite $receipt --view 463 --output "$folder\review-copy-463"
if ($LASTEXITCODE) { throw 'Playback failed' }
```

The example decodes compressed sign-on and packet records and rewrites them without compression. It moves the two file offsets and verifies the entire normalized command stream against the source before publishing the new file. The player independently checks the supplied receipt's hashes, packet payload digest, counts and snapshot offsets. The receipt is trusted local provenance. Use `--verify-only` against the original to establish that the copy is equivalent.

## Repeat the file checks

```powershell
cargo test --locked --example replay_roundtrip
cargo test --release --locked --bin replaylab
```

The tests cover malformed commands, stale files, camera and clock mismatches, output collisions, label status and PNG row order. They do not load game libraries. Recheck a real recorded view on the supported Windows build before trusting new engine bindings. Never package game binaries, extracted assets, crash dumps, replays or review frames with the source.
