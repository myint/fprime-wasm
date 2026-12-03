# decompile_fuzz

Fuzzing for `fprime-wasm decompile`, two ways.

## Robustness: `decompile_fuzz`

Each input is checked for three
properties: the decompiler does not panic (refusing an invalid module with an
error is fine), finishes within 10 seconds, and returns source that parses as
Rust (`syn::parse_file`).

Inputs come from five strategies:

| Strategy | Input |
|---|---|
| `consts` | A real sequence with `i32.const`/`i64.const` immediates rewritten in place: addresses, ids, lengths, codes |
| `data` | A real sequence with data-segment bytes rewritten: encoded commands, strings, messages |
| `mutate` | A real sequence through `wasm-mutate`'s structural mutations |
| `bytes` | A real sequence with arbitrary bytes overwritten, mostly invalid |
| `smith` | A `wasm-smith` module against the `fprime_v1` imports, WebAssembly 1.0 plus mutable globals and custom page sizes |

The real sequences are the release builds of `bench`, `example` and `interp`,
so build those first. A quarter of the cases run without the dictionary.

```shell
cargo build --release --target wasm32v1-none -p bench -p example -p interp --features wasm
cargo run --profile fuzz -p decompile_fuzz -- --seconds 300
cargo run --profile fuzz -p decompile_fuzz -- --strategy smith --seeds 100000 --start 5000
```

Use `--profile fuzz`, not `--release`: the workspace release profile aborts on
panic, so a panic could not be caught and reported. The `fuzz` profile also keeps
overflow checks, which find arithmetic bugs a release build would wrap past.

Every case is a strategy and a seed. A failure prints the flag that reproduces it
and writes the input, minimized with `wasm-shrink` where that works, to
`target/decompile_fuzz/<strategy>-<seed>.wasm`:

```shell
cargo run --profile fuzz -p decompile_fuzz -- --repro smith:299
fprime-wasm decompile target/decompile_fuzz/smith-299.wasm
```

With `DECOMPILE_FUZZ_DUMP=1`, `--repro` writes the unminimized input first, for
a case that takes the process down rather than failing a check.

`cargo test -p decompile_fuzz` runs 150 seeds of each strategy.

## Differential: `decompile_diff`

Random sequences in the DSL against the `Ref` dictionary: commands with random
arguments (strings longer than their capacity included), channel and parameter
reads feeding conditions and arguments, nested `if`s, counted `for` loops,
`recv_poll`/`recv_block`/`send` on serial ports, sleeps, events, either fail
mode. Each round writes a batch to a scratch crate under
`target/decompile_diff/fuzzseq/`, builds it through the repository's release
pipeline (`.cargo/wasm-link`, so `wasm-opt` too), decompiles every module,
builds the decompiled sources, and runs each pair on the interpreter under 12
scripted hosts, as `crates/roundtrip` does. A pair must have the same host
conversation and outcome.

```shell
cargo run --profile fuzz -p decompile_fuzz --bin decompile_diff -- --rounds 20 --batch 24 --start 0
```

A seed is a sequence: `--start 4060 --batch 1` rebuilds just that one, and on a
failure the scratch crate is left as it is, original in `src/bin/s<seed>.rs`
and decompilation in `src/bin/rt<seed>.rs`.

Two outcomes are not counted as failures:

* the original overruns its 512-byte guest stack (`-zstack-size=512`): past
  that, what it does depends on where its frames landed;
* the recompiled module overruns it where the original did not. That is printed
  as `STACK`: recompiling changes frame sizes, and with a stack this small a
  sequence near the limit can tip over. It is a real difference on board, but
  one of the compiler's layout rather than of what the sequence says: in seed
  970002096, folding `[x as u8, x as u8]` to `[255, 255]` (with `x` known to
  be `u32::MAX`) grows `main`'s frame from 432 bytes to 512, and dropping an
  unrelated command from the original shrinks it by the same 80. So the
  recompiled module is built again with a 4096-byte stack and compared once
  more, and a difference then is a failure. When the decompilation reads and
  writes the original's own addresses (`__MEMORY`, from raw code), a bigger
  stack would move its data under those addresses, so the original is rebuilt
  with the bigger stack too, decompiled again (as `rb<seed>`), and the two
  compared instead; a failure there leaves that decompilation in
  `src/bin/rb<seed>.rs`, of the original built into `target-stack/`.

Either module overruns its stack also when its stack pointer goes below 0: a
raw `main` can need a frame bigger than the whole stack.

