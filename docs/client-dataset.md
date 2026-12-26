# Measure a client frame and export both training sizes

Use one unmodified draw from the installed client as the image. Let the client demonstrate which actor supplied each visible depth sample. Inspect the two training views before selecting the frame. The export covers the supported heroes and small NPCs. It does not certify training quality or authorize a larger run.

For several cameras from public recordings, use a [resumable client batch](client-batch.md). Each review folder uses the format below.

## Capture one frame

Build the Windows command from this revision. Use the same game, match and prerequisites as [local practice](local-practice.md). The example assumes a newly recorded 24-second match and the default ReplayLab data directory. Each destination must be new.

```powershell
cargo build --locked --release --bin replaylab
if ($LASTEXITCODE) { throw 'Build failed' }
$lab = Resolve-Path .\target\release\replaylab.exe
$base = Join-Path $env:LOCALAPPDATA 'replaylab-example'
New-Item -ItemType Directory -Path $base -ErrorAction Stop | Out-Null
python -I -B .\native_replay\practice.py render --game $game --match $match --tick 1472 --width 1280 --measure --output "$base\capture"
if ($LASTEXITCODE) { throw 'No verified measurement' }
$result = & $lab client-review "$base\capture" "$base\review" --practice $match
if ($LASTEXITCODE) { throw 'No candidate for this view' }
$result | Set-Content -Encoding utf8 "$base\review-result.json"
$result
```

For an existing, same-build recorded game, use [play.py](client-playback.md) with `--measure` and the original demo in the ReplayLab library. Omit `--practice` from `client-review`. A rewritten demo remains a compatibility test. The exporter requires the original. The client library also needs a verified render-component layout. A release can support ordinary viewing before that layout is known.

Use `fetch --count 1 --max-lookups 4 --npcs` to look for one compatible public recording. Follow [Plan a recording](offline-plan.md) with its match ID. Take the `study_view` number from a queue row as the value for `--view`. Use a new capture and review folder for every attempt. The queue is a starting point. When two targets overlap, try another entry at the same tick in `views.json`.

The client loads only `dl_midtown` for local practice. Public recordings start with `start` and `dl_midtown`, followed by zero or more `maps/dl_midtown` entries. The loader, capture verifier and dataset reader check these separately. A Familiar Helper has a distinct client class spelling. ReplayLab checks its label and includes its rendered pixels in visibility measurements. It remains outside the training classes.

ReplayLab reads the actual camera, actor identities, models and positions. The saved color image comes from a complete frame before any visibility changes. The observer remains a free camera. ReplayLab saves no visual markers and never assigns an actor a pose, material or effect.

## How visibility works

The worker holds the simulation at the requested tick. After the eight-tick lead-in it completes 32 more draws for ordinary practice. It waits 64 draws for practice with spectator glow disabled and for original public matches on clients 6961, 6962 and 6965. On a late public view, 96 background pixels still moved after 32 draws. They repeated exactly at 64. Every sample stays eight presentations apart to preserve the observed depth sampling phase. The reader checks the schedule and offline checks for each measurement version. Each draw must retain the camera, cast, identities, positions and clocks.

Versions 7 and 8 record the longer public schedule starting at step 72. A resting Drain Creature may still be alive when the client disables its render component. The worker accepts this case only for the two known models on team 4, more than 2,048 units behind the camera plane. It retains the creature's identity and model without assigning any pixels. Review and export check the actual camera and read the original recording from eight ticks before the shot through the shot itself. Position, model, scale, health, animation state and the recorded resting flags must agree throughout. An unrecognized disabled actor without a suppression flag still stops the capture.

The primary draw supplies the 24-bit depth buffer. The client then omits player and NPC render components in diagnostic draws, restoring each group after submission. A repeated all-present draw must restore the original depth. A repeated all-omitted draw must also restore its own depth. ReplayLab assigns a temporary one-based index to each drawable actor. For each bit it omits one group of actors and then the complement. This takes 20 depth samples including controls for 130 actors.

A pixel may move farther away when the visible actor disappears. It must change for exactly one group per bit and stay unchanged everywhere outside the all-omitted difference. A nearer surface, missing owner, conflicting bit, changed control, unrecognized visible model or incomplete measurement rejects the entire frame. The diagnostic draws contribute no training colors. Stencil bits and spectator highlights never count as a visible body.

`visibility.json` lists actors and omissions. `depth\0.z` holds compressed little-endian D24S8 words. Each later file contains the compressed bytewise XOR with the first sample. Playback and review check the file and unpacked data hashes. The Rust reader derives ownership from the low 24 bits. Boxes use the outermost owned pixels with exclusive right and bottom edges. A shadow, effect, translucent layer or an actor without a depth-writing component may be visible in color alone. A complete depth partition cannot guarantee the entire visible scene has labels.

