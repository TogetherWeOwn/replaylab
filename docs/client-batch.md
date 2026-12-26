# Capture an offline replay batch

Use `client-batch` to collect free-camera views from the installed replay client. The command records candidates for review. It cannot approve a frame or write training labels.

## Start small

Use the Windows release build, a complete supported game installation and the [offline planner prerequisites](offline-plan.md). Leave Steam running and close Deadlock. Create an output parent outside the game. Keep the executable and the recording library for restarts.

Public replay batches and event batches use the Rust executable for both planning and capture. A fresh worker loads the checked installation in its own process. It leaves the recording and game files untouched. An unsupported build, mismatched recording or failed offline check stops the capture.

To diagnose one view from a plan, set `$game` to the installed `Deadlock\game` directory and `$demo` to the verified recording. Use a new folder for the result.

```powershell
& $lab check-capture --game $game --demo $demo --plan $plan --view 0 --device
& $lab replay-frame --game $game --demo $demo --plan $plan --view 0 --measure --no-spectator-glow --output "$work\review-0"
```

The first command verifies the game files, recording, camera and initial playback tick. The second saves one review image, its camera receipt and depth evidence. For selected classes, use the batch command below. It derives the unit and team list from the active game catalog.

Use one of these PowerShell commands for each new directory. Replace the paths and match number with your own.

```powershell
$lab = ".\target\release\replaylab.exe"
$work = "D:\ReplayLabReview"

& $lab client-batch "$work\first" --plan "$work\study" --limit 2 --no-spectator-glow
& $lab client-batch "$work\varied" --plan "$work\study" --varied --limit 3 --no-spectator-glow
& $lab client-batch "$work\chosen" --plan "$work\study" --views 7,68 --no-spectator-glow
& $lab client-batch "$work\local" --matches 160591075 --encounters neutrals --limit 2 --no-spectator-glow
& $lab client-batch "$work\download" --download 1 --max-lookups 2 --budget-gib 12 --encounters neutrals --no-spectator-glow
```

* `--plan` reuses a complete offline study. Repeat it for distinct matches. With one plan you can choose up to 32 distinct zero-based entries in `views.json` using `--views`. The shorter queue uses different positions.
* `--matches` builds new plans from the verified library. Use commas to list more than one completed match.
* Only `--download` looks for new public recordings. Both the match count and the lookups are upper limits. A public feed may have no compatible recordings. Some downloads use HTTP. A local digest detects later edits but cannot authenticate an unsigned source.
* By default ReplayLab takes the first three cameras in each verified plan queue, or fewer if the queue is shorter. `--limit` accepts 1 through 32 and counts attempts, including held views. `--per-zone` controls how many entries to plan per screen region for a fresh study.
* `--no-spectator-glow` asks the client to turn off its spectator highlights for players and troopers. ReplayLab checks those settings during measurement on supported builds. Inspect other effects in the original color image.
* `--render-classes trooper_medic_sapphire,trooper_ranged_sapphire` keeps Sapphire medics and ranged troopers. Use it with `--no-spectator-glow`. The client suppresses other heroes, NPCs, Deadheads and supported drawable props before the color and depth passes. ReplayLab checks the selected classes, actor IDs and measured pixels before export. The map stays intact. Particle effects can be independent of their owner. Inspect the original frame for those effects. A resumed batch keeps its saved selection.

## Check a short-lived target

Use an index made with `--npcs --event-evidence --stride 8` from the same recording and game build. For a Deadhead, run the following command on a recording with a verified bullet hit.

```powershell
& $lab event-batch $index "$work\skulls" --match-id 160831926 --kind deadhead --render-classes deadhead --limit 2
```

The renderer checks the skull's lifetime, health, state and team against a gun hit. A measured example requires a single visible body with a matching identity across repeated depth passes. Open the resulting frame alongside its recorded bounds before a large run.

For an orb, choose `--kind orb --render-classes soul_ready` for the open window or `--kind orb --before --render-classes soul_closed` for the earlier closed window. Both commands can also take the same list of multiple selected classes. The target must belong to the requested phase even when the list includes both phases.

