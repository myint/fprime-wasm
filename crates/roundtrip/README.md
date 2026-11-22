# roundtrip

Every sequence in [`bench`](../bench), [`example`](../example) and
[`interp`](../interp), decompiled by `fprime-wasm decompile`, and a test that
each still does what its original does.

`src/bin/<name>.rs` is the decompiler's output for `<name>.wasm`, built as
`rt_<name>.wasm`. [`tests/roundtrip.rs`](tests/roundtrip.rs) runs each pair on
the `spacewasm` interpreter under a spread of scripted hosts (command responses,
telemetry and parameter values, serial traffic, time) and requires the same
conversation with the host from both.

```shell
cargo build --release --target wasm32v1-none -p bench -p example -p interp --features wasm
UPDATE_DECOMPILED=1 cargo test -p roundtrip decompiled_sources_are_current
cargo build --release --target wasm32v1-none -p roundtrip --features wasm
cargo test -p roundtrip
```

The second step rewrites `src/bin/` and the `[[bin]]` list in `Cargo.toml`.
Without `UPDATE_DECOMPILED` that test fails instead when the decompiler's
output has changed, which is how to tell a decompiler change changed something.
