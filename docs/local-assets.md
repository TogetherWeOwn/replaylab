# Preparing local game data

ReplayLab reads the installed game and verified recordings. These commands do not start a match, send input to the game, load its libraries or produce training labels.

## Start with the installed build

Run this from a release checkout on Windows. The Steam update must be complete. Set REPLAYLAB_VRF to the installed Source2Viewer-CLI executable if autodetection fails. REPLAYLAB_HOME selects the local data directory.

```powershell
$lab = '.\target\release\replaylab.exe'
& $lab doctor
& $lab prepare
```

Run **prepare** again after an update. One command prepares Midtown and its visibility BVH, hero and unit definitions, the package inventory, animation graphs, skeletons, clip metadata, packed keyframes and the selected actors. It checks the source again before publishing the map. A completed actor has its own receipt. A repeat checks every file digest and reuses intact exports, including after an interruption. If a model fails validation, a successful replacement leaves the old folder under a separate damaged directory. Resolve extraction warnings before relying on the affected material or animation.

Use **prepare --extract-only** to stop after staging map inputs on a fresh build. A later **prepare** resumes from verified inputs. An already prepared build can take the reuse path.

Separate studies can read the same verified inventory and models concurrently. Use different output directories. A scan or repair needs exclusive access. If the cache is busy, finish that operation and rerun the study. A repair rechecks the affected inputs after acquiring the lock.

The following commands inspect parts of the same preparation separately.

```powershell
$index = & $lab content | ConvertFrom-Json
$index
$actors = & $lab actors | ConvertFrom-Json
$roster = Get-Content -Raw $actors.actors | ConvertFrom-Json
$roster.classes
$roster.ability_models
```

- **content** scans the active installation on the first run. A repeat checks the sealed catalog against the build, extractor, package sizes and write times and the recorded hashes of executables, libraries and game definitions. Run **content --verify** to check every indexed payload again, even if those inputs appear unchanged. Loose files outside this set are summarized by extension at scan time. The scan does not interpret their contents.
- **entries.jsonl** records each package path, data location, size, CRC, compiled block names and declared references. Multiple archives can contain the same name. An unresolved reference means there is no exact matching name. Some references are optional.
- **graphs.json** preserves graph-specific node and resource order. The list includes child graphs, variants and empty assignments. **animation.json** contains the clip and skeleton inventory with bone hierarchies, reference transforms and sparse bone masks. Repeated bone names, unknown bones and empty weight lists remain as authored. A resource slot in one graph is local to that graph.
- **actors** exports one record per distinct selected model, including ability forms. The returned manifest maps class keys and ability definitions to asset names and names to resource IDs. Each model folder has a model.json record of its assets, warnings, dependencies and mesh layout. Ability forms do not add classes. Physical hitboxes are recorded separately from visual extents.

## Keep a recording usable across updates

Import an uncompressed recording using its matching installed client or a previously prepared build. This copies the recording into the library and parses the match identity from the file. The original stays in place. The default library budget is 12 GiB. Adjust **--budget-gib** for a larger library. An identical verified recording is safe to import again. A different recording or a damaged receipt under the same ID stops the import and leaves that directory untouched.

```powershell
& $lab import-replay 'D:\Recordings\159057119.dem'
$prepared = (Get-Content -Raw (Join-Path $env:REPLAYLAB_HOME 'current')).Trim()
$prepared
```

In this example **REPLAYLAB_HOME** points to your prepared data folder. Save the printed name with the recording before the next update. Keep the complete ReplayLab home together, including **build.lock**, the lock files in **actors**, **content** and **units**, the content inventory, models, unit catalogs, map generation and replay library. The locks let readers coordinate with a rebuild. If one is missing, use the intact prepared folder. A map folder alone is insufficient.

By default, **import-replay**, **fight-study**, **motion** and **motion-batch** verify the installed client and reject a mismatched recording. For an older recording, add **--prepared** with the generation saved before the update. A first import needs no previous receipt. Import it before studying it. This reads the corresponding generation without using Steam or the extractor. It does not repair files, select a different generation or change **current**. The argument must be a name of the form **build-<build>-<generation>** under the same ReplayLab home.