Without a subclass filter, Studio rotates between orb subclasses before spending the camera search budget. It starts with subclass `494398941` when present. This is the trooper orb in the verified open and closed controls. Use `--subclass` to study one family. Isolation, capture timing and the visual checks below still apply to every candidate.

A selected orb batch checks the recorded slot, serial, launch and state against the render inventory. If the image lacks a recognizable open shell, the open candidate stays in the batch as `held`. If an open shell appears during the closed interval, that candidate is held too. Studio repeats those checks when it verifies a proposal from this batch. The visual check covers the teal open shell. Other colors can go unrecognized. A closed shell still needs visual confirmation. An empty view never establishes a closed shell.

On the verified Deadlock client 6965, Steam build 27678042, a soul orb can have no drawable actor mesh. Its shell is a particle effect. New orb batches start 275 ticks before the target, run the game's own effect clock through the launch and use the update rate and interpolation ratio from `citadel/gameinfo.gi`. At the target, the renderer freezes the clock for the remaining visibility passes. The settings apply only inside the replay worker. Other event kinds and older plans keep their previous seek.

### Check the open and closed orb from one launch

Use the original match 160831926 and its event index. Use a fresh folder for each run. These commands exercise the same renderer as a normal event batch.

```powershell
& $lab event-batch $index "$work\open" --match-id 160831926 --kind orb --start 5448 --stop 5449 --limit 1 --subclass 494398941 --render-classes soul_ready
& $lab event-batch $index "$work\closed" --match-id 160831926 --kind orb --start 5424 --stop 5425 --limit 1 --subclass 494398941 --render-classes soul_closed --before
```

Look in each `view-000000\capture` folder. `arrival.png` is the first draw at the target. `frame.png` is the first measured image after 64 more draws at that same tick. The two shots use different camera angles. Both should show entity 3256, serial 82. The earlier shell is dark and intact. The later one has a bright opening. For a diagnostic run, add `--orb-history` and use a new folder. It holds every result, even if a shell appears. To isolate the effect of selection, omit `--render-classes` and its value.

The `history` entry in `result.json` records the seek, first observed engine tick, two open-shell bounds and six resource checks. The index can be coarser than playback. The client must see the requested slot and serial by the first indexed observation. In the example, both report engine tick 9189. When the client sees the orb too late, the batch holds the view. A readable file does not establish that the effect was drawn. A null box means the teal open shell detector found no match. A closed orb and an empty view can both return null.

The command produces review candidates. It writes no training labels. Preserve `arrival.png` with the original capture. The reviewer checks its digest for these plans.

## Trace hero positions and aim

Run `hero-track` on a verified match in the local library. This reads replay packets without starting the game. Use a new output file. The default keeps every eligible tick. For a smaller file, use `--stride 64` to sample once per second or add `--offset 32` to shift those samples by half a second.

```powershell
$lab = ".\target\release\replaylab.exe"
& $lab hero-track 160831735 D:\ReplayLabReview\match.jsonl
```

The first line records the match, client, recording hash, sampling grid and active play boundaries. Each following line groups living heroes by replay tick. It includes the engine tick, entity number, serial, team, hero ID, position and eye angles in degrees. The eye angles describe recorded aim. The replay spectator computes its own camera. Use [hero-batch and hero-heatmap](hero-follow.md) to render that view or map the observations.

A player must remain in the stream under the same identity for the eight ticks before capture. The trace skips pauses, gaps, dead heroes and incomplete observations. It can read verified historical recordings for analysis. Rendering still requires an installation that matches the recording.

## Start with part of a long match

