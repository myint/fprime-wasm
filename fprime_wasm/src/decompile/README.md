# How `fprime-wasm decompile` works

`fprime-wasm decompile <module.wasm>` turns a compiled sequence back into Rust, written
in the sequencing DSL the sequence came from. For how to run it and what it cannot
recover, see the [`decompile` section of the crate README](../../README.md#decompile).
This document covers how it works, with two worked examples.

## Why it is possible at all

A release-built sequence has lost its names, its comments and most of its structure. It
has not lost what it says to the spacecraft, because those bytes have to reach the
flight software exactly:

* A command is an encoded `Fw::ComBuffer`: an opcode followed by its arguments,
  serialised big-endian. The dictionary turns the opcode back into
  `Ref.typeDemo.CHOICE`, and the command's formal parameters turn the bytes back into
  `BLUE`.
* A telemetry or parameter read names its channel or parameter id. The dictionary
  gives the name and the type, so each offset into the value buffer is one field.
* An event carries its severity and the bytes of its message.
* A serial `send` or `recv` names its port and how many bytes it moves.

Everything else, such as the arithmetic, the branches and the loops, is ordinary code.
It decompiles structurally into `if`, `match`, `for`, `while` and `loop`.

## The pipeline

```text
 .wasm ──► module ──► exec ──► tidy ──► render ──► .rs
            tree      AST of    readable   Rust in
            + image   symbolic  AST        the DSL
                      values
```

### 1. `module`: read the binary

`module.rs` parses the module with `wasmparser`. Wasm control flow is already
structured: `block`, `loop` and `if` nest, and a branch names an enclosing construct.
So the instruction stream is folded into a tree here, and no later stage has to match
up `end`s. The data segments become the initial memory image: the constants LLVM
placed there, such as encoded commands, event messages and string literals.

### 2. `exec`: symbolic execution

`exec.rs` walks `main` once as a partial evaluator. It does not pattern-match the
optimiser's output; it runs the code over symbolic values and folds whatever is known.

* **Values** are `Sym`s (`sym.rs`): constants, variables, arithmetic, `select`, the
  bytes a host call wrote, and a pointer into a stack frame. Every constructor
  simplifies as it builds, so a value is always in the simplest form known.
  * **Byte swaps:** F´ is big-endian and Wasm is little-endian, so every wire value
    passes through a byte swap that LLVM spells half a dozen ways. Rather than match
    those spellings, `sym::view` tracks which source byte lands in each result byte.
    A reversed copy becomes `Sym::Bswap`, however it was computed.
* **Memory** is tracked one byte at a time (`memory.rs`). Each byte is one of these:
  * a known constant;
  * byte *i* of a stored value (`Part`);
  * byte *i* of a buffer a host call wrote (`Host`);
  * `Unknown`.

  Addresses are absolute or relative to a stack frame (`Addr::Frame`), so a frame's
  contents are tracked even though the stack pointer's value never is. This is what
  lets a command assembled from constant and computed parts, or a value written as
  one `i64.store` and read back as two `i32.load`s, come out as the values the source
  wrote.
* **Library code is inlined.** The DSL's deserialisers, `memcpy`, and the checks a DSL
  call makes on your behalf all dissolve into the reads and writes they made.
* **A branch is resolved in one of three ways:**
  * it **folds**, when its condition is known;
  * it is **dropped**, when it only leads to a panic the DSL already implies (the
    `CmdFailed` after a checked command, say, or `InvalidEnum` on a bad wire value);
  * otherwise it **becomes control flow**.
* **Host calls are lifted** against the dictionary (`layout.rs` gives each type its wire
  layout):
  * a `cmd` call whose buffer decodes against a command's parameters becomes that
    command;
  * a `tlm` or `prm` read becomes a named read whose fields later reads refer to;
  * an `event` becomes `message(severity, "...")`;
  * `serial_send` and `serial_recv` become port operations.

  A call that cannot be decoded stays a raw host call. It is still correct, just not
  pretty.
* **Merges.** Where branches meet, values they disagree on become variables, assigned
  at the end of each branch (a phi, in compiler terms). Memory they disagree on is
  forgotten, but the memory each branch into the most recent merge had is kept, along
  with what each branch held at the constant values a merge variable takes. That is
  what these recoveries draw on:
  * **Hoisted host calls:** LLVM often moves a host call shared by two branches to
    after they join. The call then goes through a pointer chosen at run time, such as
    one `cmd` call for `if c { A } else { B }`. The decompiler takes each branch's
    memory and decodes the call once per branch. Depending on how the choice
    appears, the result is an `if`, a `match` on the variable that tells the
    branches apart, or a `match` on the address itself.
  * **Hoisted loads:** a value both branches wrote and the code reads after they
    join becomes a variable that each branch assigns. This applies only while the
    state is still that merge's result, with nothing forgotten since. Each memory
    carries a stamp, renewed by every merge, loop head and forget, to tell.
* **Loops.** A loop that makes no host calls, such as the library's copy loops, is
  unrolled while its trip count is known. Any other loop is walked to a fixed point
  and emitted as `loop` with `break`s and `continue`s.

The output is an `ast.rs` tree: Rust-shaped statements that still hold symbolic values,
so that names and types are settled only once the whole function has been seen.

### 3. `tidy`: make it readable

The executor emits one labelled block per Wasm block and one `break` per branch, which
is faithful but unreadable. `tidy.rs` rewrites it into code a person would write:

* `if c { break 'b } rest` becomes `if !c { rest }`, and blocks that nothing breaks out
  of disappear.
* Stores and temporaries that only fed values the executor already folded are dropped.
  This step does liveness over variables and memory together. A store is kept only if
  a load that matters might read it.
* **`for` loops:** a loop with a counter that is tested at the bottom is simulated on
  its constants to find the values the counter takes. If that works and the counter
  is not used after the loop, it becomes `for i in a..b`, possibly reversed or with
  `.step_by`.
* **`while` loops:** a loop that tests first (`loop { if !c { break } body }`) is
  prepared for `render` to print as `while c { body }`.
* Breaks are re-aimed at the loop when that is equivalent. A `return` from a final
  loop becomes a `break`. A block that ends the function goes: a `break` out of it is
  a `return`. At the end of the function, `if c { return } rest` is `if !c { rest }`,
  and consecutive guards join with `&&`.
* A block left only from inside one loop in it becomes a flag:
  `let mut found = false; loop { ..found = true; break.. } if !found { rest }`.
* **`match`:** the code after a block that is left by one `break`, not from inside a
  loop, and not by running off its end, moves to that `break`. The code after a
  `match` moves into its one arm that does not jump away, unless it is a loop's step
  and test at the end of the loop's body. Together they put a jump table's code into its arms.

### 4. `render`: print Rust

`render.rs` prints the tree. Wasm has four types and Rust has many, so every expression
carries its Rust type (`Rt`), and casts appear only where two types disagree. A
telemetry field is a `u32` compared against `10`, not an `i32` load compared through
`as u32`. Other details:

* A value read from a channel or parameter is named after it (`commands_dispatched`).
  Everything else is `t0`, `v0` and so on, and `for` counters are `i`, `j`, `k`.
* A channel or parameter read that is used once, by the `if` right after it, is
  written into that `if`.
* What could not be followed is printed as `unsafe { __load::<u32>(...) }`,
  `__store`, or a raw `cmd(...)`, with small helper functions appended. The header
  lists each kind of thing that was left this way. Such code uses the original's
  addresses, so:
  * A `#[used]` static (`__MEMORY`) as big as the original's memory stands in for
    it. `main` first copies the original's data segments into it (`__image`), and
    every address the code reads, writes or hands a host call goes through
    `__at`: from the top of the original's stack up, an address is the original's
    and is looked up in `__MEMORY`. Below it, it is one of the recompiled module's
    own stack frames, which raw code only ever gets as `__frame` pointers. So the
    recompiled module's stack must be no bigger than the original's, as it is when
    both are built with the same `-zstack-size`.
  * A stack frame kept as bytes (`__frame0`) is a 16-byte aligned `__Frame` starting
    at an aligned offset from the stack pointer, as the original's was. `exec`
    folds alignment tests that inlined `memcpy`s make on the stack pointer.

### Symbol files

`symbols.rs` reads a `spacewasm` symbol file: the module as linked, DWARF intact, plus
the `spacewasm.code` hash of the uplinked module's code and, after `wasm-opt`, the
`spacewasm.offsets` map from each uplinked code byte to the linked byte it came from.
A linked module that was never split is its own symbol file. `module` records the code
offset of every `call`, and `exec` gives each host call the offset of the `call` in the
function being decompiled (the outermost, when it came through inlined library code).
Through the map and the DWARF line table, that is the line of the sequence that made
it, which `render` writes after the call.

Names come from the DWARF's variables, which rustc keys by declaration line. A host
call's result is named after the one variable declared on its line whose type fits (a
`CmdResponse` for a command's response, a `TimeValue` for `now()`, anything but a
handle or a `for` loop's iterator for a value). A serial port is named after the
`Queue` or `Sender` variable declared where `Queue::new` or `Sender::new` was inlined
with its index. Functions not inlined take their `DW_TAG_subprogram` names.

`#[fprime_main]` gives the `command` call of each const-encoded command the span of the
command the author wrote, so its line is that command's and not the attribute's.

## Examples

Both examples were built with `cargo build --release` against the test dictionary
(`fprime_dictionary/src/test/RefTopologyDictionary.json`), then decompiled with
`fprime-wasm decompile --dictionary <that> --crate my_sequences`. The output shown is
the decompiler's, unedited apart from leaving out the file header.

### Commands and conditionals

The source:

```rust
#[fprime_main]
pub fn main() {
    set_fail_mode(FailMode::Permissive);
    if CdhCore.cmdDisp.CMD_NO_OP() == CmdResponse::Ok {
        Ref.typeDemo.CHOICE(BLUE);
    } else {
        message(EventSeverity::WarningHi, "no-op refused");
    }
    if CdhCore.cmdDisp.CommandsDispatched().0 > 10 {
        CdhCore.cmdDisp.CMD_NO_OP_STRING("busy");
    }
}
```

The module is 386 bytes. It decompiles to:

```rust
#[fprime_main]
pub fn main() {
    set_fail_mode(FailMode::Permissive);
    if CdhCore.cmdDisp.CMD_NO_OP() == CmdResponse::Ok {
        Ref.typeDemo.CHOICE(BLUE);
    } else {
        message(EventSeverity::WarningHi, "no-op refused");
    }
    if CdhCore.cmdDisp.CommandsDispatched().0 >= 11 {
        CdhCore.cmdDisp.CMD_NO_OP_STRING("busy");
    }
}
```

The only difference is `> 10` becoming `>= 11`. LLVM rewrote the comparison into that
form, and the decompiler prints what the module does. The steps:

1. **The commands.** Each command is a constant `ComBuffer` in a data segment. Each
   decodes against the dictionary: opcode `0x10005000` with argument `3` is
   `Ref.typeDemo.CHOICE(BLUE)`.
2. **The first `if`.** The `== CmdResponse::Ok` comes from the status the `cmd` host
   call returned.
3. **The telemetry read.** The read of `CdhCore.cmdDisp.CommandsDispatched` lands in a
   value buffer. LLVM loads its four bytes, byte-swaps them and compares the result
   with 10. Byte tracking turns that into "field 0 of that channel's value", and since
   the `if` is its only use, the read is written into the condition.
4. **What disappears.** The permissive fail mode means no `CmdFailed` checks to drop.
   Everything else, like stack-pointer arithmetic and the scratch command buffer,
   folds away.

### Loops, early exits, serial ports and a struct argument

The source, condensed from `crates/bench/src/bin/loop_serve.rs`:

```rust
#[fprime_main]
pub fn main() {
    set_fail_mode(FailMode::Permissive);
    let requests = serial_in!(u32, 0);
    let replies = serial_out!(u32, 0);

    // Retry a command, up to five times.
    let mut ok = false;
    for _ in 0..5 {
        if CdhCore.cmdDisp.CMD_NO_OP() == CmdResponse::Ok {
            ok = true;
            break;
        }
        rsleep(1_000);
    }
    if !ok {
        message(EventSeverity::WarningHi, "no-op never accepted");
        return;
    }

    // Wait for the event queue to drain.
    while CdhCore.events.EventsDropped().0 > 5 {
        rsleep(100);
    }

    // Serve requests: echo each one back with the dispatch count added.
    for i in 0..3u32 {
        let request = requests.recv_block();
        let count = CdhCore.cmdDisp.CommandsDispatched().0;
        replies.send(request + count + i);
        match request {
            0 => {
                Ref.typeDemo.SEND_SCALARS(ScalarStruct {
                    i8: -1, i16: 2, i32: 3, i64: 4, u8: 5, u16: 6, u32: count,
                    u64: 8, f32: 1.5, f64: 2.5,
                });
            }
            1 => {
                Ref.typeDemo.CHOICE_PAIR(ChoicePair { firstChoice: ONE, secondChoice: RED });
            }
            _ => message(EventSeverity::ActivityLo, "unknown request"),
        }
    }
}
```

The module is 1,193 bytes. It decompiles to:

```rust
#[fprime_main]
pub fn main() {
    set_fail_mode(FailMode::Permissive);
    let serial_in_0 = serial_in!(u32, 0);
    let serial_out_0 = serial_out!(u32, 0);
    let mut found = false;
    for _ in 0..5 {
        if CdhCore.cmdDisp.CMD_NO_OP() == CmdResponse::Ok {
            found = true;
            break;
        }
        rsleep(1000);
    }
    if !found {
        message(EventSeverity::WarningHi, "no-op never accepted");
        return;
    }
    while CdhCore.events.EventsDropped().0 > 5 {
        rsleep(100);
    }
    for i in 0..3 {
        let received = serial_in_0.recv_block();
        let (commands_dispatched, _) = CdhCore.cmdDisp.CommandsDispatched();
        serial_out_0.send((i + (received + commands_dispatched) as i32) as u32);
        match received {
            0 => {
                Ref.typeDemo.SEND_SCALARS(ScalarStruct {
                    i8: -1,
                    i16: 2,
                    i32: 3,
                    i64: 4,
                    u8: 5,
                    u16: 6,
                    u32: commands_dispatched,
                    u64: 8,
                    f32: 1.5,
                    f64: 2.5,
                });
            }
            1 => {
                Ref.typeDemo.CHOICE_PAIR(ChoicePair {
                    firstChoice: ONE,
                    secondChoice: RED,
                });
            }
            _ => {
                message(EventSeverity::ActivityLo, "unknown request");
            }
        }
    }
}
```

What came back, and how:

* **The retry loop** is a `for _ in 0..5`. LLVM compiled it as a down-counter tested at
  the bottom. `tidy` simulated the counter, found it takes five values and is not
  used outside the loop, and wrote the loop as a range.
* **The `ok` flag** is `found`. LLVM dropped the variable: the `break` jumps out of a
  block, past the message, and the loop's normal exit falls into it. `tidy` writes
  such a block, left only from inside one loop, as a flag the loop sets and an `if`
  that tests it.
* **The `while` loop** came back as written. The loop tests first and the read of
  `EventsDropped` is used once, so the read sits in the condition.
* **The serving loop's counter `i`** is used, in the value sent, so it is named.
  `serial_in_0` and `serial_out_0` are the ports: the `serial_recv` and `serial_send`
  host calls name port 0 and move four bytes, so the ports are `u32`.
* **The `match`** arrives as a Wasm `br_table`: a jump out of nested blocks, each
  arm's code after its block. `tidy` moves each arm's code to the one `break` that
  reaches it, and the code after the `match` into the one arm that does not jump away.
* **`SEND_SCALARS`** decodes field by field against `ScalarStruct`'s layout. The one
  field that was not a constant, `u32`, traces back through memory to the telemetry
  read, so it is printed as `commands_dispatched`. The floats come back exactly
  because they are read from their wire bits.

What did not come back:

* **Names and comments** are gone, and `rsleep(1_000)` is `rsleep(1000)`.
* **The send's arithmetic** shows LLVM's operation order and Wasm's signedness, which
  is why `i32` and `u32` casts appear.

## Testing

* `tests.rs` holds the unit tests. Each is a small hand-written WAT module and checks
  the decompiled `main`. Most guard one recovery or one bug, and those found by fuzzing
  name their seed.
* `crates/roundtrip` keeps the decompiled source of every sequence in the repository's
  example and bench crates. Its tests check that each decompiled source is current,
  builds, and runs the same host calls as the original in the test interpreter.
* `crates/decompile_fuzz` has two fuzzers:
  * `decompile_fuzz` throws generated and mutated modules at the decompiler, checking
    it never panics or hangs.
  * `decompile_diff` generates random DSL sequences, compiles them, decompiles them,
    recompiles the output, and checks that the two modules behave identically
    against the same scripted host.