```powershell
& $lab import-replay 'D:\Recordings\159057119.dem' --prepared $prepared
& $lab fight-study 159057119 .\archive --prepared $prepared --align-poses --with-bystanders
& $lab motion-batch .\archive\plan.json .\archive-motion.json --prepared $prepared --measure
& $lab motion 159057119 3331 973 .\archive-unit.json --ticks 9602 --prepared $prepared --measure
```

## Study a fight from a single recording

After importing match **159057119**, use the matching client for the following examples or append **--prepared $prepared** to each study command.

```powershell
& $lab fight-study 159057119 .\fight-at-response
Get-Content -Raw .\fight-at-response\study.json | ConvertFrom-Json
& $lab fight-study 159057119 .\fight-one-tick-earlier --lead-ticks 1
& $lab fight-study 159057119 .\fight-paired --align-poses
& $lab fight-study 159057119 .\fight-crowd --align-poses --with-bystanders
```

With a fresh data directory the first study prepares missing local assets. A later study reuses verified files. Give every study a new output directory. The command stages its results and only publishes the directory after validating the inputs and completing all four reports.

Each exchange begins with a bullet hit that cost a neutral health. The same neutral has to hurt the same hero within 128 ticks. ReplayLab checks both participants by their entity and serial at the shot, study tick and response. By default the study tick is the response. A positive lead moves the entire camera and both actors earlier, never before the hero's shot. An actor can have old animation data on one tick and fresh data on the next. Inspect the other tick independently. Combining data from different clocks can move a limb or shift an outline.

Use **--align-poses** when both actors need a shared animation tick. The planner tries the response first. If an animation is one tick old, it checks that the stored instructions carried over unchanged and that both actors have fresh records at the preceding tick. It then plans that earlier view from scratch. Schema 2 counts these choices in **alignment.response**, **alignment.one_tick_earlier** and **alignment.held** before selecting cameras. A valid clock can still lack a usable camera or measurable pose. This option and **--lead-ticks** are mutually exclusive. Fixed timing retains schema 1.

Each aligned view records **bystanders** with their entity number and serial, class, number of clear rays and flags for edge checks, transitions, surface types and class scope. **other_candidates** counts only those with a clear ray. An edge check can reveal a hand or tip even when no main body ray succeeds.

The default motion plan covers the two fighters. Add **--with-bystanders** to an aligned study to measure every in-scope bystander outside a transition, including edge candidates. ReplayLab collects distinct actors across the cameras at each tick and projects those same actors into every view at that tick. A different angle can reveal a creature that the first camera's body rays missed. Schema 3 records this choice as **selection**. Actors outside the chosen classes and those in transition remain in the view report as possible obstructions. Even an empty list cannot establish an empty scene.

- **exchanges.json** lists recorded exchanges. **views.json** lists selected free cameras in nine interior positions and at each of the four edges of the HUD-free area. Some positions fail the geometry or separation checks.
- **plan.json** contains distinct camera requests and actor ticks for **motion-batch**. **motion.json** records each sample or its hold reason, mesh measurements and projected sightlines.
- **study.json** records the source build, recording digest, counts, viewport and hashes of the other files. The views are numerical camera plans. Producing a training frame still requires the image and a complete check of all visible eligible actors, including bystanders.

### Check all angles for additional actors

New schema 3 studies include a **cross_view** section in **study.json**. For an existing schema 3 study, run the following command against its directory. It verifies all four hashes, the plan, actor identities and both recording clocks. It reads no game files. An existing output path is never replaced.

```powershell
& $lab fight-review .\fight-crowd .\additional-actors.json
$review = Get-Content -Raw .\additional-actors.json | ConvertFrom-Json
$review.cross_view.review | Select-Object -First 3
```

Each entry identifies the zero-based **view** in **views.json**, the camera and the actors found by other angles at the same tick. The report retains an actor when at least one sampled point clears the map and the initial view omitted that actor. **additional_projections** counts appearances across views. Several appearances can belong to one actor.

**front_samples** is unknown if any selected actor could not be measured in this camera. An actor outside the inset with a verified empty footprint contributes zero samples. The clear sample centers describe a sparse grid. They cannot establish an object's precise outline. An empty review can still miss a participant absent from every camera's watch list. Never treat it as proof of a negative frame.