`--limit` controls how many views the client attempts after planning. To reduce the number of replay moments that need pose checks, use [a study part](offline-plan.md#split-a-large-study) with `--matches` or `--download`. Both `client-batch` and `engine-batch` support it. For example, take every fourth eligible moment from a local recording and attempt two views.

```powershell
& $lab client-batch "$work\part1" --matches 160651608 --study-part 1/4 --limit 2 --varied --no-spectator-glow
& $lab client-batch "$work\part1" --resume
```

Use the same match ID in a new directory for the next part. A new download can select a different match. An existing `--plan` already contains its camera selection. Resuming reads the saved part from the batch. Neither command accepts a new part. Keep all views from the same recording in one dataset split.

## Try different subjects

Use `--varied` with a plan, local matches or a download when the first few queue entries repeat the same fight. ReplayLab ranks every eligible camera in each study. A choice can fall outside the short list in `queue.json`. The queue stays intact, and the same spacing and screen region limits apply.

ReplayLab first favors cameras where resting Drain Creatures are well behind the lens or absent. It then favors unit classes attempted fewer times in this match. Among comparable views it prefers clearer subjects and different heroes and screen regions. These are estimates. A clipped subject can still be selected, and the client still measures every chosen frame.

The order starts over for each match. Held attempts count toward the limit. Use `--views` instead to select specific cameras. On restart use only `--resume`. ReplayLab checks the saved selection mode and camera order before reusing captures.

## Resume

```powershell
& $lab client-batch "$work\first" --resume
```

Run this with the same executable, installation, recording library and plan paths. Supply no selection flags on resume. The batch records the input choices before planning. A restart uses only those local inputs. A complete capture can rebuild an unfinished review. A completed review is checked against a reconstruction of its five files. A changed input or a missing file in a completed review stops the run. Keep the original folder for diagnosis and use a new folder to change cameras or builds.

## Inspect the results

Read `summary.json` after the batch succeeds. Each row gives the match, study view, tick and outcome. A camera with a review has a relative `selection` path and a digest. Open `frame.png`, `frame.320.png` and `frame.640.png` next to that file. Check the original scene, including partially obscured targets, edges, distant bystanders and color effects. The separate `ids.png` is diagnostic.

An unsettled actor can produce a `held` row without an image. ReplayLab can also hold a capture when a Specimen's body is hidden, too few body pixels remain to verify contact, or [separate reflections](client-dataset.md#check-transparent-specimen-glass) leave the rim uncertain. If a glass rim touches another Specimen with its own verified glass sample, the batch also holds that view. It checks every glass sample before continuing. Contact with an actor that lacks a matching glass sample stops the batch. Try another angle. A broken file, an installation mismatch or an offline check failure stops the command. See the [color review states](client-dataset.md#check-for-spectator-highlights) before making any selections.

Copy the empty `review-template.json` to a new decision file. Leave the template untouched. Follow [client review and paired export](client-dataset.md) to add only confirmed frames, assign a single split per recording and export with `client-pairs`. Add `--preview` there for separate labeled copies. Keep held and uncertain frames out. No export or training runs automatically.

## Replay types and states

Use a verified local match from the library. Replace 160831926 with a library ID for the installed build. The output inventory must be a new file.

```powershell
& $lab entity-index 160831926 "$work\types-160831926.json"
& $lab replay-types --search 'Skull State'
& $lab replay-types --search 'slide trap' --json
```

The inventory records the client's declared classes, the first tick of each observed state and the first qualifying gun hit per class. A hit requires positive health loss, a player attacker, opposing teams or a neutral target, and a server timestamp within one tick of the recorded message. One hit demonstrates that a type can take damage. It says nothing about another state of the same type. Open orbs have a separate souls window.

The packaged 6965 list uses both positions of declared top-level boolean flags and the observed numeric values of state, phase, stage, status and mode fields. It includes technical records such as controllers. Some have no pixels. A listed key is a choice for annotation. It never grants automatic approval for a box. An unrecorded numeric state needs an example from the game.

To rebuild the list, use `compile-types` with a new destination followed by the inventory files. The bundled snapshot uses matches 160831735, 160831926, 160917688, 160921701 and 160963135. Its output omits match identifiers, ticks and recording hashes. Each key derives from the class and field names and the state value, so a new observation cannot rename prior choices. YOLO IDs come from the dataset's saved mapping.

For a large selection pass `--render-class-file` with a UTF-8 JSON array of keys to `client-batch` or `event-batch`. Use a file or `--render-classes`, never both. An empty array, repeated key or unknown class stops the run. The resolved list travels with the plan. A resumed client batch uses the stored list.