Review and export compare every player and NPC with the original recording at the capture tick, including actors outside the frame. The entity number, serial, class, team and hero or NPC ID must agree. A missing actor, a different ID or a mismatched replay clock stops the check. The client still supplies the visible positions and pixels.

Keep the complete practice folder. ReplayLab reads `practice.dem` to check the actors, `match.json` to verify the build and `audit.json` to check the positions of all 12 players. This catches a ranged trooper mislabeled as a medic even when the 12 players match. A public match uses the original recording in the library. Re-exporting an older selection repeats these checks.

## Check for spectator highlights

The client can draw a colored silhouette over a crate without changing the crate's depth. In one practice shot the trooper behind the crate owned zero visible depth pixels. A second shot had a partly hidden hero with 857 visible pixels. Checking only actors without depth would miss the second case.

Versions 3 through 9 compare the existing diagnostic draws in color as well as depth. At a pixel with unchanged depth, ReplayLab picks the RGB channel that brightened most when the actors returned. It looks for a single actor whose presence raises that channel by at least 12 levels across both controls and every complementary pair. Darkening alone often comes from a shadow.

At 1280 wide the check ignores samples within three pixels of a depth change. Each patch must cover at least 16 native pixels connected by shared edges, the area of one pixel at 320. At 640 wide the margin is one pixel and the minimum area is four. These are screening thresholds. A faint or dark-only outline may escape them, and a bright effect can cause a hold.

The worker records the results in `visibility.json`. In versions 4 through 9 each `color_patches` entry gives one entity's total qualifying pixels and the rectangle enclosing all its qualifying patches. The right and bottom edges are exclusive. Versions 1 through 5 use only depth for the training boxes.

For an original public match on client 6961 (Steam 27669078), 6962 (Steam 27671643), or 6965 (Steam 27678042), pass `--measure --no-spectator-glow` to `play.py` to disable the replay viewer's player and trooper highlights. Choose a new output directory. This uses version 8. Omitting the switch keeps the viewer's settings and produces version 7 on the same build. Rewritten recordings cannot use this option.