### Pick free-camera views for capture

Use the study made with **--align-poses --with-bystanders**. These commands create two independent proposals. Each needs a fresh output name.

```powershell
& $lab fight-queue .\fight-crowd .\views.json
& $lab fight-queue .\fight-crowd .\edges.json --edges-only --per-zone 3 --min-gap 128 --pause-after 2
```

The first requests one encounter in each of 13 zones. Zones 0 through 8 form a three-by-three grid in reading order. Zones 9 through 12 cover the left, right, top and bottom edges of the HUD-free crop. An edge request needs the neutral mesh to cross that side, the clipped mesh to touch it and a front sample in the outermost four-pixel column or row. The second command requests up to three encounters per edge.

Both participants need a positive sample count in front of the measured actors. Each row lists **held_peers**, **additional_actors** and **uncertain_map_samples**. Held peers make the depth comparison partial. A positive sample count can still come from a small fragment or an actor hidden by effects. The queue is for inspection and cannot certify a label.

Each pass takes at most one view per zone, starting with the zones with fewer distinct ticks available. It favors less represented neutral classes, then complete depth comparisons, fewer additional actors, clearer map evidence, fewer bystanders and stronger support for the smaller participant. Ties use the original view index. Requests are sorted by tick. Check **zones** for shortfalls. A sparse recording may leave some zones empty.

**--per-zone** accepts 1 through 32. **--min-gap** defaults to one tick and applies to the study ticks, including any you pass to **--exclude-ticks** as a comma-separated list. For example, to keep a second queue away from a first one, add the first queue's **rows[].comparison.tick** values to the exclusions.

**--pause-after** adds 0 through 128 ticks to both requested clocks. It defaults to zero. The example tests a two-tick delay seen on selected recordings. **comparison** retains the original actor IDs, view and clocks. Verify the actual paused ticks and camera position before evaluating the frame.

The queue contains numeric free-camera requests and a digest of the study. It works with **readout** and **sequence** on a matching installed build. Creating it sends no game input. Use a paused recording with the correct match number. Keep HUD and player-perspective frames out of the dataset.

### Check breakable objects before choosing a camera

A destructible prop can hide a subject even when every ray clears the map. Add **--check-breakables** to measure standard replay breakables at the camera tick. This is an offline diagnostic. It does not launch the game, change the class list or write training labels.

```powershell
& $lab fight-study 159690557 .\prop-study --align-poses --with-bystanders --verify-repeats --check-breakables
& $lab fight-queue .\prop-study .\prop-views.json --per-zone 1 --min-gap 128 --pause-after 2
```

The first command uses the matching installation and extracts missing models into the versioned model cache. Keep that cache with the prepared data. **--prepared** reads only the named generation and its associated resources. If a model is missing from the cache, prepare it with a matching installation. A newer installation cannot supply a missing model for an older study.

**fight-queue** uses front samples that remain after map, measured actor and prop tests. A subject needs at least one such sample. An edge request needs one on the requested side. A partially covered subject can still qualify. The reported counts omit held peers. The original measurements remain available in **motion.json**.

To remeasure a saved camera plan or check images collected with an older queue, use new output names.

```powershell
& $lab motion-batch .\fight-crowd\plan.json .\props.json --measure --check-breakables
& $lab verify-frames .\sheet.json .\observed-props --fight-study .\fight-crowd --check-breakables --compare-neutral-lag 6
```

Use a plan with map sightlines and cameras. A study with prop checking carries that choice into **verify-frames** automatically. In an optional timing comparison only the neutral pose moves to the earlier tick. Props stay on the original camera clock.

**breakables.frames** records the active instances, held identities, inactive count and count of separate subclasses for each study tick. The model records include the game resource, geometry digest, mesh mask and detail selection. In **breakable_sightlines**, **intercepted_samples** counts map-clear rays hitting a prop before the subject. **first_hits** assigns each intercepted ray once, to the nearest prop. **intercepted_front_samples** counts only those rays that were also in front of other measured actors. Use **remaining_front_samples** for the combined count. Adding actor and prop losses would count some rays twice.

