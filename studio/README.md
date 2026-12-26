# Generate a Deadlock YOLO dataset

Use Windows x64, a supported Direct3D 11 adapter, Python 3.11 or later with Tk, Steam, Source2Viewer-CLI and the stock game. Close Deadlock. Keep Steam available for the offline renderer. Run these commands in PowerShell from the studio folder beside replaylab.exe.

On Zephyr the tool paths and data library are configured. On a new machine, set REPLAYLAB_HOME to the data folder and REPLAYLAB_VRF to the full path of Source2Viewer-CLI.exe. The build picker uses the game installed by Steam or a saved local copy. Check the game with the builds command before planning. A new game installation can require a lengthy first extraction.

## Open Studio

Keep the four executables beside the studio and native_replay directories. The replaylab-previews.exe helper draws saved labels without launching the game. New batches use replaylab-studio.exe. Keep replaylab.exe and replaylab-batch.exe so existing batches can resume with their original renderer. Double-click studio\studio.cmd. The program uses standard Python libraries and Tk. The Windows installation needs the Python and pythonw commands on PATH.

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

Edit custom.json. Use classes from the classes command. For example, set "classes" to ["neutral_bookmoth", "neutral_library_watcher"]. Use ["*"] for all supported classes. To filter an existing dataset, choose another output folder.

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
