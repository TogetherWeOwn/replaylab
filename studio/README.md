# Generate a Deadlock YOLO dataset

Use Windows x64, a supported Direct3D 11 adapter, Python 3.11 or later with Tk, Steam, Source2Viewer-CLI and the stock game. Close Deadlock. Keep Steam available for the offline renderer. Run these commands in PowerShell from the studio folder beside replaylab.exe.

On Zephyr the tool paths and data library are configured. On a new machine, set REPLAYLAB_HOME to the data folder and REPLAYLAB_VRF to the full path of Source2Viewer-CLI.exe. The build picker uses the game installed by Steam or a saved local copy. Check the game with the builds command before planning. A new game installation can require a lengthy first extraction.

## Open Studio

Keep the executables beside the studio and native_replay directories. The replaylab-previews.exe helper draws saved labels without launching the game. New targeted batches call replaylab.exe with the resolved class list. Keep the prior replaylab-studio.exe, replaylab-entities.exe and replaylab-batch.exe binaries for jobs pinned to those producers. Double-click studio\studio.cmd. The program uses standard Python libraries and Tk. The Windows installation needs the Python and pythonw commands on PATH.

1. In **Replays**, select local recordings with Ctrl or Shift. **Browse public replays** lists recently completed matches. Select one or more and download them. For unavailable recordings try **collect** or import local .dem files. Check the client column and the build picker at the top.
2. Select **Use in dataset**. The last of multiple selected matches defaults to validation. Adjust the training and holdout sets before starting. The class list controls every visible training label, including bystanders. Start with **None** to pick individual classes. Find class scrolls to the first match.
3. **Plan cameras** reports attempts in Activity. **Generate / resume** captures, filters and verifies the dataset. A job folder belongs to a single profile. Choose a new folder for different options. **Pause after batch** finishes the current group of up to 32 cameras. Browse to that job to reload job.json and resume.
4. **Review** shows exported images without the padding, the label rectangles and the entity IDs. Click a rectangle or a name to inspect its visible pixel count and source bounds. **Verify** checks the exported files. In **Dataset**, choose the matching job and use **Check masks** to compare each box with the renderer's saved visible pixels. The PNG files used for training remain clean.
5. For a smaller class list in an existing dataset, select the classes and use **Filter export** with a new folder. The subset has its own class numbering. Keep the matching data.yaml with every dataset.

When using one recording, leave both holdout fields empty. A training run that requires independent validation needs another match. When the game updates, use **Save build** before the old files are replaced if you still need them. Pick the saved build by number in the top bar.

### Inspect a recorded scene

Choose one downloaded match and **Open in player**. Select a hero, a tick and **Show frame**. Tick 9 is the earliest possible view. The camera needs the hero to be present. **Next active** finds a later eligible tick. The match timeline runs at 64 ticks per second. It can contain gaps.

- Use **Play**, **Pause**, the timeline and the one-tick buttons. Step is the number of replay ticks per displayed frame. Playback waits for each uncached draw. It can run slower than real time. At 640 pixels, turn off **Boxes** for quicker navigation.
- For a short run at replay speed, set **Preload** to a frame count and press **Play**. Studio measures that range first, even with boxes hidden. Three frames with Step 16 span half a second at 64 ticks per second. Toggle boxes while playing without a new draw. **Cancel** stops adding frames after the current draw. A missing frame stops the run. Use **Off** for continuous navigation.
- With the picture focused, Space controls playback and B toggles boxes. The client measures boxes by repeating the same frozen scene. The player remembers up to 150 recent views in memory. Turning boxes back on for an unmeasured frame requests a new draw with its own image and camera.
- Click a box or a row in **Visible objects** for the game entity, pixel count and precise bounds. The right and bottom edges are exclusive. In crowds, the smallest box under the pointer wins. Studio skips a caption if it would cover a measured box. The outline and list entry remain available.
- Use **Hide hero** to omit the followed character. The engine remeasures the remaining actors. Preview rectangles use visible depth and the selected classes. They do not certify every effect, alternate form or transparent object. Preview images never enter the training split.
- Switch to **Free camera** after displaying a frame, or enter X, Y, Z, pitch and yaw. Click the scene, then drag or use the arrow keys to turn, WASD to move, E to rise and Q to descend. The wheel moves forward or backward. Eight ticks is a good starting interval. A short move can require a fresh seek when the engine returns the previous position.
- **Save frame** saves the clean PNG and a JSON receipt. **Release player** frees the renderer. It also releases automatically on idle and before a dataset task. Keep the game closed.