This pass treats the selected full-detail mesh as opaque and double-sided. A **bind_pose** hit uses the resting mesh of a skinned model. Unsupported parent transforms or effects leave a held record. Separate breakable subclasses, other moving objects, particles and changes between replay updates can still affect the picture. The sample centers describe evidence for review. They cannot establish a visible box or an empty scene on their own.

## Inspect a recording

Use a verified recording for the same client. Supply both the entity index and the serial, as the same index may be reused during a match. Keep a fresh output path for each report. These examples use match 159057119 from client 6938.

```powershell
$ticks = (9570..9610) -join ','
& $lab motion 159057119 3331 973 .\neutral.json --ticks $ticks
```

To sample several actors in a single pass, save the following as plan.json.

```json
{
  "match_id": 159057119,
  "actors": [
    {"entity": 3331, "serial": 973, "ticks": [9578, 9602]},
    {"entity": 96, "serial": 134, "ticks": [9578, 9602]}
  ]
}
```

```powershell
& $lab motion-batch .\plan.json .\fight.json
```

Each row is an end-of-tick sample. The assets key joins the sample to an installed model and graph. The raw topology and dynamic byte arrays are preserved. The diagnostic rejects unsupported algorithms, incomplete samples, inactive actors, duplicate requests and changes to recording identity. Keep unresolved samples out of training, including negative frames.

For the verified animation library shared by clients 6938 and 6950, **inferred_tasks** describes the observed dependency structure of version 3 recipes. Each input refers to a previous task by zero-based index. **resource_slots** gives the inferred dictionary of the recorded graph, including nested graphs. Some slots may point to unresolved names. Unknown task layouts leave the interpretation empty.

**playback** contains the inferred clip inputs, unsigned 16-bit phase, nominal time, 8-bit blend weights and mask operations. The source clip duration is printed with limited precision. For a mesh measurement the phase selects a fraction of the interval from the first source keyframe to the last. Bit offsets start after the leading four bytes. A shorter sequence can leave stale bytes at the end of the buffer. Playback is withheld when the animation library changes, the graph stops updating, the leading word differs from the network tick, a required resource fails to resolve or the graph context is unsupported. See **playback_hold**. A current timestamp alone cannot establish that the camera saw this pose.

### Use the recorded cameras

A **verify-frames** sheet lists the calibration image, uncompressed recording and match number. Each shot references the original queue, a zero-based row, the console before the forward step, the console after arrival with the camera readback and the clean image. Keep the queue exactly as written. Paths in the sheet can be relative to the sheet.

```json
{
  "reference": "calibration.png",
  "replay": "159579780.dem",
  "match_id": 159579780,
  "shots": [
    {"queue":"views.json","row":0,"before":"start.png","arrived":"arrival.png","image":"clean.png"}
  ]
}
```

```powershell
& $lab verify-frames .\sheet.json .\observed --fight-study .\fight-crowd
```

With **--fight-study**, use a single original **fight-queue** from that study. The sheet can cover a subset of its rows. Add **--prepared** with the generation name for offline use. The matching recording must already be in the ReplayLab library. The command regenerates the selection from the verified study and checks its file digest against each capture. It measures each camera at the position and angles the game reported. The actors come from every eligible view at the original study tick. The optional pause offset changes when playback stops. It never advances the measured actors. The check for repeated recipes follows the source study.

The output includes **motion-plan.json**, **motion.json** and their hashes in **receipt.json**. A failed comparison leaves the destination unpublished. Captures remain pending pixel review. Without **--fight-study**, verification still checks the recording in the sheet and the matching installed client or saved generation. It needs no copy of that recording in the library.

Add **--compare-neutral-lag 6** to write a second measurement of each hero and neutral. This value means six ticks before the study pose. With a pause offset of two, the hero and both positions use the pose two ticks before the pause, and the neutral animation uses the pose eight ticks before the pause.

```powershell
& $lab verify-frames .\sheet.json .\observed-and-control --fight-study .\fight-crowd --compare-neutral-lag 6
```

