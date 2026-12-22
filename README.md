# ReplayLab

Private Windows research project for offline Deadlock replay datasets. One class represents one hero identity across teams and viewpoints. A player, ally and opponent with the same hero ID share the same training label. Relationship data stays in local replay metadata.

Keep game assets, replays, generated geometry, captures, datasets, trained weights and local configuration outside this repository. Only use recordings you have permission to process. No live match controls or account credentials are needed.

The app creates review candidates and audited dataset exports. There is no model training, inference, upload, LLM or live-match input in these binaries. Every example here uses an offline replay.

## Run locally

Use stable Rust on Windows with Steam, Deadlock and Source2Viewer-CLI installed. Set REPLAYLAB_VRF to the extractor executable and REPLAYLAB_HOME to an external data directory. Keep generated files outside the checkout.

    cargo build --locked --release
    cargo test --locked --release
    cargo clippy --locked --release --all-targets -- -D warnings
    .\target\release\replaylab.exe doctor
    .\target\release\replaylab.exe prepare
    .\target\release\replaylab.exe index match.dem index-dir --ticks 1920 --stride 0
    .\target\release\replaylab.exe plan index-dir queue.json --fly 3

Explicit ticks supplement the periodic samples. Set stride to zero for a single tick. Row numbers are local to a queue. Always check the tick, target and pose before selecting a row. Use a fresh index directory and queue filename. The optional ignored local_mesh test writes geometry into REPLAYLAB_FIXTURE. Use an isolated copy with maps/dl_midtown.gltf and its external buffers. Never point the test at the active cache.

## Class policy

Hero-only exports use a pinned identity order. To continue an earlier experiment, seed it once with `pin-classes old-export/classes.json` before the first export. New identities append to the ledger. `filter old-export/classes.json --exclude 2,20` takes game hero IDs and returns the numeric indices to keep. A pooled diagnostic export loses that ability.

Use `--npcs` at index, review and export for joint hero and NPC coverage. Re-index prior NPC recordings before using them to plan trooper or Patron shots. The Patron effigy uses phase 0. Keep the solid statue or wood frame, excluding loose rubble, floating effects, flames and shadows. Missing or later phases stay in the scene inventory and cannot authorize a positive example. A full-size Patron or core needs its own visual checks. The replay stores the source role and side. The exporter maps them to a separate, pinned visual class list. Keep the classes and roster supplied with each export. Re-export older experimental team-labeled data from the original screenshots, masks and decisions.

* Ranged, melee and medic troopers have separate Amber and Sapphire classes. The game supplies different models. Guardians use the same model with different team materials. Base Guardians, Shrines and Patrons have different team assets. A separate team annotation needs visible evidence in the actual frame. Index validation rejects a model used by multiple detector classes except for Guardians with their confirmed team materials.
* Walkers, base sentries and each type of summon have one class per type across both sides. A viewpoint-relative material or a shared mesh alone cannot identify the absolute team. Preserve the side in the audit. Re-evaluate the visual cues after a build or skin change.
* Bishops and queens have separate appearance classes shared across teams. Re-index old matches containing chess pieces. In client 6916 these two spell objects can have zero health while present in the replay. Neutral insects and rats can lack a health field. For these definitions only, an in-stream entry with a model can prompt visual inspection. See `no_health_signal` in the evidence. Verify the visible object independently. A clock, positive health or a valid model handle alone cannot establish visibility.
* Jungle creatures use one class per visually distinct type. Neutral and summoned rats share the same model and use `rat`. The audit retains neutral or team origin. The visual-unit-v2 ledger is separate from the earlier pilot, which had two rat labels. Regenerate the reviewed manifests from their original decisions and re-export the dataset. Never carry the old numeric labels into this roster. Weak bookmoths and library watchers are distinct. A neutral has no Amber or Sapphire suffix. Zipline carriers are excluded. Review unresolved definitions separately.
* A character's visible appearance controls eligibility. Exclude Ivy in clear Stone Form. Keep Metal Skin when the image gives no clear signal. An invisible game rule cannot be learned from the image. Hold the full frame whenever a visible eligible instance might be missing.
* Orb timing and Deadhead states are research metadata. They are outside this export scope. A timed orb window cannot prove the orb is still on screen. Avoid boundary ticks and verify particle buildup by playing forward. Do not mix earlier exports into a dataset with expanded scope without reviewing them again.

## Acquire and sample

These PowerShell examples use fresh destinations. The numbers are illustrative. Define the independent matches held out for testing before collecting data.

    $lab = (Resolve-Path .\target\release\replaylab.exe).Path
    Set-Location $env:REPLAYLAB_HOME
    & $lab fetch --count 2 --max-lookups 12 --budget-gib 12 --npcs
    & $lab fetch --hero 86 --count 1
    & $lab index match.dem index-dir --npcs --stride 640
    & $lab plan index-dir queue.json --unit trooper_medic_sapphire --fly 4
    & $lab scout index-dir audit-queue.json --class walker,guardian_sapphire --isolated --limit 4 --per-class 2
    & $lab locations sites.json index-a index-b index-c