~~~powershell
.\studio.cmd --view 160831926 76 37120 --hidden --width 1280
.\studio.cmd --profile example.json
.\studio.cmd --dataset D:\GameStudio\Datasets\First
python player.py 160831735 23680 15 D:\GameStudio\Preview --frames 3 --boxes
~~~

The example view follows Graves. It needs that match in the local library. The center target is a Library Watcher. The three visible Bookmoths have separate boxes.

## Start with two recordings

1. Check the game and library.

~~~powershell
.\replaylab.cmd builds
.\replaylab.cmd local
.\replaylab.cmd classes
~~~

2. Use the included example for the two local 6965 matches on Zephyr. It tries three views per recording and reserves the second match for validation. Change the IDs for a different library. Use a new folder for each set of options.

~~~powershell
.\replaylab.cmd plan example.json
.\replaylab.cmd run example.json D:\GameStudio\Datasets\First
.\replaylab.cmd verify D:\GameStudio\Datasets\First\dataset
python check_export.py D:\GameStudio\Datasets\First
~~~

The plan command prepares the camera study. The run command also prepares it if needed. Run the same command after an interruption. Completed exports are verified in place. Incomplete batches go through the native replay checks before reuse.

3. Open dataset\data.yaml in your trainer. Images contain no HUD or boxes. The images and labels folders use matching filenames. The classes in classes.json follow data.yaml in order, starting at zero. Inspect audit.jsonl for original camera coordinates, ticks, pixel counts and boxes. Read held.jsonl for skipped frames. Keep the work folder to check against original engine masks.

## Check the saved boxes

Open **dataset\previews** after **Generate / resume** or **run**. The PNG copies show the boxes from the saved YOLO text on the exact image size used for training. Browse the whole folder with the arrow keys in Photos. Each filename starts with train-, val- or test- followed by the matching image name. **Filter export** and **filter** put previews in the filtered dataset and use its class order.

To create or repair previews in an older Studio export, pass the job or the dataset folder. This verifies the pairs and draws the boxes without opening the game. The verify command alone remains read-only.

~~~powershell
.\replaylab.cmd previews D:\GameStudio\Datasets\First
~~~

The previews are separate from the images the trainer reads. For large jobs add --no-previews to run or filter to save space. Run previews later if needed. When packaging from source, build the helper with cargo build --release --locked --bin replaylab-previews and put the executable beside replaylab.exe. The display names in titles-6965.json come from roster --targets on client 6965. Other clients use the exact class keys.

## Large batches

Use the plan command to see how many views the profile requests before starting a large job. A count of camera attempts includes views that the engine may reject. The planner samples distinct moments first. It then groups angles at the same tick for long queues. The capture log shows progress in PowerShell and in Activity.

Scene sharing is on by default. Cameras can share one game load only if the recording, build, replay tick and engine tick are identical. Each angle gets a new engine image, depth measurements and checks. A camera that needs a fresh scene is retried in isolation. Set "share_scene" to false or clear **Share scenes across cameras** to force independent loads.

If interrupted, rerun with the original profile and output path. Keep the original executables when upgrading an existing installation. To finish work started by an earlier replaylab-studio.exe, keep a copy beside the new one as replaylab-previous.exe. Each batch checks the executable digest before it resumes. Leave the work folder in place. Native review records include absolute paths. You can copy a completed dataset folder separately.