**timing-plan.json** and **timing.json** omit all bystanders and use fresh recipes. Their hashes appear under **measurements.pair_control** in the receipt. Use this pair to test image alignment only. **motion.json** still covers the full set of selected actors with the study's original timing and repeat policy. Missing history, a discontinuity in the neutral's graph or a history tick that is also a requested camera tick can block the comparison. Use separate sheets for conflicting camera ticks. A held pose remains unresolved.

### Check a one-tick animation repeat

```powershell
& $lab fight-study 159579780 .\crowd-repeats --align-poses --with-bystanders --verify-repeats
& $lab fight-review .\crowd-repeats .\repeat-review.json
& $lab fight-queue .\crowd-repeats .\repeat-edges.json --edges-only --per-zone 3 --min-gap 128 --pause-after 2
```

Some lane troopers and small neutral creatures keep the same animation while moving or turning. **--verify-repeats** asks ReplayLab to examine the preceding replay tick in the same pass. Both samples must refer to the same live entity and serial. Both clocks must advance by exactly one tick. The preceding stamp must be current at that tick. The model, mesh selection, graph, interpolation state, topology and every animation byte must agree. Missing history, disabled graph updates and stale data from two or more ticks ago keep the normal hold. Later checks can still reject the pose.

The flag leaves the cameras and encounter selection unchanged. It produces study schema 4 and motion schema 9. In the motion report, **repeated_from** gives the earlier tick and engine clock. The row preserves the current transform, the recorded stamp and the difference between that stamp and the current network clock. The earlier origin and rotation are never substituted. The timing check explains the data in the recording. It cannot certify which pose appears in an image.

In a **motion-batch** plan the same option is **"verify_repeats": true**. Use **--measure** and omit **neutral_pose_lag**. The default continues to hold mismatched stamps. For a comparison, use the same recording and prepared data for both runs and compare their **motion.json** files.

### Check stationary neutral creatures

A replay can preserve the last animation recipe of a neutral creature after it stops sending graph updates. To test that pose, use the same camera plan twice. Use a new output name for each run.

```powershell
& $lab motion-batch .\crowd-repeats\plan.json .\standard.json --measure
& $lab motion-batch .\crowd-repeats\plan.json .\stationary.json --measure --verify-idle
```

The second command checks the creature from its last fresh animation through the requested tick in one pass. The demo and network clocks must advance together, one tick at a time. Updates must switch off immediately after the fresh recipe. If the plan also sets **verify_repeats** to true, a single verified repeat can precede the switch. In that case **idle_from.repeated_at** gives the extra enabled tick and network clock.

The actor must stay in the stream with the same identity, positive health, body transform, mesh selection, graph state and animation bytes. Even a turn on the repeated tick blocks this check. A missing tick or a change that later reverses breaks the chain. The normal pose and camera checks still apply.

Look for **verify_idle** in motion schema 11 and **idle_from** on each supported history. The row retains the current body, clocks and disabled update flag. The source gives the earlier demo tick and network stamp. Compare **measurement** with the corresponding source pose and **projections** with the original camera report. An additional creature can change the measured visibility of another actor.

Use **--verify-idle** only with **motion-batch --measure**. It works alongside the optional one-tick repeat and breakable checks. Omit **neutral_pose_lag**. The option stays out of camera selection, capture verification and label export. A continuous replay history alone cannot establish what the game rendered.

### Rule out actors beyond the camera

For a plan with cameras and **map_sightlines** enabled, run the following comparison.

```powershell
& $lab motion-batch .\crowd-repeats\plan.json .\view-bounds.json --measure --verify-idle --check-frustum
```

With **--check-frustum**, motion schema 12 tests a failed depth projection against the posed bounds of every selected mesh. The report can record **outside_inset** only when a single plane separates all those bounds from the visible crop by more than one game unit. Its fields give the plane, minimum clearance in game units and number of meshes. In this case **no_area_in_inset** has zero samples and no box. The actor can no longer make another actor's depth comparison uncertain.

If a box could cross the visible region, the depth hold stays. A missing pose stays unresolved. This check also works without **--verify-idle**. It only rules out geometry for this camera. It cannot certify an empty training frame or exclude particles, unmeasured actors and other effects.

### Check views before looking for empty scenes

Run a measured camera plan with map sightlines and breakable checks. Use new file names.

