# Render a recorded encounter with the installed engine

Use `engine-batch` to prepare a small dataset review from completed matches. Use `engine-render` to make individual stills from a [verified plan for the installed version](offline-plan.md). The renderer starts an isolated Python process and loads the locally installed Source 2 rendering components. It never starts the game executable, opens a Steam replay, sends input or runs console commands. No game code or assets ship in this repository.

## Requirements

* Windows x64, Python 3.11 or later on PATH, and a Direct3D 11 adapter with 32-bit floating depth and stencil. The host prefers an NVIDIA adapter when the engine lists one. The installed library enumerates only adapters with a connected output. The selected adapter appears in `render.json`.
* An unmodified local Deadlock installation, the configured Source 2 Viewer extractor and a verified recording of the same build.
* A recognized set of engine library fingerprints. The renderer was checked on clients 6954, 6956 and 6957. The current profile covers the same 12 installed library digests on all three clients. Asset changes can be handled without a new profile when the libraries are unchanged. A different binary layout stops the host. Do not copy a new file hash into a profile as a substitute for checking its interfaces and layouts.

## Run a batch

Start with one match. This example downloads a public recording, checks it against the installed client, chooses one camera per occupied screen zone and renders the selected views. Steam can stay open. Leave Deadlock closed.

```powershell
$lab = 'D:\GameStudio\replaylab\target\release\replaylab.exe'
$env:REPLAYLAB_HOME = 'D:\GameStudio\ReplayLabData'
$batch = Join-Path $env:REPLAYLAB_HOME 'review-01'
& $lab doctor --engine
if ($LASTEXITCODE) { throw 'Check the Steam installation, component profile and Python' }
& $lab engine-batch $batch --download 1 --max-lookups 12 --budget-gib 12
if ($LASTEXITCODE) { throw 'Check the failed stage before retrying' }
Get-Content "$batch\summary.json" -Raw
```

Choose one source for each run.

* `--matches 159995140,159996242` uses compatible recordings already in the managed library. Replace the example IDs with current ones.
* `--plan D:\study-a --plan D:\study-b` uses fully verified plans for different match IDs. The directories must remain in place.
* `--download 2` opts into the public replay service. This is the only mode that contacts the service. Replay indexing can check NPC definitions before a full map rebuild finishes. It can stop early if the service has too few eligible recordings. Use `--hero 12` to target a specific hero, or `--fill-from D:\paired\640 --image-goal 100 --group-goal 5` to request a hero with low training coverage. These example targets are counts for prioritization. They cannot establish accuracy. A hero in a match may never appear in a selected encounter.
* `--resume` takes the original folder, game build, renderer and replay hashes from the saved batch. It verifies all published plans, manifests, masks and PNGs. It reruns an unfinished stage from its start. It never fetches new matches. After a game or renderer change, use a new batch.

Download storage limits apply to the managed library. The preparation cache, render scratch space and finished images are separate. A budget failure leaves existing recordings intact. Start with `--per-zone 1` and raise it only after inspecting a small sample. The camera planner can choose fewer views when no reliable pose exists.

### Account for nearby actors

ReplayLab checks the camera's list of potential obstructions before ranking the angles. It only keeps a native camera when each watched actor has a recorded pose or is a separate, active vault. This includes actors flagged at the image edge. A respawning hero, an omitted objective or a moving rat minion can cover a target. A matching entity number alone is insufficient. The serial number and body tick must agree as well.

The renderer and exporter recheck this list against the actual cast and the vault identities in `native.breakables.vault_actors`. The current evidence format is `visibility_schema: 3`. The independent checker can still read older exports. If an older queue no longer agrees with the selector, a new queue can reuse the same verified measurements within a game build. Review each picture for actors and effects the replay might not expose.

To reselect cameras, put the original study files in a new directory without `queue.json`. Keep the prior directory and its renders intact. For a standard native study, run `replaylab fight-queue <new-directory> <new-directory>\\queue.json --min-gap 128 --per-zone 1`. Change `--per-zone` to match the intended batch. The renderer recomputes the selection and checks the file before use. Regenerate the full study after a game update.

### Confirm a batch