The renderer extracts the game definitions once per batch. It checks the active game build, original names, saved definitions and capture evidence again for each review. Changing a file mid-batch can stop generation.

A damaged or incompatible capture stops the job. A held camera appears in held.jsonl and the remaining cameras can continue. For example, an intact Specimen rim with too little contact, an edge shared with another verified actor or glass outside the upper body can hold the view. A completely detached sample on a measurable body, a missing actor or changed evidence still stops the batch.

## Find more recordings

~~~powershell
.\replaylab.cmd browse --limit 25
.\replaylab.cmd collect 2
.\replaylab.cmd download 160831735 160831926
.\replaylab.cmd inspect C:\Replays\one.dem C:\Replays\two.dem
.\replaylab.cmd import C:\Replays\one.dem C:\Replays\two.dem
.\replaylab.cmd init custom.json 160831735 160831926
~~~

Browse shows recent completed public matches. The API can list a match before Valve provides its recording. Collect looks for compatible recordings until it reaches the requested count or the lookup limit. Download asks for exact match IDs. Import accepts uncompressed public .dem files. Check each resulting ID with local.

## Select the data

Edit custom.json. Use keys from the entities command. For example, set "classes" to ["neutral_bookmoth", "neutral_library_watcher"]. The default ["*"] keeps the original 63 classes and their numbering. Choose **Auto** or ["all"] for those classes plus seven objectives. To filter an existing dataset, choose another output folder. Filtering can only keep classes present in the export.

On client 6965, Steam build 27678042, **Objectives** selects guardian_amber, guardian_sapphire, base_guardian_amber, base_guardian_sapphire, walker, patron_amber and patron_sapphire. Choose **None** and select individual entries to mix roles. For example, use ["walker", "summon_skeleton"] for Walkers and Graves's skeletons.

The five recorded matches contain bullet health losses for each of those objective classes. Automatic labels require a known unit, team and model, a living actor, a verified visible mask and, for Patrons, the original form. The label describes a visible unit of a damageable class. It does not certify vulnerability to a particular player's shot at that instant. The planner still samples existing fights. A selected objective may never appear. Shrines use a separate building stream outside these actor masks.

~~~powershell
.\replaylab.cmd filter D:\GameStudio\Datasets\First\dataset D:\GameStudio\Datasets\Subset hero_52 neutral_underground
~~~

- matches lists IDs. files accepts absolute .dem paths. JSON accepts forward slashes on Windows. Set download to true to fetch missing IDs.
- validation and test list whole match IDs. The other matches go to train. Use distinct matches for validation. A single training recording has no independent validation split.
- encounters chooses all, neutrals, troopers, or summons. This chooses fights. Classes control which visible entities receive labels, including bystanders.
- size selects 320 or 640 square with padding, or 1280 for native 1280 by 720 images.
- start is inclusive. stop is exclusive. min_gap sets the minimum ticks between views of the same target class and screen zone. A second has 64 ticks. The free-camera planner chooses fight moments. It cannot provide an arbitrary view on every replay tick.
- study_stride selects every Nth distinct candidate moment for the expensive pose analysis. Use 1 for full coverage. A larger value can miss a rare class.
- max_views limits attempted cameras per match. Use 0 for all eligible views after spacing and selection. Large jobs run in groups of up to 32. Camera count is not accepted image count.
- budget_gib caps the replay library. reserve_gib leaves room on the output disk. Proof files can take more space than the dataset.
- plans maps quoted match IDs to existing native plan folders. views maps a match ID to an exact list of zero-based camera indices in that plan. Explicit indices override spacing, range and count. Leave both empty for automatic selection.

## Save a compatible build

~~~powershell
.\replaylab.cmd save-build
.\replaylab.cmd builds
~~~

Use "installed" or the saved Steam build number as a string in build. Keep game copies on your own PC. The copy includes stock render resources and a minimal local manifest. Steam stays untouched. Saving a build cannot restore files already replaced by an update. A replay's header identifies the client version. The local manifest identifies the Steam build. The native worker must also support those exact game libraries.