```powershell
& $lab motion-batch .\crowd-repeats\plan.json .\measured-views.json --measure --verify-idle --check-frustum --check-breakables
& $lab view-audit .\measured-views.json .\view-review.json
```

**view-audit** reads an existing single-clock report from schemas 10 to 12. It runs offline with no game, model or map files. Each row gives the camera index, replay tick and engine tick. The report includes the hash of the input and writes no labels.

A front sample is a point on a selected actor that cleared the map, the other measured actors and the tested breakables. Check **held** first. When a pose or projection is missing, any front samples only describe the actors that could be measured. **outside** counts actors outside the crop. **unsampled** counts projected shapes the four-pixel grid missed.

Each camera has a **review** list. It names each selected actor without a front sample by entity and serial, except actors known to be outside the crop. **held** means evidence is missing. **unsampled** means the grid missed the shape. **no_front** counts where samples stopped. Check the list even in busy scenes. **supported_with_uncertain_peer** counts views where one actor has front samples and another has only unresolved or obstructed samples, including at least one uncertain map ray.

The **surface_bits** key decodes the combined mask for each actor. A set bit means a ray encountered that material group. Even blocked rays can contribute bits. The mask alone cannot tell you what was visible.

**Zero front samples cannot establish an empty scene.** Look for uncertain map surfaces, breakable hits, tied depths, missing poses and small objects between samples. These reasons can overlap. A sheet of glass can leave a target visible in the screenshot even if every ray is uncertain. Actors omitted from the plan are outside the check. Keep these views out of automatic negative labels.

### Find another camera at the same instant

Use the **prop-study** made with aligned poses, eligible bystanders and breakable checks above. Measure its complete plan. Add **--prepared** with the matching generation to **motion-batch** when working offline.

```powershell
& $lab motion-batch .\prop-study\plan.json .\angles.json --measure --verify-idle --check-frustum
& $lab view-audit .\angles.json .\angle-review.json --study .\prop-study
```

**--study** writes a schema 2 report with the study digest and an **alternates** list. Without this option the schema 1 format stays unchanged. Use the same demo, actor identities, clocks, camera order, map, models, animation inputs and breakables as the study. A plan for a subset of cameras cannot supply this comparison.

Each entry gives the original camera index. An actor is an entity number paired with its serial. If no actor has a front sample, the command looks for the original hero and creature. If some actors have front samples, it looks for the other actors with no front samples and unresolved map rays. It skips candidates with held projections or different clocks. **alternate** is null when no other camera recovers any required actor.

The first choice recovers all required actors while keeping all previously supported actors when possible. Check **missing** for targets still absent and **lost** for actors lost by changing the angle. A wider view can recover more actors yet leave each actor very small. **minimum_samples** gives the smallest front sample count among recovered actors. Review uncertainty and clipping before using a pose. These suggestions do not move the camera, prove a subject is visible or generate labels.

### Measure replay samples

```powershell
& $lab motion 159057119 3331 973 .\counterattack.json --ticks 9578,9580,9602 --measure
& $lab motion-batch .\plan.json .\fight-measured.json --measure
```

With **--measure**, supported rows include joint transforms stored in column-major order, selected mesh bounds and vertex displacement from the rest pose. All use the glTF scene coordinate system. Read **measurement_hold** for each unsupported row. **pose_reconstructed** stays false until a final in-game pose has been established.

Use motion schema 7 or later. Older measurements applied some clip offsets in the exported model's reference frame. That can move a foot by metres. Regenerate those reports. Current measurements use the packed clip tracks in **tracks.bin**, with metadata and offsets in **animation.json**. Keep the matching content directory and hashes together.

The solver samples keyframes on the original animation skeleton. It handles local interpolation, additive layers, masked overlays and rotations blended in model space. It can start a delta at zero and apply supported head turns, arm or leg targets and attachment adjustments in task order. Each mask selects and combines bone weights from that skeleton. A missing bone, conflicting authored weights, unknown action or incompatible input holds the sample. A pose made entirely of deltas cannot stand on its own.

A cache write passes its input through unchanged. A cache read depends on prior animation state that a single tick does not establish. ReplayLab holds those samples.

