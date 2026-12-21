# ReplayLab parser patch

Vendored from [source2-demo 0.6.2](https://crates.io/crates/source2-demo/0.6.2), upstream revision f4e6a703588ed5ecafce243386376a5acc98b54c. The crates.io archive SHA-256 is e98470d03f24c829c0d96675802c05fbd3c90269c73d3cfa79cf2d8fc746aa5e. The 68 Rust files, published Cargo manifest, README and both upstream licenses are retained. The dependency is used under the included MIT license.

ReplayLab changed the internal string table key history to store original bytes in both readers. The wire prefix length is a byte count and may split a multibyte character. Joining prefix and suffix before conversion preserves valid keys and avoids a string slice panic. The regression test constructs a prefix ending inside a UTF-8 character. Public fields still use strings. The demo files and the Cargo registry remain untouched.

Modified files include src/string_table/mod.rs, src/string_table/rewrite.rs, src/stream/reader/slice.rs, src/parser/demo/svc.rs and src/parser/demo/writer/packet_state.rs. Keep the patch until a released parser passes the reproducer and produces identical indexes on the known recordings.

    cargo test --manifest-path vendor/source2-demo/Cargo.toml --release --no-default-features --features deadlock --lib key_bytes_tests

ReplayLab also records packet entity command 1, which the reader previously skipped. Entity::left_stream() is true after this command and cleared by a creation or update. The observer sequence, entity lookup, stored fields, and writer output are unchanged. Only the sequential demo reader is used for this flag. Changes in src/entity/mod.rs, src/parser/demo/svc.rs and src/parser/demo/writer/entity.rs support this bit. Consumers must still check the picture. A positive health value can survive after the entity has left the stream.

The decoder source also has one whitespace-only line normalized in src/entity/field/decoder.rs.
