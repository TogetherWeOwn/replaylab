# Offline replay study

Keep the original captures for audit. Use only reviewed HUD-free Fly Cam views for training. The archived pilot can contain corner overlays and health bars. It remains a geometry study. Nothing here operates the game. Keep screenshots, recordings, reports and exports outside Git. The historical input adapter sends synthetic keys. Do not rely on an offline exemption to Steam's automation rules.

## Refresh after a game update

Use the same data directory for the main app and still-image companion. Save an optional UTF-8 file at `%LOCALAPPDATA%\ReplayLab\paths.json` using absolute local paths.

    {"data":"D:/GameStudio/ReplayLabData","extractor":"D:/GameStudio/Tools/VRF/Source2Viewer-CLI.exe"}

REPLAYLAB_HOME and REPLAYLAB_VRF take priority individually. Keep these machine-specific settings outside the checkout.

Wait for Steam to finish. Run `replaylab doctor` to see the installed build and client. Run `replaylab prepare` to verify every linked file. A normal map or roster read also rebuilds a stale installation. It checks linked file presence and buffer sizes. Full preparation decodes the linked PNGs and checks every image and buffer digest. A successful export can still have a missing input texture. Read the warnings in recipe.json.

The active build stays in place during extraction. The new recipe records the NPC definition digest, map spawn evidence, and file digests for the render and physics scenes. The BVH uses the render mesh. Preparation checks every leaf and both directions of the veils. Review extractor warnings separately. A usable visibility mesh does not certify material appearance.

Use `prepare --extract-only` to stage a long extraction. The next preparation verifies it before reuse. An interrupted or damaged stage cannot replace the active build. Previous generations stay in the data directory. A corrupt NPC catalog is preserved in a quarantine directory after a replacement passes validation.

On a patch, preparation can reuse Midtown and individual models from the last active build. It checks the extractor, map, shader packages, search paths and sealed inventories first. For each roster model it follows the full chain of compiled references in the game and core packages. Every provider must agree on path, size, preload length, CRC and links. Moving bytes inside an archive is harmless. A new fallback file, changed material or different skeleton invalidates the dependent model. If the same input is missing on both builds, the earlier model warnings carry over.

Each verified model is copied into its own new directory and checked again. A missing or corrupt export goes through the extractor. Copies share no writable files with the old generation. If the previous inventory cannot be verified, preparation uses the current game files. Data regeneration and the [engine interface check](docs/native-replay.md#requirements) are separate. A changed engine library stops rendering until its interfaces have been verified.

To check determinism, use a second empty data directory for a full preparation on the same installed build. Keep the two directories separate. Compare the results from the source checkout.

    python -I compare_assets.py D:\ReplayLabData D:\ReplayLabCheck D:\check.json

The report compares the current map, definitions, geometry, animation indexes and all roster models and their exported files. Cached props loaded only for a particular replay need their own render checks. Review missing source files even if the two runs match.

Fetch current recordings with `fetch --npcs`. Regenerate the indexes, camera queues, and location checks for that client. Use the original build for archived evidence. Keep every dataset with its own `classes.json` and `data.yaml`.

## Choose training targets

Run `replaylab roster --targets` to print the current names and pin the same class order a joint export will use. Each position in the order is a zero-based YOLO ID. Keep the classes file from older exports with those images.

Use HUD-free fly-camera views. Heroes keep their identity. The smaller units in `src/targets.txt` have recorded bullet damage. A new unit needs evidence before it enters this list. If an update explicitly disables damage for a listed unit, review its eligibility before resuming the joint training workflow.

Guardians, Base Guardians, Walkers, Midboss, Base Sentries, Patrons, and Shrines stay in the scene inventory for occlusion checks. The planner skips them as targets. The joint exporter holds whole reviewed frames containing excluded boxes. Only an independently confirmed empty image can supply an empty reviewed label. The training order lives in `small-target-v1-class-order.json`. The source review order remains separate.

## Reproduce the study

Use the original installation build and matching indexed recordings. Start in the checkout with an existing REPLAYLAB_HOME. Use a fresh output directory and comparable reviewed 2560 by 1440 images. The pilot reader expects the original 16 by 9 square-letterbox conversion. It assumes pilot build 27545739 and its class definitions. Recheck the definitions for other versions. Use Python 3.11 or newer and the Rust release binary.

1. For each training match run `replaylab combat MATCH REPORTS/MATCH.json`. This reads its local recording, checks the receipt and active play, and stores positive health-loss interactions. The bullet category is citadel_type 1 in [ECitadelDamageType](https://github.com/SteamTracking/GameTracking-Deadlock/blob/master/DumpSource2/schemas/client/ECitadelDamageType.h). Message counts are not shot counts. Missing evidence does not establish immunity. Field tallies describe the first 64 observations of each eligible actor type. They do not recover joint transforms.
2. Run `python pilot_study.py REPORTS ORIGINAL_DATASET SOURCES_JSON NEW_PILOT` for each square size. Use a directory with trusted research inputs and the original source list. Full frames with unconfirmed classes stay outside this experiment. Sinner's Sacrifice, Bishop and Queen are explicitly ineligible on this build. Heroes keep their identity. Use the matching class map with each export. The report lists omitted large units separately from unresolved and explicitly disabled units.
3. Review report.json and held.json. The geometry comparison checks actor ID agreement on the previously selected pilot and fits per-class depth-scaled rectangle offsets from training frames only. Validation uses the known class and actor. The results are conditional on selection and existing annotations. They do not establish detector accuracy. In particular, a clear ray does not establish vulnerability. Verify HUD absence visually before admitting any new image.
4. In exchanges.json, select a match and both ticks of each exchange. Run `replaylab index MATCH.dem INDEX --npcs --ticks TICK1,TICK2`, then `replaylab fights INDEX NEW_PILOT/exchanges.json REPORTS/poses-MATCH.json`. Use the shot and the counterattack from the same entity serials. The researcher must check actual motion. Damage may be delayed. No clip or screenshot is created.
5. The first nine zones are row-major cells. The last four aim 12 source pixels inside the left, right, top and bottom of the HUD-free inset respectively. The report records the source size, offset and retained size in `viewport`. Positions use the original image coordinates. Both centers and all counted sightlines must fall inside the inset. Inspect the resulting picture for HUD elements, occlusion and clipped silhouettes. Never treat a planned pose as an annotation. For offline regression only, use `fights --reference BUILD GENERATION` with that exact archived cache and an existing poses-MATCH.json beside INDEX. The reader checks the older report, recording, index, pair list and geometry artifacts. It cannot authorize game input or admit a new capture.
6. Run `python -B pilot_study_test.py` and `cargo test --locked --release`. For the ignored geometry test set REPLAYLAB_FIXTURE to a fresh directory with a copy of the map export, then run with `-- --include-ignored`. Never use the active map cache as a rebuild destination.