**measurement.binding** counts source bones mapped into the skin. Unmapped model joints keep their local rest transform relative to their moving parent. **limb_distances** measures the reach when that step runs. A later step can move the limb again. The solver does not simulate cloth or certify the final rendered shape. Keep using the actual game images as an independent test.

The example at tick 9578 uses two inputs, deployment and idle. Tick 9580 includes an extra adjustment. Tick 9602 has one melee clip. The examples exercise three different decisions in the same recorded encounter.

### Compare numeric camera views

Save this example as views.json and run **motion-batch views.json views-result.json --measure**. Both poses here come from fly-camera captures at the same tick. The numbers in each pose are the camera origin, pitch, yaw and roll. The cameras are supplied by the caller. The recording establishes timing and actor placement but cannot authenticate an arbitrary camera pose.

```json
{
  "match_id": 159057119,
  "actors": [{"entity": 3340, "serial": 975, "ticks": [17293]}],
  "cameras": [
    {"tick": 17293, "engine": 20098, "pose": [-6831.53125, -1069.21875, 330.71875, 12, 157.5, 0]},
    {"tick": 17293, "engine": 20098, "pose": [-7313.46875, -1289.21875, 336.375, 0, 26, 0]}
  ]
}
```

The camera must match both demo and network ticks. Use the same calibrated 2560 × 1440 lens and zero roll. The projection uses the actor's scale, yaw and root position. Unresolved parenting, nonzero bone offsets, missing scale or unsupported tilt prevent placement. A near-plane crossing withholds the projection. No neighboring pose is substituted.

For each measured actor at a requested tick, **projections** lists the bounds of the indexed triangles. **unbounded_xyxy** can extend beyond the image. **inset_xyxy_in_source** clips each triangle to the HUD-free inset before measuring the bounds. Both use full source pixels. The two numbers in each corner are horizontal and vertical positions from the top left. Both bounds include hidden geometry. Never treat them as reviewed boxes.

### Compare a neutral animation to a later placement

Save this as **timing.json**. Match 159583117 was recorded on client 6950. The fly camera was read at pause tick 37763. Here we test the hero and both actors' locations at 37761 and the neutral's limb motion at 37757.

```json
{
  "match_id": 159583117,
  "actors": [
    {"entity":76,"serial":549,"ticks":[37761]},
    {"entity":3261,"serial":909,"ticks":[37757,37761]}
  ],
  "cameras": [
    {"tick":37761,"engine":42978,"pose":[1754.125,795.15625,300.0625,-22.5625,0,0]}
  ],
  "map_sightlines": true,
  "neutral_pose_lag": 4
}
```

```powershell
& $lab motion-batch .\timing.json .\timing-result.json --measure
```

For a saved build add **--prepared** with its generation name. **neutral_pose_lag** is a positive number of replay ticks relative to the camera tick in the plan. For each neutral include both the camera tick and the earlier tick under the same entity and serial. Include other actors at the camera tick. A tick may serve both roles. Every selected tick must be used. To try a lag of six here, change 37757 to 37755 and 4 to 6.

Both clocks must advance by the requested interval. ReplayLab checks the two endpoints for changes in model, selected mesh, graph and interpolation history. It cannot certify what happened between them. The placement needs a current animation update. Unsupported poses still carry their hold reasons.

In schema 8, the neutral's main row records the earlier animation sample. Its **placement** records the later sample used to position and rotate the actor and choose cameras. The hero uses a single clock. Omitting **neutral_pose_lag** keeps schema 7 and the original single-clock behavior. Use separate output files when comparing the two. The experiment provides projections for review and never generates labels.

### Check the map between a camera and the actor

Add **"map_sightlines": true** alongside **match_id** in the plan above. Use **motion-batch** with **--measure** and a fresh output name. The command checks the prepared map against the installation. **map_geometry** records the geometry version and both BVH file hashes. Omitting the option avoids loading the map for a pose study.

For each view, **map_sightlines** samples the inset at the centers of four-by-four source pixel cells. It traces a ray to the nearest point of the selected triangles at each covered center. Each sample falls in one category.