For a batch intended for a dataset, add `--confirm`. ReplayLab repeats each view with a fresh engine process and one omission per actor. This costs an additional set of renders. The second pass must reproduce the mounted resources, scenery, raw full and background colors, depth buffers and both instance masks. If the first run also used individual omissions, each omitted color surface must match too. A candidate that passes those checks also gets a visibility check at each training size. ReplayLab saves the individual omissions in temporary storage, verifies the original HDR digests and applies the same tone mapping, Lanczos resizing and centered padding as the export. For each visible actor, `visibility.at_320` and `visibility.at_640` record how many RGB pixels changed inside the scaled box, the largest channel change and the sum of the largest change per pixel. A boundary pixel counts if its area intersects the original half-open box. A subject that changes zero pixels at either size holds the frame. A measurable change alone cannot establish that the object is recognizable. Keep reviewing both sizes.

The confirmation receipt is kept with the frame. A mismatch adds a reason beginning with `repeat_` to the hold list. A damaged or incomplete run blocks publication. Resume remembers the original mode.

A long render uses a fresh engine process after at most 128 drawing passes. Each camera stays in one process, even if an individual check needs more passes than that limit. The processes have to report the same adapter, resource fingerprints and lighting inputs. A failed GPU readback or a buffer the driver left untouched gets one retry in an empty folder with a new renderer. An ordinary black image is a valid readback. A second failure stops publication. The parent renames the staged folder only after every requested view is verified.

A new batch uses `--encounters all` by default. Select `neutrals`, `troopers` or `summons` to investigate one family. A neutral or trooper must lose health to a bullet and return damage to that same hero within 128 ticks. A summon uses the first confirmed bullet hit for its exact entity and serial. The plan records no retaliation for it. It must still be alive, represented by a supported pose and visible alongside the attacking hero. A summon carries one visual identity across both teams. Troopers retain team colors and roles.

Each match has a `plan` folder unless supplied separately, a `stills` folder and two receipts. `summary.json` counts visible mask instances, distinct images and the matches for each class. It includes held frames. Only a reviewed export supplies training counts. Keep `review-template.json` unchanged. Copy it to `review.json` beside the template for the decisions below.

## Capture individual rows

```powershell
$lab = 'D:\GameStudio\replaylab\target\release\replaylab.exe'
$env:REPLAYLAB_HOME = 'D:\GameStudio\ReplayLabData'
$plan = Join-Path $env:REPLAYLAB_HOME 'study-159995140'
$frames = Join-Path $env:REPLAYLAB_HOME 'native-159995140'
& $lab engine-render $plan $frames --rows 0,1,12
if ($LASTEXITCODE) { throw 'No completed batch' }
$report = Get-Content "$frames\render.json" -Raw | ConvertFrom-Json
$report.frames | Select-Object row,image,mask,holds
```

Rows are zero-based. Omit `--rows` to render the full selection. Use `--width 640` or `--width 1280` for diagnostics. Training review requires the default 2560 by 1440 surface. A run uses a fresh directory and publishes only after the child exits successfully and the input seals are checked again.

The parent recreates the camera selection, checks the mounted world, and reads the requested ticks directly from the recording. It resolves every actor by entity and serial. The child compares the mounted map with the parent's independent SHA-256 inventory. It checks the lengths and CRCs of the additional compiled actor, sky and lighting files. Missing dependencies in that set stop the run. The report lists other unresolved world references and direct material inputs separately. The child opens the packaged Midtown world, streams the texture set to the GPU, reads the map's probe and reflection arrays, and checks exported bind transforms against the native skeletons. It applies the solved joint poses, origin, scale, facing and mesh groups to engine scene objects.

Each camera uses the active standard breakables recorded at its body tick. A fresh full-frame plan also uses the replay's active Sinner's Sacrifice vaults. The vault can hide a neutral, even when the map and all other actors leave it visible. The older inset plans retain their original scope. Rebuild an older plan to include vaults. ReplayLab checks the engine clock, mesh masks, model names and entity numbers before placement. A duplicate object or an unrecognized mesh stops rendering. `native.breakables` records the active prop count, how many were vaults, and how many props were inactive, unresolved, in another subclass or drawn in a skinned model's bind pose. Unresolved ordinary props hold the frame. The props remain in the scene across all omission passes. They can occlude actors and never become target labels.

The map supplies the sky, light probes, reflections and baked lighting. For each of the three required map channels the host checks the texture identity against the world renderer's own table. It uses the engine's normalization constants to sample the directional irradiance and direct light shadow maps. The shader requires both the selected option and its variant key. Adding the sun separately would light interior rooms through walls. The camera-relative inverse matrix locates surfaces in the installed deferred lighting shader. A separate forward pass draws animated models. ReplayLab registers a material classifier with the mesh system before loading the world. It reads `ForwardLayerOnly` for each draw, so a model with mixed materials cannot write encoded surface directions onto the forward color target. ReplayLab reads the character lighting settings from the installed `materials/dev/npr_dummy.vmat` through the material system. The view uses its light direction weight, diffuse and rim settings and exposure targets. Some forward materials cover pixels that the opaque depth pass skipped. ReplayLab draws them first with no color target. The color pass then reads the complete depth surface to recover rim highlights at silhouettes. Incomplete settings stop the run. The camera has to enable that shading path as well. Without it, the map can look right while the actors are nearly black. The host clears the HDR surface first because covered pixels can return from the lighting shader before a color write.

