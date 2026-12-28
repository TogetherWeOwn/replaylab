# Check a replay timeline

Use this offline diagnostic with a 64 Hz replay and a fixed 128 Hz simulation. It checks ordered events, including pauses, updates and the final display. It cannot certify images or tell whether observations came from a particular process. Keep the replay digest, launch record, camera, raw trace and frame digest together outside this tool.

Run the tests and print a prediction for a short example.

```sh
cargo test --locked --manifest-path timing/Cargo.toml
echo '10 100 1 1 3' | cargo run --quiet --locked --manifest-path timing/Cargo.toml -- --plan
```

The header holds the engine tick offset, last demo tick, checkpoint count, sorted checkpoint ticks starting at 1, and opening pause tick. Append five numbers per move in this order.

1. Give the number of simulation samples held at the old display.
2. Give the jump target, or zero to play continuously.
3. Give the wait at the jump, or zero to leave it running.
4. Give the destination demo tick.
5. Give 1 to release before moving or 0 to retain the pause during a jump.

Feed the header followed by one measured event per line to the same command without `--plan`. Use the observed order. Retain repeated samples. A half tick is twice the engine time in ticks. Boolean flags are 0 or 1.

| Event | Fields after the letter |
| --- | --- |
| F | Reset, no fields |
| G | State number |
| S | Half tick, server tick, client tick, advance flag, simulation flag, command flag |
| U | Resource update count |
| P | Pause engine tick |
| A | Reached demo tick |
| D | Displayed demo tick, engine half tick |
| R | Release engine tick, half tick flag |
| J | Origin, target, checkpoint or zero |
| T | Jump start target |
| B | Previous tick, packet count, last tick, requested tick, flush flag |
| O | Reported completion tick |
| C | Finish target |

A match returns 0 with event, simulation, packet batch and display counts. A difference returns 1 with the zero-based event position and both values. Missing data, malformed input or an unsupported route returns 2 unless an earlier difference already ended the check. Prediction lines begin with a question mark and cannot serve as observations. See tests/timeline.rs for a complete input.