- **blocked_samples** counts an intervening solid map face.
- **uncertain_samples** counts other intervening surfaces, such as glass or a movable prop, when no solid face blocked the ray.
- **clear_samples** counts rays with no recorded map hit. **clear_centers_xyxy_in_source** encloses only these sample centers. Thin parts can fall between centers. If **covered_samples** is zero the grid gives no evidence about occlusion.

For multiple requested actors at the same tick, **actor_sightlines** compares their map-clear depths at the same grid centers. It separates front, nearer-actor and tied samples. An unresolved peer makes these counts unavailable. If at least two actors still have measurements, **measured_actor_sightlines** compares just that subset. Its front count can overestimate what remains visible. Check **actor_sightlines.held_peers** before interpreting it.

These comparisons cover only the requested actors. Other actors and effects may hide more. A clear ray cannot establish animation time, pixel visibility or whether a shot would do damage. A failed view gets no sightline counts. The diagnostic writes no training labels.

## Measure a named clip

```powershell
$id = 'f327d8a00fdb5737'
& $lab model $id
& $lab model $id --mask 0000000000000001 --clip models/npc_units/neutral_specimens/clips/melee_01 --seconds 0.25
```

Use the exact animation name shown by the first command. Both ID and optional mesh mask are 16 hexadecimal digits. A replay mask selects high-detail group members. Without a mask the measurement covers all exported groups, which may contain mutually exclusive alternatives. Joint summaries always cover the rig.

The sampler evaluates translations, rotations, scale and position morphs, then applies inverse bind matrices and up to eight joint weights per vertex. It reports per-mesh bounds and maximum displacement from the rest pose in glTF world coordinates. It rejects known additive clips and clips requiring unsupported sampling data. A missing source_clip means that a separate clip definition is unavailable for that exported name.

A named clip is a controlled test. This command has no camera, depth test, particle simulation or native renderer. Compare against recorded HUD-free fly-camera frames before trusting projected geometry. Model files, recordings and generated caches stay on the local machine.

## References

- [Valve package format](https://www.source2.wiki/FileFormats/vpk)
- [Resource header and block layout](https://s2v.app/ValveResourceFormat/guides/read-resource.html)
- [External resource references](https://s2v.app/ValveResourceFormat/api/ValveResourceFormat.Blocks.ResourceExtRefList.html)
- [Source 2 Viewer command line](https://s2v.app/ValveResourceFormat/guides/command-line.html)
- [Export fidelity](https://s2v.app/ValveResourceFormat/guides/format-support.html)
- [Esoterica task serialization](https://github.com/BobbyAnguelov/Esoterica/blob/main/Code/Engine/Animation/TaskSystem/Animation_TaskSerializer.h) describes the related task format. Check any interpretation against actual recordings.
- [Esoterica blend tasks](https://github.com/BobbyAnguelov/Esoterica/blob/main/Code/Engine/Animation/TaskSystem/Tasks/Animation_Task_Blend.cpp) illustrates local pose interpolation. The installed build and its recordings are needed to check the task numbers and resource order.
- [Clip decoding](https://github.com/ValveResourceFormat/ValveResourceFormat/blob/b995fe6e71df4738b40a9b4e908f98195601400e/ValveResourceFormat/Resource/ResourceTypes/ModelAnimation2/AnimationClip.cs) and [skeleton remapping](https://github.com/ValveResourceFormat/ValveResourceFormat/blob/b995fe6e71df4738b40a9b4e908f98195601400e/ValveResourceFormat/Resource/ResourceTypes/ModelAnimation/SkeletonRetargeter.cs) distinguish source tracks from exported animation.
- [Sparse mask expansion](https://github.com/ValveResourceFormat/ValveResourceFormat/blob/b995fe6e71df4738b40a9b4e908f98195601400e/ValveResourceFormat/Animation/Runtime/Skeleton.cs) and [mask operations](https://github.com/ValveResourceFormat/ValveResourceFormat/blob/b995fe6e71df4738b40a9b4e908f98195601400e/ValveResourceFormat/Animation/Runtime/BoneMaskNodes.cs) explain the reader's weight calculation.
- [Model space blending](https://github.com/BobbyAnguelov/Esoterica/blob/main/Code/Engine/Animation/AnimationBlender.cpp) shows how to combine global rotations with local translations.