The device supplies a half-float color surface and reverse depth. ReplayLab selects the active master post-process volume from the installed map. The material system uses powers of two for exposure bias and the white point. The spatial vignette uses the authored center, radius, roundness, feather and strength. ReplayLab evaluates those settings at pixel centers, applies the post-process shader's gain of 2.8 and maps the filmic result to sRGB. To give the parent and child identical byte values, it inverts the 255 rounding thresholds once and shares them with the exposure surface. The display receipt links the result to the map’s compiled post-process asset and the exact conversion used for this render. A different master volume can change the output without a code change. Unsupported color volumes, tinted or additive vignettes and adaptive tone settings stop rendering. This does not reproduce local volume transitions or bloom. The mask is a 16-bit grayscale PNG. Values map to the per-frame `instance` in `render.json`. Zero means no measured owner. Each `xyxy` uses source pixels, including the left and top bounds and excluding the right and bottom bounds.

ReplayLab renders a complete scene, one with every measured actor hidden, a set of omission passes, and a restored complete scene. At each pixel a farther surface in an omission pass means the front actor was removed. The host gives each actor a distinct set of passes of equal size. The observed set identifies that actor. If two actors tie at the same depth, both must be removed to expose a farther surface. Their common set is smaller than either original set, so the tie cannot name another actor. If the set is empty, the all-hidden pass still exposes missing ownership.

The single-plan command also accepts `--confirm`. For up to four actors the renderer omits one at a time. For larger sets, `--individual` repeats that slower reference method. Compare the image, mask and raw depth hashes before trusting grouped passes on a new setup. The report lists each actor's code in instance order. A set bit omits the actor on that pass. An empty list means individual omissions.

The full and restored surfaces must agree. An actor removal must never move a surface closer or behind the all-hidden background. The union of the masks must match the change with everyone removed. ReplayLab then compares the actual tone-mapped RGB bytes with and without actors. A separate pass reads the color changes for each omission directly. It decodes a second instance image named `.rgb-ids.png` without using the depth buffer. The original, all-hidden and individual omission checks must support the same box edges. An ambiguous color, different owner or changed pixel outside the depth mask holds the frame. Equal colors inside the box are possible, especially for partially occluded subjects.

## Review and export

Open the full PNG, the instance mask and both `.320.png` and `.640.png` views. Check the original actor appearance, poses, edges and partial occlusion. Reject a scene if anything visible is missing, incorrectly identified, too small to label, in an excluded form or visually wrong. An empty list of automatic holds is only a prerequisite. Never accept an empty view as a negative through this command.

For a visible Ivy, check the `inspect_ivy` identities. Accept only the ordinary appearance at both training sizes. Put each verified identity in the run's `ordinary_ivy` list as `{"row":2,"actor":[77,98]}`, using the actual row, entity and serial. A missing or mismatched entry blocks export. Leave out the entire view if it contains Stone Form or an uncertain form.

Record the reviewed rows in a JSON file. For a batch, set each split explicitly, fill the accepted row numbers and remove runs with no accepted views from your review copy. The template uses train as a starting value. Keep entire matches together. The paths may be relative to that file. Compute each SHA-256 with `(Get-FileHash "$frames\render.json").Hash.ToLowerInvariant()`. Only list rows actually inspected at both sizes. For example, a review of a single accepted view would use this structure.

```json
{
  "schema": 1,
  "reviewed_sizes": [320, 640],
  "runs": [
    {
      "render": "native-159995140/render.json",
      "sha256": "<digest of the reviewed manifest>",
      "split": "train",
      "accepted": [12]
    }
  ]
}
```

```powershell
& $lab engine-pairs "$batch\review.json" .\paired-native --preview
if ($LASTEXITCODE) { throw 'No completed export' }
Get-Content .\paired-native\paired.json
```

For confirmed batches, use `engine-pairs ... --require-confirmation` and pass the same flag to the independent check. The exporter rejects an earlier single run with that option. It always compares any confirmation present with the original measurements, even if a review claims a disputed row passed. The second process uses the same scene implementation and inputs. It checks repeatability and actor omission. Visual parity with the game needs separate evidence.

