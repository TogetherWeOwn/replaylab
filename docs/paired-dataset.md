# Build a paired ReplayLab dataset

Run `paired_dataset.py` next to `pilot_study.py` with Python 3.10 or later. Build the Windows ReplayLab executable first. Keep the matching game installation, recording library, reviewed manifests, decisions, original frames, inset previews, and receipts available. The tool does not launch Deadlock or send input.

## Build both sizes

Use one `reviewed.json` or a JSON array of manifest paths. Paths in the array start at the array file. Choose a new output directory.

```powershell
$lab = (Resolve-Path .\target\release\replaylab.exe).Path
$pin = 'D:\GameStudio\ReplayLabData\small-target-v1-class-order.json'
python .\paired_dataset.py .\reviewed.json .\paired --replaylab $lab --pin $pin
```

The two native exports use the current game files and replay library. The second verification reads the clock evidence, original decisions and candidate identities, approved sizes, label coordinates, class IDs, and match splits. The reviewer must explicitly confirm an empty frame from an empty camera. Reviewed inset pixels must match the saved previews at both sizes. Full-view exports rely on the image hashes written by ReplayLab. A health bar or other HUD requires a new review. The script does not identify HUDs from pixels.

Open `paired/report.json` to see the accepted frames and classes. Inspect `320/npc-review.json` for frames the native exporter held before the paired check. Use `320/data.yaml` or `640/data.yaml` at that location. Each path points to the final directory. Keep both sizes in the same split.

## Check existing exports

To check a current pair, add `--existing .\export320 .\export640`. The current build and original replay checks still apply.

For historical diagnostics, specify the captured client explicitly. This example uses a previously reviewed pair from client 6938.

```powershell
$old = 'D:\GameStudio\ReplayLabData\quality-v1\update-6938'
python .\paired_dataset.py "$old\book-reviewed\reviewed.json" .\historical --replaylab $lab --pin $pin --existing "$old\book320" "$old\book640" --archive-client 6938
```

The historical check uses both saved active-play windows. It does not reparse old replays under a new game client. Approved copies go in `archive-6938-320` and `archive-6938-640`. Keep them separate from current training data.

Exit code 0 means the complete pair passed. Exit code 1 means a check failed and no new pair was published. Exit code 2 saves only a hold report for a pair that lacks clear review evidence. Neither success nor a high sample count measures the visual accuracy of boxes.

## Test

```powershell
$env:REPLAYLAB_BIN = $lab
python -m unittest -v paired_dataset_test
```

The tests use temporary synthetic records and the compiled executable. They need no game files or recorded matches.
