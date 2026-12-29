# ReplayLab parser patch

Vendored from [source2-demo 0.6.2](https://crates.io/crates/source2-demo/0.6.2), upstream revision f4e6a703588ed5ecafce243386376a5acc98b54c. The crates.io archive SHA-256 is e98470d03f24c829c0d96675802c05fbd3c90269c73d3cfa79cf2d8fc746aa5e. The 68 Rust files, published Cargo manifest, README and both upstream licenses are retained. The dependency is used under the included MIT license.

ReplayLab changed the internal string table key history to store original bytes in both readers. The wire prefix length is a byte count and may split a multibyte character. Joining prefix and suffix before conversion preserves valid keys and avoids a string slice panic. The regression test constructs a prefix ending inside a UTF-8 character. Public fields still use strings. The demo files and the Cargo registry remain untouched.

Modified files include src/string_table/mod.rs, src/string_table/rewrite.rs, src/stream/reader/slice.rs, src/parser/demo/svc.rs and src/parser/demo/writer/packet_state.rs. Keep the patch until a released parser passes the reproducer and produces identical indexes on the known recordings.

    cargo test --manifest-path vendor/source2-demo/Cargo.toml --release --no-default-features --features deadlock --lib key_bytes_tests

ReplayLab also records packet entity command 1, which the reader previously skipped. Entity::left_stream() is true after this command and cleared by a creation or update. The observer sequence, entity lookup, stored fields, and writer output are unchanged. Only the sequential demo reader is used for this flag. Changes in src/entity/mod.rs, src/parser/demo/svc.rs and src/parser/demo/writer/entity.rs support this bit. Consumers must still check the picture. A positive health value can survive after the entity has left the stream.

ReplayLab preserves `CUtlBinaryBlock` as `FieldValue::BinaryBlock(Vec<u8>)` in the field decoder and encoder. AnimGraph 2 topology records contain arbitrary bytes. Converting them to UTF-8 replaced bytes and changed the record length. Regular string fields keep their existing behavior. The display reports the binary length. The change touches src/entity/field/decoder.rs, src/entity/field/value.rs and src/display.rs.

    cargo test --manifest-path vendor/source2-demo/Cargo.toml --release --no-default-features --features deadlock --lib binary_block_wire_bytes_round_trip

The client 6938 serializers for m_angRotation and m_playerAngles use qangle_precise with bit count zero. The decoder centers each present 20-bit value at 524288. Omitted axes stay at zero. Encoding reverses the conversion. The previous unsigned interpretation put a body with code 786432 at 270 degrees instead of 90. m_angEyeAngles uses a different, unchanged encoder. The [demofile-net parity notes](https://github.com/saul/demofile-net/blob/main/ENGINE_PARITY.md) describe this representation in Source 2. Four Deadlock replays provided the serializer and heading checks for this patch.

    cargo test --manifest-path vendor/source2-demo/Cargo.toml --release --no-default-features --features deadlock --lib precise_rotation

The fixed-width rows in Deadlock's `genericprecache` and `ActiveModifierHotEntries` tables use 2 and 64 bits. Their storage sizes are 1 and 8 bytes. Reading those byte counts as bit counts moved the start of the next row. Both parsers and the writer now take the wire width from `user_data_size_bits`. If that optional field is absent the reader preserves the previous interpretation. A negative fixed width or one that exceeds the stated capacity fails before parsing.

The regression tests use two adjacent values in each format, including an update to only the first value. The reader and writer share one format in `src/string_table/mod.rs` and `src/string_table/rewrite.rs`. Both creation paths in `src/parser/demo/svc.rs` and `src/parser/demo/writer/packet_state.rs` use the same constructor. The rewrite callback in `src/parser/demo/writer/string_table.rs` propagates invalid widths.

    cargo test --manifest-path vendor/source2-demo/Cargo.toml --release --no-default-features --features deadlock --lib fixed_width_tests

ReplayLab also exposes top-level scalar names and types through `Class::scalar_fields` in `src/entity/class.rs`. This lets the offline catalogue list boolean states for class declarations even when a particular match never created that class. The iterator borrows the decoded table and does not change the decoder.

Deadlock seeks use the recorded checkpoint ticks. After playback skips a snapshot or a jump fails, the next jump reconstructs state before applying later deltas. A checkpoint can omit tables and carries no table definitions. The reader applies earlier table definitions, updates and row snapshots in recorded order. It checks the next command's tick before reading its payload. An incomplete compressed payload beyond the target fails only when requested.

Ordinary playback retains packet updates while still applying string-table changes from skipped checkpoints. Receiving a shorter list removes stale children, while rewriting a count keeps the original values available to the writer. Tests cover gaps, retries, restored observers, list shrinkage and baseline rewrites.

    cargo test --manifest-path vendor/source2-demo/Cargo.toml --no-default-features --features deadlock,entity-field-updates --lib