Fetch uses the public [Deadlock API](https://api.deadlock-api.com/openapi.json) for recent completed match metadata and cached locations. It retrieves a matching Valve recording. Some recordings use HTTP. A local digest detects later changes but cannot authenticate an unsigned download. The downloader rejects changed clients, validates the match and replay clock, limits decoded size and disk use, observes retry windows and skips earlier recordings. Files under library/<match> stay local. Use `fetch --npcs` to build a verified NPC index at download time. Point `scout` at library/<match>/index. When collecting for a joint dataset the downloader includes NPCs automatically. Existing hero-only recordings stay untouched. To add units to one, run `index --npcs` into a fresh directory. An empty feed or expiring replay can prevent a download. No eviction or infinite loop runs.

Use `--varied` on scout or collect for a reproducible spread of screen positions. ReplayLab chooses different pitch and yaw values in the replay itself, then projects all actors using the resulting view. It keeps whole-degree headings because the spectator camera rounds some fractional angles. The displayed pose still has to pass the same verification as a centered shot. A shift in viewpoint can expose an additional actor. Review the entire new frame.

    & $lab scout index-dir varied.json --class hero_6,trooper_melee_amber --varied --fly 14 --limit 4

Scout ranks a bounded set of clear fly poses. Use `--probes` to change the number of views per requested class inspected in detail. A clear ray can miss moving occluders and effects. The planner requires a lane trooper to be in the stream and alive with matching identity, team and interpolation counter at the target and 8, 32 and 64 ticks earlier. This deliberately drops uncertain opportunities. It never removes actors from a full-frame review. An actor near the image margin also needs a second look even if every sampled ray hit scenery. The isolated switch filters proposed views. It cannot certify visibility. Pass the previous scout queue with `--after` to avoid adjacent moments in this match. The optional locations check requires three or more independently indexed matches on the same build. It checks each match against the others, rejects conflicting or incomplete positions, and records the model-independent objective side. Position never assigns an image class.

## Local window capture and verification

Use a borderless 2560 by 1440 Deadlock window, standard console layout and the indexed recording in Fly Cam. Confirm the match ID against the replay overlay first. Keep other games, private windows and live play out of the workflow. The companion binary `replaylab-still.exe` uses [Windows Graphics Capture](https://docs.rs/windows-capture/2.0.1/windows_capture/) for the Deadlock client window only. It writes one PNG under `REPLAYLAB_HOME/stills` or `%LOCALAPPDATA%/ReplayLab/stills`. Launching from Explorer may use the default. No Steam screenshot command, clipboard or upload is used. It checks the executable path and viewport. It cannot independently establish offline status.

1. In the console of the paused replay, enter the calibration command below. Save a local window capture with the console open as the reference. Recalibrate when font, resolution or display settings change.
2. Seek before the target, pause, then step a few ticks. Capture the console as before.png. The app reads the two clocks from the actual pause message and checks the second engine confirmation. Start at least 128 ticks before the target. Commands in the queue's text fields are ignored.
3. Use the numeric step printed by readout. After playback settles, enter `getpos` and capture the console as arrived.png. Supply the actual start tick to the second readout. Reject a stale console, clock mismatch or pose mismatch. Do not repair a one-tick discrepancy by editing the annotation.
4. Close the console without moving the camera. Save a new frame. Restore the original photo mode after the session. Inspect the result for replay overlays and moving objects. A replay image may differ from normal player vision.

Calibration command

    echo 0123456789.-0123456789.-0123456789.-0123456789.-0123456789.-0123456789.-; getpos

The pose tolerance is 0.032 game units per axis and 0.01 degrees per angle. The following example uses a confirmed start at 1792. File paths and clocks are illustrative.

    & $lab readout reference.png before.png --queue queue.json --row 0
    & $lab readout reference.png arrived.png --queue queue.json --row 0 --arrived --from 1792
    & $lab verify-frames sheet.json pending

Example sheet for one recording

    {
      "reference": "reference.png",
      "replay": "match.dem",
      "match_id": 123456789,
      "shots": [
        {"queue":"queue.json","row":0,"before":"before.png","arrived":"arrived.png","image":"frame.png"}
      ]
    }

Paths resolve from the sheet. Use actual captures and correctly matched queue rows. The verifier rechecks the recording, source game, reference, both clocks, camera pose and the scene exposed to the right of and below the console. It rejects duplicate or changed shots and stages the whole batch. A passing result means pending pixel review. Matching margins cannot prove that the center of the image contains the intended subject.

The game operator still has to load the replay and deliver the commands. The binaries do not synthesize user input. For older manual imports, see `capture --help` and `ingest --help`. These imports trust operator-supplied readbacks and lack the screenshot-pair check. Player viewpoints still lack independent pose validation.

### Guided camera sequence

The commands below illustrate one shot. Verify the match number against the replay overlay first. Supply a comma-separated row list for a batch. All row numbers are zero-based. Keep the queue, calibration, original images and replay unchanged. The capture folder and paths stay on the local PC.

    & $lab sequence round-a audit-queue.json match.dem reference.png --match-id 123456 --rows 0
    & $lab next round-a
    & $lab next round-a --step 0 --image before.png
    & $lab next round-a --step 1 --image arrived.png
    & $lab next round-a --step 2 --image clean.png
    & $lab verify-frames round-a/sheet.json pending

Each response gives the step, console state and numeric commands for the next local capture. Wait for the seek to settle before pausing and stepping. At the arrival stage let playback run through the requested ticks before entering `getpos`. Use the clean frame only after closing the console without moving. A rejected input does not advance the step. Run `next` without an image to resume. After a successful step do not resend a previous relative step command. If the replay moved independently or a message interrupted the console, use `next round-a --retry-in round-b` during an incomplete shot. It retains all completed steps in a fresh folder, leaves the earlier attempt intact and starts the interrupted shot with a new seek. Confirm the paused match again before sending any command.

For a repeatedly unusable shot, hold just that queue row. First read the current row from `next`. Supply it explicitly, even for the first shot. The reason is one of `timing`, `pose`, `scene`, `obstruction` or `interrupted`. The example assumes row 4 is currently pending.

    & $lab next round-a --hold-in round-c --held-row 4 --reason scene

The new folder preserves completed triples and the remaining order. Its batch records each held row, previous batch digest, step and reason. A stale row number fails. Keep earlier folders for the attempted images. If every row was held, the stage is `all_held` and there is no sheet or training image. When the last row is held after other completed shots, verify the new sheet as usual. This command never turns a partial shot into a negative image.

The final sheet retains original file paths. `verify-frames` rereads the clocks, pose, margins and content digests from the original inputs and creates pending captures. An accepted sheet still needs review. No model or image-generation service participates in these commands.

## Review and export

    & $lab review index-dir pending draft --npcs --locations sites.json --split val
    Copy-Item draft/template.json draft/decisions.json
    # Inspect the frames and edit the copy before the next command.
    & $lab review index-dir pending checked --npcs --locations sites.json --split val --decisions draft/decisions.json --cross-check
    & $lab export checked/reviewed.json review640 --npcs --size 640 --preview --stats --min-train-images 10 --min-train-groups 3
    & $lab stats review640 --min-train-images 10 --min-train-groups 3

Use `--cross-check` with decisions for isolated shots. It rejects a missing primary or a strongly projected unaccounted actor, a completely blocked label and boxes far from the actor's projected pivot. The tolerance is one projected metre capped at 18% of the image width. The check is conservative. If projection and pixels disagree, hold the image for investigation. It cannot certify tight edges or find every missing object.

Use the appropriate split and a fresh destination every time. Keep every view of one match in one split. The optional locations reference must be the same at review and approval. To combine multiple manifests, repeat `--add other/reviewed.json`. Omit `--npcs` at each stage for a hero-only experiment. A hero-only review cannot authorize a joint export.

* Inspect each source at native resolution and the intended training sizes. Check actors outside the geometry shortlist too. Specify each visible box as [left, top, right, bottom] in native pixels with exclusive right and bottom edges. Include the visible silhouette and carried equipment. Exclude shadows, trails, UI and unrelated effects.
* Keep all actor IDs, role strings and hashes intact. Mark heroes, distinct neutral types and shared-team objects `visible`. Mark split-team NPCs `visible_team_confirmed` only if a real team cue survives at the target size. A source actor can have a team suffix even if the detector class is shared. See visual_classes in evidence.json.
* Use `not_visible` with null bounds only after checking the scene. The `stone_form` exception is exclusive to Ivy. A positive health value can survive after the entity leaves the replay stream. Never infer an object from a stale record, nor mark an uncertain frame empty.
* Set `verified_full_frame` and list the actual `reviewed_sizes`, such as [320, 640], only after all objects are resolved. Leave any uncertain frame on hold. The proposal command can compare a later fixed-camera background, but a proposal cannot approve a box. A manual decision records the reviewer’s judgment. Use independent checks for accuracy.

## Inspection without training

For a replay-only verification set, add `--require-clock-proof` to both `export` and `stats`. Export checks the pending capture receipt against the approved review, source image, replay, clocks and camera. The statistics command validates the stored record. Keep the original files for a full re-export. This mode rejects manually entered clocks and synthetic frames. In mixed diagnostics, review the separate clock counts in the per-class rows and the overall capture sources before interpreting totals. The CSV and JSON also show the number of additional clock-verified training images and matches needed per class. These counts ignore manual-only captures and renders even in a mixed export.

Use the same `--require-clock-proof` switch with `collect`, `fetch --fill-from` or `scout --gaps` to reject a diagnostic dataset before using it to plan new coverage. You may still reserve a mixed set to keep its matches out of a new round.

A normal export has no preview directory. Use `--preview` to draw copies in `previews/<split>`. The renderer reads the written YOLO text, then draws a class-specific color, readable class name and bounding box. Keep these copies outside every image list. The only image roots in data.yaml are under images. The names in classes.json and data.yaml are the stable keys. The local YAML contains the absolute export path.

Scout prefers less common positions when several camera views meet the same visibility checks with `--varied`. Its `planned_center_grid` counts estimated aim points. The report below uses the observed box centers. Check both because an offset pose can change occlusion or cut off the subject.

Check the nine `center_grid` counts for each class and split. Each box contributes once by the center of the box in the original viewport. The cells run across each row from top left to bottom right. The CSV gives each cell its own column. `touches_edge` counts boxes touching any source edge once. `only_center_third` flags a training class seen exclusively in the middle cell. Counts can look balanced while a camera bias remains. Check the mix of distances, viewpoints, effects, and cover against real player views as well.

`--stats` writes stats.json and stats.csv. The stats command reads the dataset again, verifies hashes, labels, sizes, classes, groups and file counts, and prints a fresh JSON report. Reapply the same count targets when comparing a report. A class can have many boxes in a handful of nearly identical scenes. Check the distinct groups, reviewed image counts, sizes and source teams per split, including zero rows. The example thresholds are small smoke tests. They say nothing about detector performance.

For the existing local mask pilot only, prepare paired manifests from each frame's frame.json, image.png and ids.png with clean.png and clean-mask.png in a corresponding alternate directory. Keep both versions of a scene in the same split. The optional screen checks visibility support in the training split and keeps evaluation intact. Compare each set at the same size.

    & $lab pairs frames clean paired
    & $lab screen paired screened --size 320
    & $lab export screened/mixed.json mixed640 --size 640 --preview --stats
    & $lab export screened/clean.json clean640 --size 640
    & $lab export screened/hud.json hud640 --size 640

A joint export requires the original instance masks and the source role information. It can hold additional frames for missing team evidence. Inspect npc-review.json. Mask support proves bounds against that render only. A preview of the same label is a useful diagnostic but cannot independently establish whether it was the right object.

## Continue in bounded rounds

    & $lab collect review640 round1 --image-goal 10 --group-goal 3 --reviewed-only --limit 8
    & $lab collect review640 round2 --image-goal 10 --group-goal 3 --reviewed-only --limit 8 --after round1/collection.json --reserve mixed640 --download 1
    & $lab scout new-index npc-round.json --gaps review640 --images 10 --groups 3 --isolated --limit 6
    & $lab scout new-index npc-next.json --gaps review640 --after npc-round.json --isolated --limit 6

Collect prioritizes underrepresented hero identities using verified local recordings first. A positive download limit lets it look for more completed recordings if needed. Reserve entire datasets to keep their matches out of the round. Use scout on a fresh NPC-aware index to cover all class types. It ranks by reviewed training coverage. Additional views, downloads and proposed labels do not increment the accepted totals. Re-export accepted groups and check the new report before another round.

Group by source match for real recordings and scene for renders. Keep independent evaluation matches out of image selection for training. Test unusual occlusions, views, weather, HUD cues, near duplicates and effects in a separate sample. A passing count check does not authorize unattended labeling, large-scale generation, upload or training.

### Sampling heroes and NPCs together

    & $lab collect review640 round-joint --image-goal 10 --group-goal 3 --require-clock-proof --unit-views 3 --limit 6
    & $lab collect review640 round-more --image-goal 10 --group-goal 3 --require-clock-proof --unit-views 3 --varied --limit 6 --after round-joint/collection.json --unit-index extra-index

Each NPC selection uses one of the total slots. The remaining slots can go to heroes. NPC deficits count reviewed training images and distinct matches only. The optional supplemental index must match a verified recording in the local library. New downloads from joint collection include the NPC index. A requested download can look for another joint recording if no locally indexed units remain available. Match metadata cannot guarantee a particular NPC. Repeated rounds exclude earlier recording and visual class pairs, nearby ticks and reserved matches. Unavailable classes remain listed. No proposed row counts as an annotation.

The planner writes pending_by_npc and open_npc_classes alongside the hero totals in collection.json. A round with no new proposals can still have open NPC classes. Use scout on a different indexed recording to investigate unfilled targets or to inspect crowded views outside the isolated sample. Count goals are sampling aids. Check visual legibility, source sides and the independent validation set separately.
