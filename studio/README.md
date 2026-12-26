# Generate a Deadlock YOLO dataset

Use Windows, the matching ReplayLab build, Python 3.11 or later with Tk, Steam, and the stock game. Close Deadlock. Keep Steam available for the offline renderer. Run these commands in PowerShell from the studio folder beside replaylab.exe.

## Start with two recordings

1. Check the game and library.

~~~powershell
.\replaylab.cmd builds
.\replaylab.cmd local
.\replaylab.cmd classes
~~~

2. Use the included example for the two local 6965 matches on Zephyr. Change the IDs for a different library. Use a new folder for each set of options.

~~~powershell
.\replaylab.cmd plan example.json
.\replaylab.cmd run example.json D:\GameStudio\Datasets\First
.\replaylab.cmd verify D:\GameStudio\Datasets\First\dataset
python check_export.py D:\GameStudio\Datasets\First
~~~

The plan command prepares the camera study. The run command also prepares it if needed. Run the same command after an interruption. Completed exports are verified in place. Incomplete batches go through the native replay checks before reuse.

3. Open dataset\data.yaml in your trainer. Images contain no HUD or boxes. The images and labels folders use matching filenames. The classes in classes.json follow data.yaml in order, starting at zero. Inspect audit.jsonl for original camera coordinates, ticks, pixel counts and boxes. Read held.jsonl for skipped frames. Keep the work folder to check against original engine masks.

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

## Check the limits

The automatic export keeps the native measured free-camera checks. A person has not reviewed each automatic image. The original client-pairs command remains available for manual review. Uncertain Ivy forms, unstable views, exterior effects and unresolved color-only evidence can exclude a whole view. Missing classes produce no empty negatives. Check samples before large training runs. An exact rendering mask does not establish accuracy on live gameplay.
