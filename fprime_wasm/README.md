# fprime-wasm

Create and inspect [F Prime](https://github.com/nasa/fprime) Wasm sequence
projects.

```shell
cargo binstall fprime-wasm   # prebuilt binary. `cargo install fprime-wasm` builds from source
cargo binstall wasm-opt
```

## `init`

To initialize a fprime-wasm project:

```shell
mkdir ref-sequences && cd ref-sequences
fprime-wasm init
```

Scaffolds a sequence crate with all the supporting boilerplate.

[VS Code](https://code.visualstudio.com) is the recommended editor for
a generated sequences project.

## `add`

To add a new sequence:

```shell
fprime-wasm add safing
```

Creates `src/bin/safing.rs` and `tests/safing.rs`.

## `build`

```shell
fprime-wasm build
```

Compiles the sequences to `target/wasm32v1-none/release/*.wasm`. The only place
the Wasm target and the `wasm` feature are named, so a sequence author types
neither.

Both are needed together, and this is why `[build] target` is *not* in the
scaffolded `.cargo/config.toml`: it would apply to `cargo test` too, and a
`wasm32v1-none` test binary cannot be built at all because libtest needs `std`.
Leaving the host as the default target is what lets a sequence project have
ordinary host tests. `--debug` builds the unoptimised modules.

## `test`

```shell
fprime-wasm test [FILTER]
```

Builds the sequences, then runs the tests in `tests/`. Each test runs a compiled
sequence on the `spacewasm` interpreter and checks the conversation it has with
the spacecraft — the commands it sends, the responses it gets, the telemetry it
reads. `--no-build` uses the modules already on disk; `--debug` tests the debug
build.

The second half is a plain `cargo test`, so `cargo test` and an editor's test
runner work directly too.

## `verify`

```shell
fprime-wasm verify
```

Builds the sequences, then loads each module into a
[`spacewasm`](https://github.com/nasa/spacewasm) interpreter and sizes it
against `sequencer.toml` limits. `--no-build` uses the modules already on disk.

```
Limits (sequencer.toml): memory 8192 B, heap 8 pages, code 256 pages, operand stack 1024 words, page 8192 B

  Module                   Bytes  Memory  Heap  Code  Fits
  -----------------------  -----  ------  ----  ----  ----
  cmd_no_args                122     516     2     1  ok
  example                    641     941     2     2  ok
  mixed_max                 1956    1004     2     6  ok
  tlm_scalar_x8              973     788     2     3  ok

All 4 modules fit.
```

Nothing is executed: `verify` decodes the module, links it against the
`fprime_v1` host interface, instantiates it and stops before the first
instruction — everything the on-board interpreter checks at load time. That is
what makes it a cheap CI gate: exit status is non-zero if a module will not
load or overruns a budget, and no sequence has to be driven anywhere to find
out.

Two settings can only be sized by running a sequence, so they are not here:
`stackSize` (the operand stack's depth) and the guest stack. `fprime-wasm test`
measures both, along with what the sequence actually does.

`--verbose` expands each module: every budget's utilisation, and the guest and
interpreter figures.

### JSON

```shell
fprime-wasm verify --json | jq '.modules | max_by(.guest.declared_bytes) | .path'
```

`--json` reports the same run as one document on stdout, diagnostics on
stderr: `{schema, limits, modules, errors, summary}`, one entry per module
under `modules` with the same figures the tables show. `limits` echoes
`sequencer.toml` whole, `stackSize` included — it is the configuration, not a
measurement.

## `decompile`

```shell
fprime-wasm decompile target/wasm32v1-none/release/worker.wasm
```

Turns a compiled sequence back into Rust, in the sequencing DSL it was written in.
A module keeps no names, but it keeps everything it says to the spacecraft: each
command is an encoded `Fw::ComBuffer`, each channel and parameter read names its
id, each event carries its message. Read against the deployment's dictionary,
those come back as the calls the source made:

```rust
#[fprime_main]
pub fn main() {
    set_fail_mode(FailMode::Permissive);
    let serial_in_0 = serial_in!(u32, 0);
    let serial_out_0 = serial_out!(u32, 0);
    loop {
        let received = serial_in_0.recv_block();
        let time = now();
        let response = CdhCore.cmdDisp.CMD_NO_OP();
        let (events_dropped, _) = CdhCore.events.EventsDropped();
        let instruction_fuel = Ref.wasmSeq.INSTRUCTION_FUEL();
        if response == CmdResponse::Ok {
            message(EventSeverity::ActivityHigh, "handled a request");
        } else {
            message(EventSeverity::WarningHi, "the dispatcher refused a no-op");
        }
        rsleep(1_000_000);
        let time_1 = now();
        serial_out_0.send(time_1.seconds + (instruction_fuel as u32 + (received + events_dropped as u32)) - time.seconds);
    }
}
```

Inside a sequence project the project's dictionary and crate name are the
defaults; elsewhere pass `--dictionary <path>` and `--crate <name>`. `-o <path>`
writes the source to a file, for example `src/bin/<name>.rs` to build it again.

The module is walked symbolically rather than pattern-matched, so it does not
matter how the optimiser spelled a command or a field read. Library code (the
deserialisers, `memcpy`, the checks a DSL call makes for you) is folded away, and
a checked command's `CmdFailed` panic becomes the plain call it came from.

What does not come back:

* Names. A value read from a channel or parameter is named after it; everything
  else is `t0`, `v0`, and so on.
* Structure the compiler removed. Helper functions are inlined, `if`s may be
  reordered, and struct literals list their fields in wire order. A loop over a
  range whose counter nothing else touches comes back as a `for` over the values
  the counter takes (`for _ in 0..5` may have been `for _ in 1..=5`); a loop that
  makes no host calls, like the library's copy loops, comes back unrolled; a loop
  that tests before its body is a `while`; any other loop is a `loop` with
  `break`s.
* A serial port's type, beyond what its width and the library's checks show: an
  integer of that width, a `String<N>`, or otherwise `[u8; N]`.
* Messages formatted at run time (`print_message!`), and anything else the
  decompiler cannot follow. Those are kept as `unsafe` reads and writes of
  linear memory, and listed at the top of the output.

Release builds decompile best, since that is where the constants have been
folded. A `--debug` build comes back mostly as low-level code.

### With a symbol file

A module keeps no names, but its `spacewasm` symbol file does. `spacewasm link`, used
as the Cargo linker, writes `<bin>.sym` (in `target/wasm32v1-none/release/deps/`) when
the profile has `debug = true` and `strip = false`; `spacewasm split` writes one too.
`decompile` reads `<module>.sym` beside the module, or in the `deps/` directory beside
it, without being asked; `--symbols <path>` names another, and `--no-symbols` ignores
them. With one:

* each call to the spacecraft says the line of the source that made it, as a
  `// line 35` comment (with the file, for a call made from another one);
* serial port handles, received values, channel and parameter values, times and
  command responses are named as the source named them, when exactly one variable
  declared on the call's line fits;
* functions decompiled alongside `main` take their source names and parameter names.

Loop counters, flags and other values the optimiser computed keep made-up names: no
call ties them to a line. A symbol file for another build of the module is refused.

[How the decompiler works](src/decompile/README.md), with worked examples.

## `sequencer.toml`

`init` writes one at the crate root, holding the limits `verify` sizes against
and `test` runs under. Edit it to match the deployment that will fly the
sequences:

```toml
# Per WasmSequencer component instance (Svc::WasmSequencer::Config)
[config]
heap_pages = 8            # heapPages
guest_memory = 8192       # guestMemorySize, bytes
stack_size = 1024         # stackSize, 32-bit words
max_code_pages = 256      # maxCodePages
max_guest_modules = 8     # maxGuestModules

# Build-time configuration (set across deployment/project)
[constants]
page_size = 8192          # WASM_SEQ_SPACEWASM_PAGE_SIZE
event_message_max = 128   # Wasm.GUEST_EVENT_MESSAGE_SIZE
serial_ports = 5          # Wasm.MAX_SERIAL_IN_PORTS / MAX_SERIAL_OUT_PORTS

# `fprime-wasm test` settings: only a run uses these, since `verify` does not execute
[test]
max_instructions = 10000000
stack_sample = 1
```

`--limits <path>` measures against a different file, for trying a
configuration out without editing the tracked one. A deployment with more than
one `WasmSequencer` instance wants a file per instance; a test names the one it
is about with `#[fprime_test(sequence = "safing", limits = "sequencer-payload.toml")]`.

## License

Apache-2.0