Save the current build before a game update. New copies include the installed language archives and the alternate Drifter package from the 6965 inventory. This lets the planner reuse verified character models when the game and its package index match. A first scan can still take several minutes. Saving the same build again checks the existing copy and leaves it unchanged.

The inspect command shows the client read from each recording and any matching Steam builds known to the renderer. These builds are candidates. Use builds to see which copies are on disk. A matching client number alone cannot certify the game files. Studio checks the selected build and its recorded source before capture.

When Steam is updating or the installed version is unsupported, the desktop starts on the newest readable saved build with a capture profile, if available. The list still shows problems in Activity. An explicit job profile retains its own choice. For example, set "build" to "27678042" to request that saved copy on Zephyr even after an update. Keep different clients in separate jobs.

## Check the limits

The automatic export keeps the native measured free-camera checks. A person has not reviewed each automatic image. The original client-pairs command remains available for manual review. Uncertain Ivy forms, unstable views, exterior effects and unresolved color-only evidence can exclude a whole view. Missing classes produce no empty negatives. Check samples before large training runs. An exact rendering mask does not establish accuracy on live gameplay.

## Select individual targets and export for Ultralytics Platform

In **Dataset**, choose **None** and select the classes for this run. Use Ctrl to combine selections. Search by name or key. **Auto** selects measured classes. **All** includes review classes and fine-grained variants. The list includes internal definitions that may have no visible body. Pick one level of detail for a target to avoid labeling it twice. **Annotate** also allows a custom key when a build introduces something new.

Automatic runs save a finished dataset. If any selection says **[review]**, Studio opens Annotate after capture. These jobs store camera candidates in **for-review**. Their measured boxes are filtered to your choices. New jobs with **soul_ready**, **soul_closed** or **deadhead** index the recording every eight ticks. They plan isolated event cameras in the requested interval before any fight cameras. Each event type gets up to max_views attempts per match, capped at 128. Zero uses the cap. Event-only jobs skip fight planning. Explicit fight views still apply only to fights. Event frames stay at the original 1280 by 720 capture size. Resume an older job with its original selection and binaries. Start a new job to use event planning. To review a different source, open a folder of clean screenshots or standalone study captures in Annotate. Keep Studio event proposals with their original job.

Keep the job profile, work folder and for-review folder together. On reopen and export, Annotate checks each proposal against the planned event, original camera receipt, replay digest and selected class. When the local demo is available it checks the file contents too. Event matches retain their assigned split. Legacy event saves without a decision digest retain their boxes and need confirmation again.

Filtering a completed measured dataset still supports subsets. An unresolved mixed job lists the review keys that filtering would discard and stops before creating an output. Export confirmed frames in Annotate first. Platform reuse requires the same verified audit as the uploaded export, even when the image and label files have not changed.

- Draw around visible body pixels only. Select the entity name before dragging. Leave out glow, trails, effects, and fully hidden bodies. Check every selected target before confirming. Exclude uncertain frames. Changing the selection clears confirmations.
- Choose **soul_ready** for a visible open shell. Only matching clean event captures with verified timing and a visible turquoise shell can suggest a box. A regular batch image needs manual review. Leave dark launches out.
- Choose **deadhead** for Graves's visible, damageable skulls. Studio requires a matching serial, living state and enemy bullet health loss for the same skull. A verified repeated depth mask supplies the box. For a proposal, check the visible body and draw the box. A damage event by itself cannot establish the outline.
- Keep a recording in one split. For loose screenshots, put each match in the correct train, val or test folder before opening it. Use a separate match for validation. The editor saves review progress next to the files. Keep them together in the same location.
- Use **Export YOLO** to save confirmed images, labels and marked previews in a new folder. Use **Ultralytics ZIP** inside Annotate to package confirmed frames directly. In the Dataset tab the same button packages an already exported dataset, without pending edits.

From the studio folder in PowerShell, use these commands with your own paths.