Each side contains its own YOLO images and labels, class order, audit and status report. The optional `--preview` writes color-coded boxes and class names to a separate `previews` folder. Omit it for normal exports. Training images have no overlays. A pair must have exactly the same ordered labels, original captures and class indices. Both encoded images must match the files actually reviewed. Whole matches stay in a single split. `engine_mask` is separate from photographed evidence and cannot satisfy `--require-clock-proof`. Verify the conversion independently in the source checkout. Add `--preview` to the check only for an export that includes previews.

```powershell
python -I -B native_replay\verify_pairs.py .\paired-native --preview
if ($LASTEXITCODE) { throw 'Export verification failed' }
```

This check decodes the original masks, compares both sets of visible bounds with the exported labels and checks the match split and images. A successful conversion does not establish that the scene itself was complete or visually accurate.

## Recheck a renderer change

Repeat the same plan and row selection in a new directory with `--individual`. Use the source checkout to check both directories.

```powershell
python -B native_replay\compare_renders.py $frames .\individual
python -B -m unittest discover -s native_replay -p test_render.py
```

The comparison checks the original files, camera identities, color and depth surfaces, both owner masks and hold reasons. It reports pass counts separately. Different pass counts are expected. Any pixel disagreement needs investigation.

### Check the map lighting

The renderer gets the active cubemap fog controller from Midtown. When it points to the sky entity, ReplayLab follows the sky material's verified texture reference and reads the mip count from the GPU. The original fog shader runs after the main lighting and sky passes. A scene with no active cubemap controller skips the pass. A conflicting controller, unsupported sky transform or invalid distance range stops rendering. Volumetric fog and effects from abilities are separate.

### Check painted surfaces

The renderer draws static overlays after opaque geometry and before the map lighting. The overlay layer uses the same depth and color buffers without clearing them. It also runs on the separate normals used for snow. In a saved Midtown camera the layer restored a ritual circle on the floor above the tile mesh. Temporary ability effects and weapon flashes need their own replay state.

### Check snow cover

ReplayLab uses the installed `citadel_snow` material when the active sky is a numbered Midtown winter sky. This is a seasonal cue from the mounted map. It cannot reconstruct local overrides. Other skies skip this pass. The host checks the snow material and its textures with the other mounted dependencies.

The shader needs the scene depth, the original surface normals and a roof map. A downward, orthographic camera spans Midtown. It measures the static map, including the glass above the theater aisle, and ignores materials marked `NoSnowOcclusion`. Limiting this view to opaque surfaces lets snow reach the seats and floor. The main depth pass includes the cast. The snow shader uses a separate depth and normal view at the same camera. It keeps the scenery and recorded props. This prevents a moving body from affecting snow several pixels beyond its outline. The overhead view excludes both the replay actors and props. The host does not add snowfall, boot prints or other trail history.

For each camera, `native.snow` records either an inactive pass or two depth digests. `depth_sha256` covers the roofs and `surface_sha256` covers the scene from the free camera. Map detail can vary across camera positions. At one camera, a change to either depth during an omission or after restoration holds the frame. The confirmation process must reproduce both measurements. Regenerate the plan and render with the matching profile after a game update.

### Check the depth at doorways

Some Midtown arches use a core black material that compares depth in the opposite direction from the rest of the map. ReplayLab asks the engine to draw that material into two extra surfaces once per camera. One carries the distance to the camera in 32-bit floats. The other carries the original color. ReplayLab converts distance to projected depth and keeps the nearest surface before calculating ownership. Disagreement between the material's coverage and its distance samples fails the frame.

## Limits

This is an experimental replay renderer for stills. The camera, layer sequence and presentation belong to ReplayLab. The game's render device, world, skinned model materials and lighting shaders do the drawing. The full game client does considerably more. The host reconstructs the static map, selected actors, active standard breakables and recorded vaults. Other subclasses of breakables, temporary props, nearby players and gameplay effects can be missing. Dynamic illumination, fog, translucency and final grading can differ from actual play. Warnings about missing assets need review. The mask describes depth-writing pixels and may miss transparent or emissive effects. Keep visibly different frames out of the training set.

The child includes only standard-library Python and a data profile. The profile stores module digests and fingerprints of the interface slots the host expects. Embedded code and profile are extracted to a private temporary directory on each run. Application callbacks and graphics calls are in the child process. The renderer does not attach to any running game.
