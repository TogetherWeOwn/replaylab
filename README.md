# ReplayLab

Private Windows research project for offline Deadlock replay datasets. One class represents one hero identity across teams and viewpoints. A player, ally and opponent with the same hero ID share the same training label. Relationship data stays in local replay metadata.

Keep game assets, replays, generated geometry, captures, datasets, trained weights and local configuration outside this repository. Only use recordings you have permission to process. No live match controls or account credentials are needed.

The implementation is under validation. This repository does not ship a trained detector.

## Run locally

Use stable Rust on Windows with Steam, Deadlock and Source2Viewer-CLI installed. Set REPLAYLAB_VRF to the extractor executable and REPLAYLAB_HOME to an external data directory. Keep generated files outside the checkout.

    cargo build --locked --release
    cargo test --locked --release
    cargo clippy --locked --release --all-targets -- -D warnings
    .\target\release\replaylab.exe doctor
    .\target\release\replaylab.exe prepare
    .\target\release\replaylab.exe index match.dem index-dir --ticks 1920 --stride 0
    .\target\release\replaylab.exe plan index-dir queue.json --fly 3

Explicit ticks supplement the periodic samples. Set stride to zero for a single tick. Row numbers are local to a queue. Always check the tick, target and pose before selecting a row. Use a fresh index directory and queue filename. The optional ignored local_mesh test writes geometry into REPLAYLAB_FIXTURE. Use an isolated copy with maps/dl_midtown.gltf and its external buffers. Never point the test at the active cache.

## Validate a free camera

Use offline playback of the indexed demo only. Choose a zero-based fly row with clear samples. Pause before seeking. On the tested build, seeking to 1791 while paused reached 1792. Check the actual start, apply the camera command from the row and play forward using demo_step_tick 128 for a target of 1920. Read both clocks from the pause message. Then run getpos. A paused camera move can change the angles while leaving the position behind. Repeat the pre-roll if either clock or the camera disagrees.

Record the exact setpos and setang output as a single quoted --getpos argument. Supply --replay with the original demo. See capture --help for the other required inputs. The capture command reads supplied evidence. It does not operate the game or prove that a screenshot came from the reported instant. Fly readbacks must match the plan within 0.032 game units per axis and 0.01 degrees per angle. Player views have no equivalent pose check yet.

Photo mode can hide the pause panel in Fly Cam. Check the actual image for residual overlays and return photo mode to its starting value. A clean view can still contain a corner watermark. Keep candidates pending until every visible instance is accounted for at each output size. Never use a projected center as a box. Keep all views of a match together. Team and observer roles belong only in the audit record.
