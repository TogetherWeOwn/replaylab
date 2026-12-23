# Preparing local game data

ReplayLab reads the installed game and verified recordings. These commands do not start a match, send input to the game, load its libraries or produce training labels.

## Start with the installed build

Run this from a release checkout on Windows. The Steam update must be complete. Set REPLAYLAB_VRF to the installed Source2Viewer-CLI executable if autodetection fails. REPLAYLAB_HOME selects the local data directory.

```powershell
$lab = '.\target\release\replaylab.exe'
& $lab doctor
& $lab prepare
```

Run **prepare** again after an update. One command prepares Midtown and its visibility BVH, hero and unit definitions, the package inventory, animation graphs, skeletons, clip metadata and the selected actors. It checks the source again before publishing the map. A completed actor has its own receipt. A repeat checks every file digest and reuses intact exports, including after an interruption. If a model fails validation, a successful replacement leaves the old folder under a separate damaged directory. Resolve extraction warnings before relying on the affected material or animation.

Use **prepare --extract-only** to stop after staging map inputs on a fresh build. A later **prepare** resumes from verified inputs. An already prepared build can take the reuse path.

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

For the verified animation library on client 6938, **inferred_tasks** describes the observed dependency structure of version 3 recipes. Each input refers to a previous task by zero-based index. **resource_slots** gives the inferred dictionary of the recorded graph, including nested graphs. Some slots may point to unresolved names. Unknown task layouts leave the interpretation empty.

**playback** contains the inferred clip inputs, unsigned 16-bit phase, nominal time, 8-bit blend weights and mask operations. The source clip duration is printed with limited precision. For a mesh measurement the same phase is applied to the exported track duration after checking the two durations agree within 0.0001 seconds. Bit offsets start after the leading four bytes. A shorter sequence can leave stale bytes at the end of the buffer. Playback is withheld when the animation library changes, the graph stops updating, the leading word differs from the network tick, a required resource fails to resolve or the graph context is unsupported. See **playback_hold**. A current timestamp alone cannot establish that the camera saw this pose.

### Measure replay samples

```powershell
& $lab motion 159057119 3331 973 .\counterattack.json --ticks 9578,9580,9602 --measure
& $lab motion-batch .\plan.json .\fight-measured.json --measure
```

With **--measure**, supported rows include joint transforms stored in column-major order, selected mesh bounds and vertex displacement from the rest pose. All use the glTF scene coordinate system. Read **measurement_hold** for each unsupported row. **pose_reconstructed** stays false until a final in-game pose has been established.

Schema 6 separates ordinary samples from additive tracks. ReplayLab interpolates ordinary poses with one another and deltas with one another. It can add a weighted local delta to a base. A missing delta contributes no translation or rotation. For a full-weight replacement the layer weight and the single constant mask must both be 255. A partial bone mask or look adjustment can still hold the row. A delta on its own cannot define the actor.

Use the raw tracks that **prepare** extracts. Composing a delta over the reference pose during export would apply the base twice. The sampler preserves the base scale and morph weights. It rejects a non-unit delta scale or a delta morph channel. It does not simulate cloth. Helper joints outside the animation skeleton can diverge from the game even when all skeleton transforms match.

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

Schema 5 adds scale, parent, material group and interpolation frame, and corrects the signed root angle. Regenerate older motion reports. The camera must match both demo and network ticks. Use the same calibrated 2560 × 1440 lens and zero roll. The projection uses the actor's scale, yaw and root position. Unresolved parenting, nonzero bone offsets, missing scale or unsupported tilt prevent placement. A near-plane crossing withholds the projection. No neighboring pose is substituted.

For each measured actor at a requested tick, **projections** lists the bounds of the indexed triangles. **unbounded_xyxy** can extend beyond the image. **inset_xyxy_in_source** clips each triangle to the HUD-free inset before measuring the bounds. Both use full source pixels. The two numbers in each corner are horizontal and vertical positions from the top left. Both bounds include hidden geometry. Never treat them as reviewed boxes.

### Check the map between a camera and the actor

Add **"map_sightlines": true** alongside **match_id** in the plan above. Use **motion-batch** with **--measure** and a fresh output name. The command checks the prepared map against the installation. **map_geometry** records the geometry version and both BVH file hashes. Omitting the option avoids loading the map for a pose study.

For each view, **map_sightlines** samples the inset at the centers of four-by-four source pixel cells. It traces a ray to the nearest point of the selected triangles at each covered center. Each sample falls in one category.

- **blocked_samples** counts an intervening solid map face.
- **uncertain_samples** counts other intervening surfaces, such as glass or a movable prop, when no solid face blocked the ray.
- **clear_samples** counts rays with no recorded map hit. **clear_centers_xyxy_in_source** encloses only these sample centers. Thin parts can fall between centers. If **covered_samples** is zero the grid gives no evidence about occlusion.

The check ignores other actors and effects. A clear ray cannot verify the rendered pixels, the animation time or whether a shot would do damage. A failed view gets no sightline counts. The diagnostic writes no training labels.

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