```powershell
.\replaylab.cmd entities
.\replaylab.cmd annotate D:\GameStudio\Datasets\First
.\replaylab.cmd platform D:\GameStudio\Datasets\First D:\GameStudio\Datasets\Training.zip
```

For a mixed profile, use `"classes": ["walker", "soul_ready", "deadhead"]`. For the complete list use `["everything"]`. The CLI prints the command to continue in Annotate.

Upload the ZIP in the Datasets section of Ultralytics Platform. Check the detection classes and image counts there before starting training. The root data.yaml references only clean images and their matching YOLO labels. The ZIP excludes previews, replay files, review notes and paths on your computer. The ZIP command and **Ultralytics ZIP** button work offline. Neither starts a cloud operation.

To build the Rust editor, run `cargo build --manifest-path annotator/Cargo.toml --release --locked` from the project root. Copy annotator/target/release/replaylab-annotate.exe beside replaylab.exe. The editor and ZIP writer run independently of Python.

## Run the Rust library commands

Build the editor with `cargo build --manifest-path annotator/Cargo.toml --release --locked` from the checkout root. Put the resulting replaylab-annotate.exe beside the studio directory in a separate test installation. Keep your previous executables with their jobs.

From the studio directory, `.\rust.cmd` accepts `entities`, `local`, `init`, `inspect`, `builds`, `classes`, `save-build`, `import`, `annotate` and `platform` with the original arguments. The commands run inside the Rust editor. Build identification and import use replaylab.exe beside the editor. The original launchers remain available.

Run `python studio/check_native.py annotator/target/release/replaylab-annotate.exe` from the checkout root for a synthetic comparison against the original CLI. The comparison uses Python only as a test driver.

### Run an offline Rust batch

Use the same JSON profile with local match IDs or files and download set to false. The Rust controller runs the existing offline renderer executables. Those executables still require their original capture dependencies. Keep a job with the executable that produced its receipts.

~~~powershell
.\rust.cmd plan example.json
.\rust.cmd run example.json D:\GameStudio\Datasets\Native
.\rust.cmd verify D:\GameStudio\Datasets\Native
.\rust.cmd previews D:\GameStudio\Datasets\Native
.\rust.cmd filter D:\GameStudio\Datasets\Native\dataset D:\GameStudio\Datasets\Subset hero_52
~~~

For a review job, open the job with `.\rust.cmd annotate` and export confirmed frames there. Resume by repeating the original run command. Use the original launcher for review jobs created before support for event cameras.

On Linux, `python3 studio/check_batch.py annotator/target/debug/replaylab-annotate` runs the built controller against temporary fixture executables. It checks the resulting files with the original verifier.


## Offline Windows checks for client 6965 and build 27678042

Run from the Studio directory with the matching replaylab.exe and replaylab-annotate.exe beside it. Use a fresh folder for each new case. The native GUI launcher is `.\rust-studio.cmd`. These commands use existing local matches only. The Linux synthetic tests exercise the same CLI arguments. Windows rendering remains a separate check.

~~~powershell
$work = 'D:\GameStudio\Datasets\EvidenceChecks'
New-Item -ItemType Directory -Force $work | Out-Null
function Write-ReplayProfile($File, $Settings) {
    $text = $Settings | ConvertTo-Json -Depth 10
    [IO.File]::WriteAllText($File, $text, [Text.UTF8Encoding]::new($false))
}
.\rust.cmd builds
.\rust.cmd local
.\rust.cmd states --preset events
.\rust.cmd states --preset shootable-small
$job = @{matches=@(160831926);classes=@('deadhead');build='installed';download=$false;size=1280;max_views=2}
foreach ($tick in @(3296,41480)) {
    $job.start=$tick
    $job.stop=$tick+1
    $file="$work\skull-$tick.json"
    Write-ReplayProfile $file $job
    .\rust.cmd plan $file
    .\rust.cmd run $file "$work\skull-$tick"
    .\rust.cmd verify "$work\skull-$tick"
    .\rust.cmd coverage "$work\skull-$tick"
}
$job.start=0
$job.stop=4294967295
$job.classes=@('soul_ready','deadhead')
Write-ReplayProfile "$work\events.json" $job
.\rust.cmd run "$work\events.json" "$work\Events"
.\rust.cmd run "$work\events.json" "$work\Events"
.\rust.cmd annotate "$work\Events"
.\rust.cmd export "$work\Events" "$work\Confirmed"
.\rust.cmd coverage "$work\Confirmed" --positives 1500 --instances 10000
$job.classes=@('soul_closed','soul_ready')
Write-ReplayProfile "$work\shells.json" $job
.\rust.cmd plan "$work\shells.json"
.\rust.cmd run "$work\shells.json" "$work\Shells"
~~~