The worker checks both client switches before and after each measurement and restores their prior values. In versions 8 and 9, `display` must contain exactly `citadel_player_glow_disabled` and `citadel_trooper_glow_disabled`, both true. [Measured practice without spectator glow](local-practice.md#turn-off-spectator-glow-for-a-measured-practice-view) uses version 9. It requires the longer schedule and a local recording. Older practice captures keep version 5 or version 6 with Specimen glass. Other effects can still cover a target. All modes require the same color checks and visual inspection.

* `held_color_only` means an actor has no training box or some part of its patch falls outside its own box. Version 3 kept only the largest patch per actor, so any flag from that version also holds the frame. `client-pairs` refuses it even with a confirmation. Try another angle or measure again with the current worker.
* `review_color_effects` means every patch fits inside its own actor's box. Inspect all the flagged areas in the original and at both training sizes. Keep the shot only if each effect belongs on the visible actor, such as the flame on Infernus's head. A box can also contain a piece of wall. Reject a silhouette there. If all effects pass inspection, add `"confirmed_effects": [2825]` to the decision row, replacing the example with the exact entity numbers in `study.color_patches` order. Any missing, extra or reordered number blocks export.
* `awaiting_visual_review` still requires inspection. An empty array means the check ran and found no qualifying patch. Older versions 1 and 2 have no array. They remain readable and require the original visual checks.

## Check transparent Specimen glass

On clients 6961, 6962, and 6965, a Neutral Specimen can have a bright glass rim above the body that writes depth. A capture with a qualifying patch on that exact model uses version 6 or the extended public schedule in versions 7 and 8. Keep each `glass-<entity>.rgba` beside `visibility.json`. It contains the original color rectangle in draw order, padded on all sides by one pixel at training size 320 and clipped to the native frame. The first rectangle comes from the unmarked image.

ReplayLab records this extra evidence for the weak and normal Specimens. Earlier captures can contain only the weak variant's samples. If a normal sample appears, the review requires samples for every qualifying weak and normal Specimen in the original order.

Review and export check the sample hashes, original pixels and actor identity. The measured color must reproduce the original patch count and bounds. Each region must touch the Specimen's own depth pixels and avoid other actors. A rim can extend the box when the color overlaps the upper body. If the color breaks into several regions, exactly one can extend the box. All other regions must sit inside the original depth box. Only measured pixels join the mask. The training photo stays unchanged.

Inspect `study.glass` for the opaque box and added pixel count. Check that the new box includes the rim and excludes nearby lights, shadows and spectator effects. Use the same `confirmed_effects` rule for every flagged actor, including the Specimen. A different actor's unresolved effect still holds the whole frame. An older withheld review needs a new measurement.

## Decide at training size

Inspect `review\frame.320.png` and `review\frame.640.png`. Compare both against `frame.png` and the actor list in `client.json`. `ids.png` is a 16-bit instance mask. The source image and both resized views must remain unchanged.

* Keep only clear, HUD-free spectator images with all visible targets accounted for. Vary position across the whole screen. Edge crops are useful when the subject remains identifiable.
* Include ordinary heroes and approved damageable small NPCs. Objective and carrier exclusions are recorded separately. A target smaller than one pixel in either dimension at 320 rejects the view.
* Check for visible transformations, through-wall outlines, missing targets and particle occlusion. Reject ambiguous frames. Invisible gameplay state alone cannot settle a visual label. For ordinary Ivy include `ordinary_ivy` on the decision row with each exact `[entity, serial]` pair in `study.ivy`. Leave Stone Form frames out.
* The practice audit requires the twelve displayed hero origins to match one common server tick in the lead-in or requested tick. The visible bounds always come from the client draw. Some otherwise correct views with interpolation may be withheld.
* Leave empty, failed, unmeasured and unreviewed views out. Keep all views of a replay in a single split.

## Export reviewed frames

After inspection, use the SHA-256 printed by `client-review` for the specific candidate. The example creates the decision file for one approved image. Use the same path relative to the decision file when combining rows. The digest binds the reviewed selection to its measurements.

```powershell
$reviewHash = (Get-FileHash "$base\review\client.json" -Algorithm SHA256).Hash.ToLowerInvariant()
$decision = @{
    schema = 1
    reviewed_sizes = @(320, 640)
    frames = @(@{review = 'review/client.json'; sha256 = $reviewHash; split = 'train'})
}
$plan = Join-Path $base 'selection.json'
if (Test-Path $plan) { throw 'Use a new selection path' }
[IO.File]::WriteAllText($plan, ($decision | ConvertTo-Json -Depth 6), [Text.UTF8Encoding]::new($false))
& $lab client-pairs $plan "$base\paired" --preview
if ($LASTEXITCODE) { throw 'No dataset published' }
```

Each side contains unmarked `images`, YOLO `labels` and a pinned `classes.json`. Only `previews` has boxes and captions. The audit rows use `client_mask`. They remain distinct from game window receipts and the earlier scene assembly studies. `paired.json` records the game, selection, counts and sizes. Its `visibility_by_input` maps each original PNG hash to its measurement version. The report lists a single `visibility_schema` when all selected frames share one version. A mix reports `null` there. The client path creates no negative examples. Keep the two resolutions separate. Never count them as two independent observations.

Keep one view of a stationary camp. A selection cannot reuse the same native camera, image dimensions and exact visible pixels for each class and team. This also applies across recordings and across train and validation. Changing the lighting or an actor's entity number does not create a new example. Check separate exports and near duplicates yourself. A camera shift or a change to a single target pixel can make two views pass this check.

## Preserve class numbers

A new data directory starts with the 63 target keys in `src/target_order_v1.json`. The list pins the order of the original training set. New targets append after that list. A client export refuses a conflicting or retired key. Keep a custom order with its existing dataset. To start a separate collection set `REPLAYLAB_HOME` to a new directory. Compare the full `classes.json` files before combining datasets.

## Recheck a measured frame after a Steam update

New captures require a complete supported installation. Only the original client draws the map. A separate map cache can still belong to an older build.

By default, `client-review` and `client-pairs` check the installed game. The JSON result includes `saved_labels`, the SHA-256 of a small manifest under `label-sets` in the ReplayLab home. Keep this value with your capture. The folder contains the original hero and NPC definitions and the localized hero names. Each manifest records the build, client, package hashes and the hash of each definition. Repeated runs reuse an identical set.

The first example saves this value in `review-result.json`. After a Steam update, use that result for the matching capture and selection. Its `sha256` identifies the individual review, while `saved_labels` identifies the definitions shared by the batch.

```powershell
$id = (Get-Content -Raw "$base\review-result.json" | ConvertFrom-Json).saved_labels
& $lab client-review "$base\capture" "$base\recheck" --practice $match --saved-labels $id
if ($LASTEXITCODE) { throw 'Recheck failed' }
& $lab client-pairs $plan "$base\paired-again" --preview --saved-labels $id
```

Keep the original recording, reviews, measured frames and depth files. The saved labels supply definitions only. The commands still verify the recording, camera, build, actors, depth and review decisions. A changed definition, wrong build or incomplete set stops publication. Use a digest recorded at capture time. A folder name alone cannot establish where the files came from.

If you already have the complete original map generation, both commands can instead take `--prepared build-<build>-<generation>`. This path holds a read lock and checks the map, package identities, hero models and NPCs. Choose one source per export. Neither saved mode enables playback or loads game libraries.

A prepared export uses stable hero keys for preview text if localized names were not saved. To use the public display names from a previous paired export of the same version, set `preview_names` in the selection to an object containing `file` (the relative path to its `roster.json`) and `sha256`. The build, client, key set and full class order must match. This changes only display names. Keep the original frame, review folder, recording and game generation together. File hashes detect changed evidence within a trusted workflow. They cannot authenticate untrusted submissions.
