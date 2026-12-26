# ReplayLab

For a Windows desktop player, public replay browser and unattended multi-match YOLO exports, start with the [ReplayLab Studio guide](studio/README.md).

ReplayLab builds datasets from offline Deadlock recordings on Windows. One class represents one hero identity across teams and viewpoints. A player, ally and opponent with the same hero ID share the same training label. Relationship data stays in local replay metadata.

Keep game assets, replays, generated geometry, captures, datasets, trained weights and local configuration outside this repository. Only use recordings you have permission to process. No live match controls or account credentials are needed.

The replay engine creates review candidates and audited dataset exports from recordings. You can generate a dataset without an Ultralytics account. [Studio](studio/README.md#continuous-collection) can also collect more public recordings until the selected classes reach their training targets.

[Ultralytics Platform](studio/README.md#use-platform-from-powershell) is optional. Studio can upload a verified dataset to a private workspace and estimate the cost of a remote training run. Starting training requires a separate confirmation and can spend credits.

## Run locally

Use stable Rust on Windows with Steam, Deadlock and Source2Viewer-CLI installed. Configure the extractor and external data folder once in the local paths file. You can override them with REPLAYLAB_VRF and REPLAYLAB_HOME. Keep generated files outside the checkout.

    cargo build --locked --release
    cargo test --locked --release
    cargo clippy --locked --release --all-targets -- -D warnings
    .\target\release\replaylab.exe doctor
    .\target\release\replaylab.exe prepare
    .\target\release\replaylab.exe index match.dem index-dir --ticks 1920 --stride 0
    .\target\release\replaylab.exe plan index-dir queue.json --fly 3

See [the update workflow](OFFLINE-STUDY.md#refresh-after-a-game-update) for per-user paths. Normal map and roster reads refresh a stale game build. Run `prepare` after an update to verify all linked files, including PNG decodes. It
keeps the previous build and lets a verified replacement become active.
Geometry version 2 places skinned objects using their joints and inverse
bind matrices. Their rest pose cannot prove that a wall hides an actor.
Recheck old reviews after a rebuild. The recordings and original decisions
stay unchanged.

Explicit ticks supplement the periodic samples. Set stride to zero for a single tick. Row numbers are local to a queue. Always check the tick, target and pose before selecting a row. Use a fresh index directory and queue filename. The optional ignored local_mesh test writes geometry into REPLAYLAB_FIXTURE. Use an isolated copy with maps/dl_midtown.gltf and its external buffers. Never point the test at the active cache.

## Render directly from a recording

To follow each living hero, [capture the replay spectator camera](docs/hero-follow.md). Count the images before rendering, choose a tick interval, show or hide the followed hero and map the observed camera angles.

For training images drawn by the installed replay client, start with a [local practice recording](docs/local-practice.md) or a [public replay batch](docs/client-batch.md). A batch can use an existing [offline plan](docs/offline-plan.md), local match IDs or a limited download. Follow [client capture and paired export](docs/client-dataset.md) to check visible targets at 320 and 640. Use `--preview` on `client-pairs` for separate annotated images. The scene assembly workflow below is a separate experiment.

The [native still renderer](docs/native-replay.md) uses the local Source 2 world, mesh, material and graphics components. It operates on completed recordings with Deadlock closed. It does not use a game window, console commands or simulated input. Keep the optional window workflow below for older capture studies.

Use Windows x64, a supported Direct3D 11 adapter and a compatible engine profile. Start with one verified recording. Only the download option contacts the public replay service.

    .\target\release\replaylab.exe doctor --engine
    .\target\release\replaylab.exe engine-batch D:\ReplayLabReview\first --download 1
    .\target\release\replaylab.exe engine-batch D:\ReplayLabReview\first --resume

Create the parent folder first. To work offline, replace `--download 1` with `--matches` and a comma-separated list of local match IDs. The [planner](docs/offline-plan.md) chooses free cameras around neutral and trooper encounters and recorded bullet hits on summons. Each still includes two independently measured instance maps. A batch produces no training labels. Inspect the sources and both training sizes. Follow [review and export](docs/native-replay.md#review-and-export) for the paired 320 and 640 datasets, per-class counts and optional colored previews.

These scenes use the engine's real rendering components with a custom layer sequence and an incomplete reconstruction of gameplay. Keep them separate from [verified screenshots](docs/paired-dataset.md). Class frequency and exact agreement between masks do not demonstrate accuracy on live gameplay.

## Class policy

Hero-only exports use a pinned identity order. To continue an earlier experiment, seed it once with `pin-classes old-export/classes.json` before the first export. New identities append to the ledger. `filter old-export/classes.json --exclude 2,20` takes game hero IDs and returns the numeric indices to keep. A pooled diagnostic export loses that ability.

Use `--npcs` for indexing, review and export. Run `replaylab roster --targets` to read the current training order. Its zero-based array positions are the YOLO class IDs. Separate ledgers retain the full scene inventory and training order. Keep the matching `classes.json` with each export.

* Include released hero identities and the smaller units in `src/targets.txt`. Medic, melee and ranged troopers have separate Amber and Sapphire classes. Resolve each team visually. Skeletons and turrets each use a shared class.
* Guardians, Base Guardians, Walkers, Midboss, Base Sentries, Shrines and Patrons remain in the replay for occlusion checks. The camera planner skips them as subjects. An annotation for an excluded object holds the entire frame.
* Leave Sinner's Sacrifice, Bishops and Queens out. Check recorded bullet damage and the visible state before adding a new unit. A health field alone is insufficient.
* A character's visible appearance controls eligibility. Exclude Ivy in clear Stone Form. Keep Metal Skin when the image gives no clear signal. An invisible game rule cannot be learned from the image. Hold the full frame whenever a visible eligible instance might be missing.
* Orb timing and Deadhead states are research metadata. They are outside this export scope. A timed orb window cannot prove the orb is still on screen. Avoid boundary ticks and verify particle buildup by playing forward. Do not mix earlier exports into a dataset with expanded scope without reviewing them again.

## Match timing

On client 6916 a replay continues after a victory, even when the camera still shows recognizable units. ReplayLab records the first active demo tick (state 7, no winner) and stops before the first victory tick (state 8, winning team 2 or 3). The subsequent results state is 11. These boundaries use demo ticks. The engine clock and pause counter are checked separately. Missing or inconsistent transitions block indexing. This evidence covers completed standard replays. Check any other game mode or build independently.

Keep the original recordings. Regenerate older indexes into a fresh directory before planning, scouting, reviewing or studying events. Collection can recover boundaries from a verified older library recording in memory. All snapshots remain available for diagnosis. The planner skips inactive frames and the review evidence marks them with active_play set to false. Leave those decisions on hold. Sequence reads the original recording before creating a batch, including when a queue predates this check. If a selected row falls outside active play, omit that row and choose another view.

    & $lab export sources.json active640 --manifest-list --npcs --size 640 --preview --stats --require-active-play
    & $lab stats active640 --require-active-play

Both commands require local copies under REPLAYLAB_HOME/library/<match>/<match>.dem. The flag implies clock proof and checks each original recording once per run against the capture digest, match ID, installed client and victory boundary. A failing export leaves the requested destination absent. Audit an existing export with stats before using it. Preserve historical evaluation sets and report any filtered comparison separately. The check cannot certify actor visibility, class or box edges.

## Acquire and sample

These PowerShell examples use fresh destinations. The numbers are illustrative. Define the independent matches held out for testing before collecting data.

    $lab = (Resolve-Path .\target\release\replaylab.exe).Path
    Set-Location $env:REPLAYLAB_HOME
    & $lab fetch --count 2 --max-lookups 12 --budget-gib 12 --npcs
    & $lab fetch --hero 86 --count 1
    & $lab index match.dem index-dir --npcs --stride 640
    & $lab plan index-dir queue.json --unit trooper_medic_sapphire --fly 4
    & $lab scout index-dir audit-queue.json --class neutral_bookmoth,trooper_melee_sapphire --isolated --limit 4 --per-class 2
    & $lab locations sites.json index-a index-b index-c

Fetch uses the public [Deadlock API](https://api.deadlock-api.com/openapi.json) for recent completed match metadata and cached locations. It retrieves a matching Valve recording. Some recordings use HTTP. A local digest detects later changes but cannot authenticate an unsigned download. The downloader rejects changed clients, validates the match and replay clock, limits decoded size and disk use, observes retry windows and skips earlier recordings. Files under library/<match> stay local. Use `fetch --npcs` to build a verified NPC index at download time. Point `scout` at library/<match>/index. When collecting for a joint dataset the downloader includes NPCs automatically. Existing hero-only recordings stay untouched. To add units to one, run `index --npcs` into a fresh directory. An empty feed or expiring replay can prevent a download. No eviction or infinite loop runs.

Use `--varied` on scout or collect for a reproducible spread of screen positions. ReplayLab chooses different pitch and yaw values in the replay itself, then projects all actors using the resulting view. It keeps whole-degree headings because the spectator camera rounds some fractional angles. The displayed pose still has to pass the same verification as a centered shot. A shift in viewpoint can expose an additional actor. Review the entire new frame.

With `--varied`, `collect` and `scout --gaps` use the actual training placements from the rescanned dataset. Among suitable angles they favor less represented thirds for the requested visual class, breaking ties with the training set as a whole. Each placement uses the center of the visible box in the original viewport. Only reviewed training examples influence that preference. Rendered masks, validation and test images are excluded. Queue counts are kept separate from measured counts. A planned location refers to the estimated pivot, so compare `planned_center_grid` with the boxes in the next export. These preferences help vary views. They do not prove that the sample resembles player footage.

    & $lab scout index-dir varied.json --class hero_6,trooper_melee_amber --varied --fly 14 --limit 4

Scout ranks a bounded set of Fly Cam poses. Medic banners get extra vertical room. Bookmoths and the strong theater creature get extra space for the ribbon and costume. The camera estimates have no role in the final box edges. Use `--probes` to change the number of views per requested class inspected in detail. A clear ray can miss moving occluders and effects. The planner requires a lane trooper to be in the stream and alive with matching identity, team and interpolation counter at the target and 8, 32 and 64 ticks earlier. This deliberately drops uncertain opportunities. It never removes actors from a full-frame review. An actor near the image margin also needs a second look even if every sampled ray hit scenery. The isolated switch filters proposed views. It cannot certify visibility. Check close_actors in the review evidence. A nearby off-screen arm or a transparent Walker leg can enter the view even with all central rays clear. For tall actors, a clear upper probe with the entire body grid outside the image sets `tip_only` in review. Check for spikes and crowns along the edge. The strict check holds this frame because a tip alone gives too little evidence for a box. Watch check_respawn for zero-health heroes. The game can show an entire model during a respawn. An isolated proposal rejects a clear view of one of these heroes. The cross-check also rejects the frame if it sees such a transition. Pass the previous scout queue with `--after` to avoid adjacent moments in this match. The optional locations check requires three or more independently indexed matches on the same build. It checks each match against the others, rejects conflicting or incomplete positions, and records the model-independent objective side. Position never assigns an image class.

### Reviewing two subjects

    & $lab scout index-dir pairs.json --class hero_11,hero_63 --pair --varied --limit 4 --probes 240

For a two-subject trial, use `--pair` on a joint hero and NPC index. It conflicts with `--isolated`. Both projections need all 35 probes to clear. The planner skips risky close actors and extra candidates even if only an edge is in question. A possible companion must be away from the border, in a known form and pass the same stability checks as a primary target. The `companion` field identifies the other actor to inspect. Neither the number of views requested nor the two projections determine what is visible. Check the entire image, including scenery, overlapping bodies and other possible actors. Hold uncertain scenes. The normal clock, camera and review checks still apply.

The JSON statistics report includes `objects_per_frame` for each populated split. Each key within a split is a box count and its value is the number of frames with exactly that many boxes, including zero when present. Compare these counts against individual redraws to catch missed actors. A high count alone says nothing about accuracy.

### Checking zipline views

On client 6916 a hero can look washed out during zipline travel. To compare that view with a clearer pose, index the original replay again and request two small, separate queues. The number comes from the pawn's recorded `m_eZipLineLaneColor`. A zero value can also occur in midair. Neither value establishes visibility, color, damage eligibility or the right label.

    & $lab scout index-dir ordinary.json --class hero_20,hero_76 --zipline-lane zero --isolated --varied
    & $lab scout index-dir travel.json --class hero_20,hero_76 --zipline-lane nonzero --isolated --varied

The optional filter applies only to explicit hero targets. A missing measurement matches neither selection. The unfiltered scout keeps every eligible opportunity, including those from older indexes. New scout rows and review projections include `zipline_lane` when measured. Inspect the entire image at both export sizes and leave unclear poses on hold. The setting does not remove other heroes from review or change any class.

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

### Match activity and event studies

Use a fresh index when investigating short-lived actors. Earlier caches may lack an explicit stream-membership flag for heroes, soul orbs and Graves's Deadheads. An actor can remain in the replay reader after it leaves the stream. Check the index against the actual frame. A unit that disappears must not turn a frame into an unreviewed negative.

    & $lab index match.dem index-a --npcs --stride 640
    & $lab events index-a orb-open.json --kind orb --isolated --limit 6
    & $lab events index-a skulls.json --kind deadhead --isolated --limit 4
    & $lab events index-a pickups.json --kind pickup --isolated --limit 4

A fixed stride can hit the same wave phase every time. For a paired study, sample directly from the launch ledger. Use an existing NPC index, its original recording and a fresh destination.

    & $lab orb-index index-a match.dem launch-study --limit 48
    & $lab events launch-study orb-pairs.json --kind orb --isolated --paired --limit 6

The indexer schedules up to 128 pairs across launch subclasses. Use `--subclass N` on both commands for one subclass. It checks demo and engine clocks, pauses, pre-roll, active play, launch timing and early endings. It aims 12 ticks before and after the opening and can move the second sample closer to the opening for a short window. It reparses the recording to verify both stream observations. Check `orb-study.json` for witnessed pairs and holds. The camera planner evaluates all launches present at the chosen ticks, including nearby launches it can pair independently. Match rows by the entity, serial, launch number and reciprocal paired ticks. A witnessed pair is timing evidence only. Always inspect the image for a distinct, visible orb and seek-dependent effects.

To revisit particular in-window rows instead, each can supply a suggested_before_tick. Index those earlier ticks together with the original ticks to produce paired views in a new destination.

    $ticks = (Get-Content orb-open.json -Raw | ConvertFrom-Json).rows | ForEach-Object { $_.tick; $_.event.suggested_before_tick }
    $list = ($ticks | Where-Object { $_ -gt 0 } | Sort-Object -Unique) -join ','
    if ($list) {
        & $lab index match.dem index-b --npcs --stride 0 --ticks $list
        & $lab events index-b orb-pairs.json --kind orb --isolated --paired --limit 6
    }

For a pair, ReplayLab checks for a matching earlier observation before searching camera angles. It tries other angles when the earlier view fails. The reported camera search count covers candidate events, each with up to 16 angles. With `--isolated`, both views must also clear the nearby effect check for other in-stream soul orbs, pickups and Deadheads. This check can reject a hidden object near a corner. It cannot certify empty pixels.

A separate pickup can move through an orb study. Inspect pickup_candidates and the full scene. Pickup and orb positions can be offset by animation or motion. No pickup or event study writes a training label.

After `verify-frames` on an orb or Deadhead batch, compare the rendered body with the recent replay positions.

    & $lab event-motion orb-pending match.dem motion.json

The report checks each capture against its receipt and reparses the original recording at the recorded tick and four preceding ticks. It uses the measured camera pose for all five positions. Each list starts at the captured tick and runs backward, in the original 2560 by 1440 image. A missing, paused, replaced, offscreen or changed-state sample can yield null. Other centers can be behind cover. Compare the body at full size, excluding the trail and glow. On one fast-moving pair, both visible skulls aligned more closely with positions from two ticks earlier. Other scenes can differ. The app does not apply a global correction. An orb in its recorded window can still look dark.

To check later in the same interval, supply one to four increasing offsets from 1 to 128 replay ticks. This example samples 187.5 ms and 375 ms after each verified in-window picture.

    & $lab event-motion orb-pending match.dem later.json --later 12,24

The report doubles as a research queue. Inspect rows and held first. Only the original launch and camera qualify. Each later time has to pass the clock, stream, phase, pause, clearance and isolation checks again. The opening and closing guard bands still apply. The offsets are relative to the captured picture, not to the start of the interval. Use sequence with later.json only for listed rows. Confirm the new capture against the recorded camera and compare the actual pixels. Do not infer shootability from a fixed delay or the presence of a particle effect.

The two rows in a pair refer to one launch at one camera pose. The index supplies the actual game clock corrected for pauses. The study avoids the first and last five ticks of a state transition and requires a later observed update at least three ticks after the selected snapshot. A proposed pair can still fail the image check. Stage labels in the study queue describe replay timing only. Use sequence, next and verify-frames for inspection. Verified review and export both reject event and reference images, including studies with a nested research flag. They remain available to diagnostics. Recheck the rendered state even when the clock, identity and camera match. A sky glow, a shadow or a numeric health value cannot prove a visible object.

### Check a launch or Deadhead against replay messages

    & $lab index match.dem messages --event-evidence
    & $lab event-motion orb-pending match.dem observed.json --event-evidence

The first command writes event-evidence.json next to the index. The second reads the original recording again and adds lifetime records for each matching subject in the verified views. The message may come before or after the picture. Compare its clocks with the frame. A missing lifetime means no linked messages for this subject.

For a verified orb study, add `--orb-pixels` to measure the original image at all five projected positions. This option also works without the message report. It rejects Deadhead captures. The result keeps the original ticks and adds no training labels.

    & $lab event-motion orb-pending match.dem pixels.json --event-evidence --orb-pixels

Each reading contains RGB sums and counts of dim and teal pixels. See `orb_pixel_method` for the exact channel cutoffs. The core and disk have 24 and 40 source-pixel radii. Four more disks sample the surroundings 120 pixels to the right, left, below and above. An unavailable projection or a patch crossing the image edge is null. Compare nearby light and repeated views. These fixed patches can extend outside an orb or cover only part of it. Neither the highest count nor a particular lag proves visibility or attackability.

Match an orb by recording, entity slot, serial and launch number. The same slot and serial can launch repeatedly. Damage messages name a slot. The reader resolves the current actor during delivery, records the network clock at delivery and at tick end, and compares the explicit server tick with the pause-adjusted window. The opening is inclusive and the end exclusive. The raw comparison includes the boundary region that camera planning avoids. For skulls the report preserves the observed state and health without assigning a vulnerability interval.

Currency changes can include several recipients. Each linked row needs the full victim handle and the exact last network update of the launch. The report keeps the numeric source and amount without assigning an outcome or identifying recipients. Check held rows and unresolved counts before interpreting the sample. Unresolved slots can belong to unrelated classes.

The damage channel can report zero damage or arrive after the listed interval. Currency changes can occur without a matching damage message. Neither channel establishes visibility, the first or last shootable instant, or a successful shot by a specific player. These reports produce no training labels.

To inspect the orb before a recorded interaction, specify a lead in ticks.

    & $lab index match.dem messages-with-units --npcs --event-evidence
    & $lab orb-index messages-with-units match.dem message-pairs --before-message 4 --limit 24
    & $lab events message-pairs selected.json --kind orb --paired --from-study --isolated --limit 4

Here four ticks means 62.5 ms on the 64 Hz replay clock. It is an experiment setting. It does not estimate render delay or extend the attackability window. Each candidate has one player damage message inside the recorded interval and one or more exact positive currency changes. A held message for the same launch disqualifies it. The first view precedes the opening. The second must be exactly the requested number of ticks before the server message and meet the existing visibility and time margins. If that timing fails, the pair is skipped. The reparse must reproduce the message report, including unlinked rows.

Use `--from-study` with `--paired` to restrict the queue to verified pairs in orb-study.json. This also works for ordinary pairs. Another launch at the same tick cannot replace the requested subject. Inspect the final captures with `event-motion --event-evidence`. Missing or ambiguous pixels still get no label.

Before seeking, pass the resulting index to `sequence --check-index`. For queues created by `events`, the preflight rebuilds the entire queue from its recorded options, the explicit index directory and the installed map. It checks both halves of a pair even if you only select one row. The sequence also checks the recording and active interval. Older event queues without saved options and follow-up queues made by `event-motion --later` cannot be reproduced by this particular check. Regenerate the primary queue with `events` to use it.

### Guided camera sequence

The commands below illustrate one shot. Verify the match number against the replay overlay first. Supply a comma-separated row list for a batch. All row numbers are zero-based. Keep the queue, calibration, original images and replay unchanged. The capture folder and paths stay on the local PC.

    & $lab sequence round-a audit-queue.json match.dem reference.png --match-id 123456 --rows 0 --check-index index-dir
    & $lab next round-a
    & $lab next round-a --step 0 --image before.png
    & $lab next round-a --step 1 --image arrived.png
    & $lab next round-a --step 2 --image clean.png
    & $lab verify-frames round-a/sheet.json pending

Each response gives the step, console state and numeric commands for the next local capture. Wait for the seek to settle before pausing and stepping. At the arrival stage let playback run through the requested ticks before entering `getpos`. Use the clean frame only after closing the console without moving. A rejected input does not advance the step. Run `next` without an image to resume. After a successful step do not resend a previous relative step command. If the replay moved independently or a message interrupted the console, use `next round-a --retry-in round-b` during an incomplete shot. It retains all completed steps in a fresh folder, leaves the earlier attempt intact and starts the interrupted shot with a new seek. Confirm the paused match again before sending any command.

If long steps repeatedly produce extra console messages, use `short_finish.commands` in place of `commands` from a new verified pause. Use one route per attempt. Let the first command finish, advance the last four ticks separately, then request the pose. The two subdivisions add up to the exact original count. Never send a second advance from an uncertain position. Discard console observations containing unrelated output after the pause. The clock, camera and continuity requirements are identical for both routes.

For a repeatedly unusable shot, hold just that queue row. First read the current row from `next`. Supply it explicitly, even for the first shot. The reason is one of `timing`, `pose`, `scene`, `obstruction` or `interrupted`. The example assumes row 4 is currently pending.

    & $lab next round-a --hold-in round-c --held-row 4 --reason scene

The new folder preserves completed triples and the remaining order. Its batch records each held row, previous batch digest, step and reason. A stale row number fails. Keep earlier folders for the attempted images. If every row was held, the stage is `all_held` and there is no sheet or training image. When the last row is held after other completed shots, verify the new sheet as usual. This command never turns a partial shot into a negative image.

The final sheet retains original file paths. `verify-frames` rereads the clocks, pose, margins and content digests from the original inputs and creates pending captures. An accepted sheet still needs review. No model or image-generation service participates in these commands.

### Repeat a verified camera sequence

For scout queues, pass the same NPC index directory to `sequence --check-index` before the first seek. ReplayLab verifies the index digest and the match against the original recording. It recomputes the selected actors, poses, sightlines, framing and isolation or pairing on the current map. A stale selection stops before a batch is created. Generate a new queue if a row fails. This optional check runs when a sequence starts. Existing batches, control views and raw plans retain their normal checks.

Scout rows list other subjects that need inspection in `review_candidates` when present. Scout skips a possible respawn, an exposed crown, the outer edge of a Shrine or fingers reaching past a hidden Base Guardian. For Shrines it samples the outermost mesh vertices at different heights. A speaker or book can protrude beyond the central rays for that actor. The mesh is a guide to inspection and may differ from the animated silhouette. An older queue may only have a count and a companion ID. The older data cannot establish the identities of every secondary actor. A secondary actor with 15 or more clear body rays requires an explicit label or an allowed exclusion under cross-check. A Guardian behind a pillar was still partly visible at 15 of 35. Fewer rays do not rule out visibility. Always review the actual image at both sizes. A partial structure can be visible even when all 35 body rays are blocked or offscreen.

The optional JavaScript adapter in `driver/replay.mjs` uses the JSON from the Rust sequence reader. The executable remains responsible for hashing, clock readout, pose checks and the evidence sheet. The adapter does not need a language model. Run its transport and interruption tests with `node --test driver/replay.test.mjs`.

A supervising operator must select a known offline recording, confirm the match number against the visible HUD, pause, enable photo mode, confirm the F7 binding and calibrate the unobstructed empty console. Keep the same process, window, layout and recording throughout the batch. The match number in the transport is the operator's initial confirmation. Verify again after any interruption. Do not leave this running unattended or switch into a live match.

`sharedWindow` in `driver/shared-window.mjs` takes the host's scoped computer control callback, window ID, PID, confirmed match number, calibration pixels and a capture callback. The callback `call(tool, args)` returns native content blocks for the same selected computer. With the console open and empty, store the exact image data returned by zoom for the title (36,22 to 72,27) and input line (33,655 to 83,661) as `reference.title` and `reference.line`. These are coordinates on the shared window in the tested layout. Check them again if scaling or console layout changes. The host supplies the fresh local capture at each step. It must return the actual `next` JSON or throw on failure. Never evaluate text from a queue as a shell or console command.

    const io = sharedWindow({
        call, pid, window_id, confirmedMatch: match, reference,
        capture: async step => nextWithImage(step, await captureNewLocalStill())
    })
    const result = await playBatch({ match, queue, rows, batch, limit: 4 }, io)

Here `batch` is the current JSON response from `sequence` or `next`. Supply the exact ordered row numbers and original numeric queue. `nextWithImage` and `captureNewLocalStill` are host bindings. The adapter runs as a library inside an active, authorized host. Its only key presses are F7 and Enter. It sends a fixed absolute seek, pause, short pre-roll step, verified numeric camera position, split advance and readback. The operator still reviews every proposed label.

Each call begins at a fresh absolute seek or a completed batch. On a lost response inspect the current window and `next` state. Recover an incomplete shot with the fresh-directory procedure above. Preserve the earlier evidence. Do not repeat a relative step. Issuing a command does not count as a capture. Only an accepted image triple advances the completed count.

When the first console image is explicitly rejected, the host may throw `new RejectedSeek(reason, current)` from the capture callback. Use only a confirmed nonzero exit from the sequence reader with exactly `Different engine clocks` or `Console activity after pause. Read again` as the reason. Read `current` again with `next` and no image. A single fresh absolute seek is possible if the batch still reports the same initial step, the same target and an open, empty console. Any further rejection stops that attempt. Never convert timeouts, missing responses or input failures to `RejectedSeek`.

### Same-camera backgrounds and empty examples

Use a fresh NPC index. A frame taken at another moment from the same camera can help separate a moving hero from the background. The original hero queue and the recording must match. Row 2 below is an example of a hero in Fly Cam.

    & $lab scout index-a hero-views.json --class hero_6,hero_10,hero_16 --isolated --per-class 3 --limit 9
    & $lab controls index-a hero-views.json reference-views.json --rows 2 --per-view 1
    & $lab sequence background-a reference-views.json match.dem reference.png --match-id 123456 --rows 0

Follow the guided capture steps and verify both batches. Use the source_hash for each shot in its pending receipt as the folder name. The comparison image belongs to the second batch.

    & $lab propose index-a primary-pending/SOURCE_HASH references-pending/REFERENCE_HASH/frame.png suggestion-a --require-clock-proof

ReplayLab checks the two clocks, recorded camera, subject, queue and source identities. Use three distinct captures with the same pose and `--compare path2 path3` to take the median of three differences. Check the reported original difference, shadow-filtered proposals and sensitivity to alternate thresholds. Sharp light, effects, disconnected clothing and changing scenery can mislead every threshold in the same way. Inspect the entire image. A proposal stays outside review decisions. The default preview omits the hint on a severe or combined warning. Read `hint_withheld`, `flags` and the raw components even when `proposal` is null. A withheld hint never means the scene is empty. The references cannot supply labels, even if they look empty.

To check genuinely empty scenes, plan a separate batch. Check the proposed rows before capture. The game can still show an effect, prop, hero or NPC that the index missed.

    & $lab controls index-a hero-views.json empty-views.json --rows 2,5 --empty-views
    & $lab sequence negatives-a empty-views.json match.dem reference.png --match-id 123456 --rows 0
    # Follow the same guided capture procedure.
    & $lab verify-frames negatives-a/sheet.json negatives-pending
    & $lab review index-a negatives-pending negative-draft --npcs --empty-from hero-views.json --split train
    Copy-Item negative-draft/template.json negative-draft/decisions.json
    # Complete a separate visual check at each size before marking a scene empty.
    & $lab review index-a negatives-pending negative-checked --npcs --empty-from hero-views.json --split train --decisions negative-draft/decisions.json --cross-check

The planner declines nearby pickups, active orbs and skulls even when a ray to the origin crosses a wall. A marker or particle can protrude around the corner. A fresh index records `pickup_candidates` in the review evidence. Null indicates the older index did not collect that evidence. A blank list still requires visual inspection.

Confirm that every relevant actor is absent. Leave uncertain scenes on hold. Set `verified_empty_frame`, fill `reviewed_sizes` and mark every actor `not_visible` with a null box only when the image is clear. Empty views require their own clock evidence with the full queue row, a match to the original hero view, and another geometric check. The export writes an empty text file. A missing label file always fails the audit. Keep empty scenes in the same split as the rest of the match. A previous capture or reference cannot be relabeled as an empty view.

### When the hero ID stays the same and the model changes

A replay can still name the original hero during a disguise or a transformation into a rabbit. ReplayLab compares the current model handle with the first nonzero model recorded for the same living pawn, serial, team and hero. It observes changes throughout playback, even between index samples. A return to that first model restores eligibility for review. A new pawn gets its own reference. The hexadecimal model handles are recording evidence, never class names.

Rebuild old indexes into a fresh directory before scouting, checking a queue or reviewing. Collection can recover missing evidence in memory from the verified recording. Look for `hero_model` on living heroes and their projections. An unknown or changed shape stays in the inventory. Normal scouting skips that target and avoids watched changed shapes. Review rejects a positive hero label based on a changed or unknown model, including with projection checks disabled. Hold a scene with an unresolved visible form. Do not remove the actor to make it pass. A clearly visible Ivy Stone Form still has its own exclusion.

For existing reviews, run `recheck` and use `--require-active-play` during export and statistics. The latter checks each recorded hero label against the pawn, hero, team and model at the actual tick while reading the original for victory boundaries. See `verified_hero_models` in the report. A matching handle cannot prove the normal form was present at the beginning, show what was visible, detect every material change, or certify box edges. Visual review still applies.

### Interpret archived Guardian reviews

Guardians are excluded from training. For older research, inspect `guardian_cues` in each frame of `evidence.json`. A lane Guardian can have all 35 rays clear and still appear nearly black under blue light. Inspect the visible armor at the actual export size. If its team is unclear, hold the entire frame.

ReplayLab projects three small regions 1.8, 2.7 and 3.6 metres above the recorded origin. It samples the same 320 and 640 pixel images as export, excluding padding. Each half-open `rect` uses coordinates in the padded square. The radius is the projected width of 25 cm rounded down. A radius below one pixel or a patch crossing the viewport makes the reading unavailable. Each patch reports its median red value minus blue, computed per pixel.

At least two of the three medians must reach +16 for a warm reading or -16 for a cool reading, with no strong opposite patch. This is a review heuristic. `check_color` warns when a reading is weak, mixed, unavailable or inconsistent with the recorded side, or when the body probes are incomplete. Even a consistent reading can come from scenery or an effect. Only the reviewer can mark `visible_team_confirmed`. These measurements never supply a box or approve a frame. Base Guardians and other NPCs have different visual cues and are outside this check.

## Review and export

Use Fly Cam and check the whole image. `verify-frames` saves the original 2560 by 1440 frame and two 16:9 inset previews letterboxed at 320 and 640. The inset removes 128 pixels from each side and 72 from the top and bottom before resizing. It leaves 2304 by 1296 real pixels. New game versions can move overlays.

Set `hud_view` in the decision only after inspection at the requested sizes. Use `full_clear` when the entire original is free of HUD elements, or `inset_clear` when both inset previews are clear. A floating health bar, team marker or other overlay inside the chosen area means hold. Decisions without a HUD review stay out of new replay exports. The older pilot is retained for research.

Always measure boxes in original frame coordinates. Export translates the box and preserves the source rectangle in the audit. Any box crossing the selected boundary holds the frame. Check `held.json` for skipped frames. A cropped subject never produces a new negative.

    & $lab review index-dir pending draft --npcs --locations sites.json --split val
    Copy-Item draft/template.json draft/decisions.json
    # Inspect the frames and edit the copy before the next command.
    & $lab review index-dir pending checked --npcs --locations sites.json --split val --decisions draft/decisions.json --cross-check
    & $lab export checked/reviewed.json review640 --npcs --size 640 --preview --stats --min-train-images 10 --min-train-groups 3
    & $lab stats review640 --min-train-images 10 --min-train-groups 3

Review the camera position as well as the target. A clear ray can start inside a wall and look through its back. The planner and review code test 64 directions from the camera. They flag a location when the first opaque surface shows its back in at least 16 directions and more often than its front. Check `camera_surfaces` in the evidence. A suspect view cannot be accepted, even with a manually supplied decision. This test assumes consistent winding and may miss thin or unmodeled surfaces. Check the full screenshot for clipping.

Use `--cross-check` with decisions for isolated shots. It rejects a missing primary or a strongly projected unaccounted actor, a completely blocked label and boxes far from the actor's projected pivot. The tolerance is one projected metre capped at 18% of the image width. The check is conservative. If projection and pixels disagree, hold the image for investigation. It cannot certify tight edges or find every missing object.

Use the appropriate split and a fresh destination every time. Keep every view of one match in one split. The optional locations reference must be the same at review and approval. To combine multiple manifests, repeat `--add other/reviewed.json`. Omit `--npcs` at each stage for a hero-only experiment. A hero-only review cannot authorize a joint export.

* Inspect each source at native resolution and the intended training sizes. Check actors outside the geometry shortlist too. Specify each visible box as [left, top, right, bottom] in native pixels with exclusive right and bottom edges. Include the visible silhouette and carried equipment. Exclude shadows, trails, UI and unrelated effects.
* Keep all actor IDs, role strings and hashes intact. Mark heroes, distinct neutral types and shared-team objects `visible`. Mark split-team NPCs `visible_team_confirmed` only if a real team cue survives at the target size. A source actor can have a team suffix even if the detector class is shared. See visual_classes in evidence.json.
* Use `not_visible` with null bounds only after checking the scene. The `stone_form` exception is exclusive to Ivy. A positive health value can survive after the entity leaves the replay stream. Never infer an object from a stale record, nor mark an uncertain frame empty.
* Set `verified_full_frame`, confirm `hud_view` and list the actual `reviewed_sizes`, such as [320, 640], only after all objects are resolved. Leave any uncertain frame on hold. The proposal command can compare a later fixed-camera background, but a proposal cannot approve a box. A manual decision records the reviewer’s judgment. Use independent checks for accuracy.

For many reviewed batches, save an ordered UTF-8 JSON array of manifest paths as `sources.json`. Use a file list to avoid command-line length limits. Relative names start in the directory containing the list. Only include reviewed batches you chose. Leave out superseded reviews and research views.

    ["round-01/reviewed.json", "round-02/reviewed.json"]

    & $lab export sources.json review640 --manifest-list --npcs --size 640 --preview --stats --require-clock-proof

This uses the same exporter and checks as separate `--add` options. Extra options are appended after the list. A missing, empty or repeated manifest path stops the export. Keep the list beside your original evidence.

## Inspection without training

For a replay-only verification set, add `--require-clock-proof` to both `export` and `stats`. Export checks the pending capture receipt against the approved review, source image, replay, clocks and camera. The statistics command validates the stored record. Keep the original files for a full re-export. This mode rejects manually entered clocks and synthetic frames. In mixed diagnostics, review the separate clock counts in the per-class rows and the overall capture sources before interpreting totals. The CSV and JSON also show the number of additional clock-verified training images and matches needed per class. These counts ignore manual-only captures and renders even in a mixed export.

Use the same `--require-clock-proof` switch with `collect`, `fetch --fill-from` or `scout --gaps` to reject a diagnostic dataset before using it to plan new coverage. You may still reserve a mixed set to keep its matches out of a new round.

A normal export has no preview directory. Use `--preview` to draw copies in `previews/<split>`. The renderer reads the written YOLO text, then draws a class-specific color, readable class name and bounding box. Keep these copies outside every image list. The only image roots in data.yaml are under images. The names in classes.json and data.yaml are the stable keys. The local YAML contains the absolute export path.

Use `--elevation` to change the physical camera position before aiming, in whole degrees from -45 through 65. Positive values look down. Use `--min-depth-m` and `--max-depth-m` to restrict the planned subject depth in metres along the final camera axis. The off-axis angle, occlusion and animation still affect apparent size. An impossible range produces no eligible views. These options are for targeted scout rounds, for example after finding near-identical views.

    & $lab scout index-dir overhead.json --class neutral_barrel_01 --elevation 40 --min-depth-m 5 --varied --isolated --limit 3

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

### Recheck earlier decisions after a camera or parser change

    & $lab recheck sources.json audit.json --locations static-positions-v1.json

Use the same ordered manifest list as a joint export. Keep the original local
recordings, images, clock receipts and signed-off decisions. ReplayLab reads
each recording again at the requested ticks, verifies the source and build,
and checks the decisions against current actor identities, match timing,
camera geometry and projections. Omit `--locations` to skip the additional
comparison with a fixed objective survey.

Inspect `unboxed_candidates` for nearby actors, blocked edge probes and partial
sightlines below the automatic hold threshold. Each entry gives the actor ID,
previous decision and any projected location in the original image. Check
the actual pixels before deciding if a label is missing. A held frame has
a separate reason and a null candidate list. The report counts other frames
with at least one candidate in `frames_with_unboxed_candidates`.

After a complete pass the new report lists the frames in source order. A hold
gives a nonzero exit and a reason. Missing or inconsistent source evidence can
stop the pass before a report is written. Existing files are never replaced.
Review the pixels separately at both sizes. Passing these checks cannot prove
visibility, the exact box boundary or the absence of an unlabelled actor.

### Review class cues without the preview labels

Use a separate folder for a visual check. The default tests the training split and only classes with absolute team labels. Optional scopes are teams, heroes, units and all. Use the same class map as the export. An example with a small limit follows.

    & $lab lineup review640 blind640 --scope teams --split train --per-class 6 --require-clock-proof
    & $lab lineup review640 blind640 --responses blind640/responses.csv

The first command verifies the export and saves unaltered crops, with no class names, under crops/. They use the actual letterboxed image and the same rounding as the YOLO preview. The selection favors multiple recordings per class. It excludes the test split and shuffles the order reproducibly at each size. Fill guess in responses.csv with a class key from classes.json or unclear. The second command rechecks the export and crop pixels before reporting disagreements and uncertain cases by class, frame and actor. Use the response from an independent reviewer when measuring agreement. A reviewer who knows the source can remember an earlier shot.

A clear result deserves a full-frame check for missing actors and incorrect box boundaries. An uncertain result is a reason to hold the frame for another look. Scoring never changes an export. Labels can still depend on background inside the crop. These checks do not measure detector accuracy.

### Redraw full frames without seeing the export boxes

Use `remeasure` to look for missing labels, extra boxes and wrong edges on a repeatable sample. For a meaningful independent check, give a second reviewer only frames/, the blank responses.csv and, for identity review, the list of class keys. Never show them the previews before they answer. A repeated check by the original reviewer can reveal problems but cannot establish independent agreement.

    & $lab remeasure review640 second-look --limit 24 --split both --seed 19 --boxes-only --require-clock-proof
    Copy-Item second-look/responses.csv second-look/answer.csv
    # Fill in the answers. Leave the frames unchanged.
    & $lab remeasure review640 second-look --responses second-look/answer.csv --require-clock-proof

The exported PNGs are shuffled with a seed and sampled across source groups. This includes negative frames when selected. The test split stays excluded. Use a fresh folder at each scale. The full square image includes the padding. Measure from the top left with integer pixel edges, excluding the right and bottom edge. For each visible object repeat the sample ID on a separate row. Use `object` with `--boxes-only`. Omit that flag on creation for identity review and supply the actual class key. Enter one `empty` or `unclear` row with four blank coordinates for a negative or an uncertain frame. Never convert an uncertainty to a negative. Example rows for a geometry review follow.

    sample,class,left,top,right,bottom
    sample1,object,16,134,85,224
    sample1,object,86,158,177,241
    sample2,empty,,,,
    sample3,unclear,,,,

Replace the example IDs with the sample IDs already in the sheet. The grader rechecks the export, selected frames and saved review settings. It matches boxes one to one with an intersection over union of at least 0.90 by default. Choose a different `--min-iou` when creating a review. The stored setting applies when scoring. With class keys, a pair also has to agree on class. Inspect both annotations if there is any unmatched box on either side. An edge disagreement can produce two unmatched boxes. The two versions can both be wrong. Inspect the original at native resolution, especially thin weapons, crowns, flames, motion trails and objects behind walls. If there is still doubt, hold that whole frame for re-export. The grader never edits labels or authorizes automatic acceptance.

A reviewer who sees an object but cannot identify it can put `?` in the class column alongside four coordinates on a class sheet. Keep any other boxes in that frame. Use `unclear` alone when the shape or count cannot be assessed. Only use `empty` when the entire scene has no eligible objects. A boxes-only sheet still takes `object`.

The main score skips frames with an unknown name. The separate `comparison` counts geometry matches on all measured frames, including objects marked `?`. It also reports count differences and compares class lists with repetitions. Matching lists alone can hide a swap, so check `same_geometry_different_labels` for frames where all boxes match geometrically but no full assignment respects the names. A completely unclear scene contributes no counts, boxes or classes to either comparison.

The `classes_by_split` section separates training and validation. Under `by_export_class`, every sampled box contributes once to `boxes` and once to a category. A fully unclear frame puts its exported boxes in `skipped`. A box with no assigned geometry partner goes into `unmatched`. A matched pair with another possible partner on either side goes into `ambiguous`, even when the class names resolve a tie in the main score. Only a unique link can count toward `same`, `different` by answer, `unknown` for `?` or `geometry_only` for a boxes-only review. Inspect `unmatched_answers` separately. A poor overlap can leave entries on both sides. These counts describe the selected review and never change the grade or the labels.

In each detail, `edge_delta_px` gives the review edge minus the exported edge in pixels, ordered left, top, right, bottom. When exactly one unmatched box remains on each side and they overlap, `inspect_overlap` shows their shifts for inspection. This is a lead for visual review. It adds no match, does not identify a ground truth and never changes the dataset.

### Check for visually repeated scenes and objects

    & $lab similar review640 overlap-check --require-clock-proof --preview

The command verifies the export, including its labels and split assignments, before comparing train and validation images. It omits test images from similarity selection. It compares unpadded scenes with scenes, and actual exported YOLO crops with crops from other images, across and within classes. It includes empty frames. The optional paired images show clean pixels without caption or outline.

The two gates default to a mean absolute difference of at most 9 RGB levels at 16 by 16 and at most 18 changed bits of a 64-bit horizontal difference hash on luminance. Adjust with `--max-mae` and `--max-bits`. Search bounds are conservative. The exact gates still run on candidate pairs. These settings are diagnostics and can miss pose changes, motion, lighting differences, and nearly identical shapes with different backgrounds. Dark or low-detail crops can be false matches.

Read similar.json before deciding which scenes to keep. Counts include all qualifying pairs, even if an image occurs many times. The report retains up to 48 examples per section by default, configurable with `--limit`. Pairs that cross splits come first, then disagreements in class lists, then closest RGB matches. An intentional occupied and empty camera comparison can appear here. A visually static objective can recur even in separate recordings. Keep source groups intact, inspect any conflicting crops at native size, and rerun after excluding or replacing a whole scene. The command never changes assignments or labels.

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

For a new joint hero and NPC round, take the `queue`, `index`, and `replay` fields from the same entry in `collection.json`. The queue filename is relative to the round folder. Confirm the paused match independently and pass the listed index to `sequence --check-index`. Both kinds of subject now use the same check for unobstructed primary samples. The original hero-only collector has no NPC index for this check.

When a joint index lacks match boundaries or appearance history, the collector reads the recording to recover them. For selected recordings only, it writes the enriched copy under `review-index-<match>` inside the new round. Use that directory for preflight and review. The original library and its verification files stay unchanged. Regenerate older mixed queues that lack the index digest.

Use `--reserve-match 123456,234567` to hold out whole recordings before they have any reviewed frames. These match numbers join the exclusions saved by `--after`. The current round never inspects reserved games to select images. A supplemental index must come from an eligible match.

The planner writes pending_by_npc and open_npc_classes alongside the hero totals in collection.json. A round with no new proposals can still have open NPC classes. Use scout on a different indexed recording to investigate unfilled targets or to inspect crowded views outside the isolated sample. Count goals are sampling aids. Check visual legibility, source sides and the independent validation set separately.

For a joint round with `--unit-views`, look at `available_npcs_before` and `available_npcs_after`. Each open class shows eligible recordings containing a possible example and how many have no previous proposal for that class. `no_indexed_npc_source` lists classes with no suitable actor in the inspected recordings. `unfilled_npcs_this_round` also includes deferred classes and views rejected during camera checks. A zero count can reflect the selected matches or sampling interval. A definition in the installation does not establish that the object appears in this version of the map.

### Check neutral supply against the installed map

    & $lab collect review640 round-with-spawns --image-goal 10 --group-goal 3 --require-clock-proof --unit-views 4 --map-spawns --varied --limit 8

With `--map-spawns` the planner extracts the current map's entity files into a temporary directory, validates the map build and neutral spawn types, and records the file digests and raw and visual counts in `collection.json`. A static spawn count is neither a count of rendered actors nor a prediction of which camp is currently alive. Unknown, changed or repeated spawn data stops that scan.

A neutral identity without a listed spawn, reviewed training images or eligible indexed recordings stays in the class ledger and deficit report. It does not consume a dedicated download slot. The report lists these identities under `without_static_or_training_source_before`. A matching runtime observation in an eligible recording takes precedence over static absence. Reserved, validation and test images cannot establish this training supply. Dynamic summons, shared rats and heroes are outside the static absence check. Recheck after a map or game update.