Keep the original job folder in place. Measured event exports retain its local path in the audit so coverage and ZIP creation can repeat the depth checks. The ZIP excludes this path. The event manifest counts retained event pairs, including both proposals and measurements. Review jobs keep original 1280 × 720 images. Only verified depth boxes or manually confirmed frames enter an export. At 640 or 320, measured images receive 280 rows of padding above and below before scaling. Open shells use `orb_window` and closed shells use `orb_closed` with `--before`. Other phases remain unsupported. A proposal with no measurement needs manual review. A contradictory measurement stays held. If all attempts are held, inspect held.jsonl before choosing another window.

~~~powershell
$pair=@('trooper_medic_sapphire','trooper_ranged_sapphire')
$job=@{matches=@(160831735);classes=$pair;build='installed';download=$false;size=640;study_stride=16;max_views=33;min_gap=64;encounters='all';views=@{'160831735'=@(36)}}
Write-ReplayProfile "$work\pair.json" $job
.\rust.cmd run "$work\pair.json" "$work\First"
.\rust.cmd verify "$work\First"
$job.classes=$pair+@('hero_6')
Write-ReplayProfile "$work\expanded.json" $job
.\rust.cmd expand "$work\expanded.json" "$work\First"
.\rust.cmd expand "$work\pair.json" "$work\First"
.\rust.cmd expand "$work\expanded.json" "$work\First"
.\rust.cmd coverage "$work\First"
$job.classes=@('all')
Write-ReplayProfile "$work\all.json" $job
.\rust.cmd expand "$work\all.json" "$work\First"
.\rust.cmd expand "$work\all.json" "$work\First"
$job.classes=$pair
$job.matches=@(160831735,160831926)
$job.validation=@(160831926)
$job.views=@{}
Write-ReplayProfile "$work\waves.json" $job
.\rust.cmd collect "$work\waves.json" "$work\Waves" --max-matches 1 --max-downloads 0
.\rust.cmd collect "$work\waves.json" "$work\Waves" --max-matches 1 --max-downloads 0
.\rust.cmd coverage "$work\Waves"
.\rust.cmd platform "$work\Waves" "$work\Waves.zip"
~~~

Check the original capture at tick 19628, view 36. Abrams #95 serial 300 must be absent in rendering and the reconstructed actor mask. A missing label alone cannot establish that. The earlier baseline was 67,820 pixels. Studio only checks the renderer's selection receipt and the evidence it receives.

The active revision is named in active.json. Expansion adds permanent IDs without recapturing prior images. The first three IDs in this example stay 0, 1 and 2. Legacy images without exclusion evidence require review before packaging. Use an independent match for validation. ZIP creation requires usable training and validation images. Either match may yield no evidence in a real replay.

Collection checkpoints one match at a time in collection.json. Run the same command to continue. The default goals require both 1,500 training positives and 10,000 instances for every selected class. A zero count is still a deficit. Use `--positives` and `--instances` to change the goals. An unresolved review or disk limit stops the wave. Discovery is off by default. It requires download enabled in the input profile and an explicit discovery limit. A download attempt consumes its allowance before the request.

### Select recorded states

