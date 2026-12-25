# Measure a client frame and export both training sizes

Use one unmodified draw from the installed client as the image. Let the client demonstrate which actor supplied each visible depth sample. Inspect the two training views before selecting the frame. The export covers the supported heroes and small NPCs. It does not certify training quality or authorize a larger run.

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
& $lab client-review "$base\capture" "$base\review" --practice $match
if ($LASTEXITCODE) { throw 'No candidate for this view' }
```

For an existing, same-build recorded game, use [play.py](client-playback.md) with `--measure` and the original demo in the ReplayLab library. Omit `--practice` from `client-review`. A rewritten demo remains a compatibility test. The exporter requires the original. The client library also needs a verified render-component layout. A release can support ordinary viewing before that layout is known.

ReplayLab reads the actual camera, actor identities, models and positions. The saved color image comes from a complete frame before any visibility changes. The observer remains a free camera. ReplayLab saves no visual markers and never assigns an actor a pose, material or effect.

## How visibility works

The measurement takes additional draws in the same worker. Simulation stays at the requested tick. After the eight-tick lead-in, the client completes 32 more draws before the primary measurement. On 6960 one camera still had three changing background pixels after eight draws. The same test repeated exactly at 32 draws. Other views can still fail. The reader checks the full schedule for each measurement version. Samples eight presentations apart use the same observed depth sampling phase on the tested build. Frames must retain the camera, cast, identities, actor positions and clocks.

The primary draw supplies the 24-bit depth buffer. The client then omits player and NPC render components in diagnostic draws, restoring each group after submission. A repeated all-present draw must restore the original depth. A repeated all-omitted draw must also restore its own depth. ReplayLab assigns a temporary one-based index to each drawable actor. For each bit it omits one group of actors and then the complement. This takes 20 depth samples including controls for 130 actors.

A pixel may move farther away when the visible actor disappears. It must change for exactly one group per bit and stay unchanged everywhere outside the all-omitted difference. A nearer surface, missing owner, conflicting bit, changed control, unrecognized visible model or incomplete measurement rejects the entire frame. The diagnostic draws contribute no training colors. Stencil bits and spectator highlights never count as a visible body.

`visibility.json` lists actors and omissions. `depth\0.z` holds compressed little-endian D24S8 words. Each later file contains the compressed bytewise XOR with the first sample. Playback and review check the file and unpacked data hashes. The Rust reader derives ownership from the low 24 bits. Boxes use the outermost owned pixels with exclusive right and bottom edges. A shadow, effect, translucent layer or an actor without a depth-writing component may be visible in color alone. A complete depth partition cannot guarantee the entire visible scene has labels.

## Check for spectator highlights

The client can draw a colored silhouette over a crate without changing the crate's depth. In one practice shot the trooper behind the crate owned zero visible depth pixels. A second shot had a partly hidden hero with 857 visible pixels. Checking only actors without depth would miss the second case.

Versions 3 and 4 compare the existing diagnostic draws in color as well as depth. At a pixel with unchanged depth, ReplayLab picks the RGB channel that brightened most when the actors returned. It looks for a single actor whose presence raises that channel by at least 12 levels across both controls and every complementary pair. Darkening alone often comes from a shadow.

At 1280 wide the check ignores samples within three pixels of a depth change. Each patch must cover at least 16 native pixels connected by shared edges, the area of one pixel at 320. At 640 wide the margin is one pixel and the minimum area is four. These are screening thresholds. A faint or dark-only outline may escape them, and a bright effect can cause a hold.

The worker records the results in `visibility.json` and discards the extra color buffers. In version 4 each `color_patches` entry gives one entity's total qualifying pixels and the rectangle enclosing all its qualifying patches. The right and bottom edges are exclusive. Only the original depth measurements supply training boxes.

* `held_color_only` means an actor has no training box or some part of its patch falls outside its own box. Version 3 kept only the largest patch per actor, so any flag from that version also holds the frame. `client-pairs` refuses it even with a confirmation. Try another angle or measure again with the current worker.
* `review_color_effects` means every patch fits inside its own actor's box. Inspect all the flagged areas in the original and at both training sizes. Keep the shot only if each effect belongs on the visible actor, such as the flame on Infernus's head. A box can also contain a piece of wall. Reject a silhouette there. If all effects pass inspection, add `"confirmed_effects": [2825]` to the decision row, replacing the example with the exact entity numbers in `study.color_patches` order. Any missing, extra or reordered number blocks export.
* `awaiting_visual_review` still requires inspection. An empty array means the check ran and found no qualifying patch. Older versions 1 and 2 have no array. They remain readable and require the original visual checks.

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

## Preserve class numbers

A new data directory starts with the 63 target keys in `src/target_order_v1.json`. The list pins the order of the original training set. New targets append after that list. A client export refuses a conflicting or retired key. Keep a custom order with its existing dataset. To start a separate collection set `REPLAYLAB_HOME` to a new directory. Compare the full `classes.json` files before combining datasets.

## Continue after an update

New captures always require a complete supported installation. Live review and export read the installed hero definitions and verify the NPC catalog for this build. The client loads the original map. The optional geometry cache can still belong to an older build. It plays no role in the live client export.

To review or export a previously measured capture while Steam updates, supply `--prepared build-<build>-<generation>` to both Rust commands. Use the original verified folder name under the ReplayLab home. Omit this option to check the current installation. The saved mode holds a read lock and verifies the map, package identities, hero models and NPC definitions from that generation. A different build or incomplete cache cannot replace it. The option never loads a cached game binary or enables playback.

A prepared export uses stable hero keys for preview text if localized names were not saved. To use the public display names from a previous paired export of the same version, set `preview_names` in the selection to an object containing `file` (the relative path to its `roster.json`) and `sha256`. The build, client, key set and full class order must match. This changes only display names. Keep the original frame, review folder, recording and game generation together. File hashes detect changed evidence within a trusted workflow. They cannot authenticate untrusted submissions.