The Rust editor and Studio use the same build 6965 catalogue as the renderer.
**Toggle shootable** adds gun targets. Press it again to remove those targets
and keep other choices. **Small only** replaces the selection with gun targets
except the large objectives, including shrines. **Small + souls** also selects
the open-shell reward. A shot at an orb claims a reward. The gun damage marker
requires evidence of damage.

~~~powershell
.\rust.cmd states --search "Soul orb"
.\rust.cmd states --search "Skull state"
.\rust.cmd states --search "Slide trap"
.\rust.cmd states --preset shootable-small-with-souls
~~~

Search returns stable keys and display names. Use the keys in the profile.
The catalogue includes named roles, replay types, declared booleans and numeric
states observed in five recordings. Some are invisible game logic. A replay
field alone does not establish a visible object. Check a review frame before
including it in a dataset. Selecting a whole type includes all of its states.
To isolate a single state, select just that state. Specific hero selections
take precedence over the generic player type.

`["all"]` keeps the measured selection. `["everything"]` includes the full
replay catalogue. The latter is useful for inventory and editing. Many choices
cannot produce positive training images. For a large selection the engine reads
the ordered keys directly from the pinned `work/render-classes.json` in the
job folder. Use `expand` to append classes to the ID map of a verified dataset.
It preserves previous ID assignments and existing image and label files.

### Continuous collection

Without `--continuous`, the match limit applies to one invocation and defaults to one. In continuous mode, `--max-matches` caps the whole collection. If omitted, the collector can process the available queue within the other budgets. A rate hold preserves the queue for the next invocation. Continuous mode waits through the interval and service retry deadlines. It checks for a pause every second during a delay. A pause during capture takes effect between matches. Use the same profile and output to resume. These examples only use the local matches in the preceding profile.

~~~powershell
.\rust.cmd states --preset shootable-small-with-souls
$dest = "$work\Continuous"
$collect = @('collect', "$work\waves.json", $dest, '--continuous', '--max-matches', '2', '--max-downloads', '0', '--positives', '1500', '--instances', '10000')
.\rust.cmd @collect
.\rust.cmd coverage $dest --positives 1500 --instances 10000
Get-Content "$dest\collection.json" -Raw | ConvertFrom-Json | Select-Object reason,pending,splits

# From another PowerShell window while collecting, using the same $dest
New-Item -ItemType File -Force "$dest\pause.request" | Out-Null
# Once paused, resume from the original PowerShell window
Remove-Item "$dest\pause.request"
.\rust.cmd @collect
~~~

Continuous mode exits nonzero when review is needed, a limit is reached or the queue runs out before both goals are met. The small offline example will usually exhaust its limit. Check the saved reason. A pause exits normally. Increase the absolute limits to grant more work. Match attempts that yielded no eligible frames still use a slot. Newly assigned continuous matches ending in 8 go to validation and those ending in 9 go to test, with other IDs used for training. Explicit validation and test assignments take priority. Existing wave assignments stay fixed.

Discovery requires a profile with `download` enabled and a `--discover` value from 1 to 100. Each refresh takes up to that many unseen IDs from the latest feed. For a bounded run, specify a positive `--max-downloads`. Two consecutive empty refreshes end a bounded run. The default `--max-pages` allows eight continuous discovery attempts per job. Throttled requests and interrupted downloads count as attempts. The default request interval is ten seconds. Verified local recordings can resume without another download. An unavailable ID retains its reason and becomes eligible if its recording later appears locally.

To keep requesting new public matches, use a fresh work folder and run the first two commands once. The Small + souls preset adds the open shell to the small gun targets. Use `shootable-small` for gun damage only. To omit Abrams too, append `--exclude hero_6` to `init`. Inspect the saved class keys before starting.

~~~powershell
New-Item -ItemType Directory -Path .\Collection
.\rust.cmd init .\Collection\small.json --preset shootable-small-with-souls --download --budget-gib 48 --reserve-gib 5
(Get-Content .\Collection\small.json -Raw | ConvertFrom-Json).classes
$job = '.\Collection\dataset'
$collect = @('collect', '.\Collection\small.json', $job, '--continuous', '--discover', '20', '--until-covered', '--positives', '1500', '--instances', '10000')
.\rust.cmd @collect
~~~

`--until-covered` removes the page and download caps. After two empty refreshes the collector waits five minutes before checking again. Replay storage, disk reserve and an optional `--max-matches` still apply. The library needs 2.25 GiB of staging room within its budget. Output frames take additional space. Increase the storage budget in the profile to continue after reaching it. Keep the same job path. A class that never appears or needs a human decision can keep this running indefinitely. Use `pause.request` to stop between matches.

In another PowerShell window in the same folder, check the queue and review the next unfinished recording.

~~~powershell
$job = '.\Collection\dataset'
.\rust.cmd coverage $job
.\rust.cmd reviews $job
.\rust.cmd annotate $job
~~~

Confirm a frame only after checking every selected visible object. Use **Exclude and next** for an unusable image. Use **Confirm empty and next** only for a valid background image. Continuous collection can work on other recordings while a review is open. It picks up saved decisions between matches and during cooldowns. After it exits, rerun `.\rust.cmd @collect` in the first window to apply them. Unfinished recordings contribute zero examples and block Platform export. Keep the wave folders with the collection for verification.

The class map reserves IDs even while the first recording is awaiting review. When increasing the selection, pause collection, create another profile with the same capture settings and use the same job path. After the first published revision you can preview the expanded map with `.\rust.cmd expand .\Collection\more.json $job`. This appends new IDs and leaves older label files untouched. Run `collect` with that profile to gather examples for the new classes. The original selection stays attached to recordings awaiting review.

ReplayLab stores a separate copy of the label files for each published revision. Unchanged PNGs in the revisions folder can share disk space through hard links. Treat those revisions as read-only. Export to a new folder for editing. Images in the source and review folders stay independent.

## Optional Platform panel on Windows

Opening **Platform** in Annotate makes no network request. **Connect** checks the workspace that issued the API key. The first successful connection saves the key in Windows Credential Manager under `ReplayLab/Ultralytics/v1`. Leave the field blank on subsequent connections. **Switch account** resets the form. To remove the saved key, delete its entry in Windows Credential Manager.

1. Choose a completed YOLO export folder. For reviewed jobs first use **Export YOLO** to write confirmed frames. Changes in the editor are excluded until you export again.
2. Enter a new dataset slug. **Upload private dataset** validates the export and packages it in a temporary directory on a background thread. It creates a private detection dataset and reads it back before requesting a signed URL. The workspace, ID, slug, privacy, task, class order and local fingerprint must match before the transfer and ingestion. If a transfer fails after creation, the remote dataset may remain empty. No automatic retry or deletion occurs.
3. **Check / reuse** checks ingestion and compares the workspace, dataset ID, ordered classes, split counts, annotations, stored fingerprint and verified revision. Repeat this check if the dataset is processing. Use a fresh slug for a changed dataset. Local bindings live under `%LOCALAPPDATA%\ReplayLab\Platform`. The fingerprint tracks what ReplayLab sent. It cannot independently verify every byte stored by the service.
4. Enter an existing detection project and model slug, GPU type, base weights, epochs, image size and batch size. **Estimate cost** shows the payer, rate, estimate and any replacement warning. Actual duration can raise the bill above the estimate.
5. **Approve charges and start once** is the only billable action. It checks the export, remote dataset, model, settings and estimate again. A changed estimate requires new approval. **Check training** reads current status on demand. An uncertain start blocks subsequent starts for that model on this machine. Check the Platform dashboard before taking further action. There is no automatic retry.

The [Platform REST reference](https://docs.ultralytics.com/platform/api/) describes the service contract. This integration has synthetic transport coverage only. Windows credential storage, storage provider compatibility, ingestion and billing have not been tested with a live account.
