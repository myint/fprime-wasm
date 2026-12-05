//! The decompiler on small hand-written modules, against the `Ref` dictionary.
//!
//! `crates/roundtrip` checks every real sequence end to end; these pin individual
//! behaviours without needing a wasm build.

use super::{Options, decompile};
use fprime_dictionary::Dictionary;
use std::path::Path;

fn dictionary() -> Dictionary {
    fprime_dictionary::parse(
        &Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../fprime_dictionary/src/test/RefTopologyDictionary.json"),
    )
}

fn main_body(wat: &str, dictionary: Option<&Dictionary>) -> String {
    let wasm = wat::parse_str(wat).expect("valid wat");
    let out = decompile(
        &wasm,
        dictionary,
        None,
        &Options {
            crate_name: "seq".into(),
            source_name: "test.wasm".into(),
        },
    )
    .expect("decompiles");
    let start = out.source.find("pub fn main() {").expect("a main");
    out.source[start..].to_string()
}

/// `Ref.dpDemo.Dp(IMMEDIATE, 2, PROC_TYPE_NONE)`, const-encoded into a data segment, sent
/// checked: a non-OK response panics with `CmdFailed`.
const CHECKED_DP: &str = r#"
(module
  (import "fprime_v1" "cmd" (func $cmd (param i32 i32) (result i32)))
  (import "fprime_v1" "panic" (func $panic (param i32)))
  (memory 1)
  (func (export "main")
    (if (call $cmd (i32.const 16) (i32.const 13))
      (then (call $panic (i32.const 2)) (unreachable))))
  (data (i32.const 16) "\00\00\0a\11\00\00\00\00\00\00\00\02\00"))
"#;

#[test]
fn lifts_a_checked_command() {
    let body = main_body(CHECKED_DP, Some(&dictionary()));
    assert!(
        body.contains("    Ref.dpDemo.Dp(IMMEDIATE, 2, PROC_TYPE_NONE);\n"),
        "{body}"
    );
    // The `CmdFailed` panic is the library's, implied by the call in `Checked` mode.
    assert!(!body.contains("panic"), "{body}");
    assert!(!body.contains("set_fail_mode"), "{body}");
}

#[test]
fn a_command_whose_status_is_used_was_sent_permissive() {
    let wat = r#"
(module
  (import "fprime_v1" "cmd" (func $cmd (param i32 i32) (result i32)))
  (import "fprime_v1" "rsleep" (func $rsleep (param i64)))
  (memory 1)
  (func (export "main")
    (if (call $cmd (i32.const 16) (i32.const 13))
      (then (call $rsleep (i64.const 5000)))))
  (data (i32.const 16) "\00\00\0a\11\00\00\00\00\00\00\00\02\00"))
"#;
    let body = main_body(wat, Some(&dictionary()));
    assert!(
        body.contains("set_fail_mode(FailMode::Permissive);"),
        "{body}"
    );
    // Read once, by the `if` right after: written into it.
    assert!(
        body.contains("if Ref.dpDemo.Dp(IMMEDIATE, 2, PROC_TYPE_NONE) != CmdResponse::Ok {"),
        "{body}"
    );
    assert!(body.contains("rsleep(5000);"), "{body}");
}

#[test]
fn reads_a_channel_and_compares_its_value() {
    // `CdhCore.cmdDisp.CommandsDispatched` (a `u32`), byte-swapped from the wire the way
    // LLVM spells it without a `bswap` instruction.
    let wat = r#"
(module
  (import "fprime_v1" "tlm" (func $tlm (param i64 i32 i32 i32 i32) (result i32)))
  (import "fprime_v1" "event" (func $event (param i32 i32 i32)))
  (import "fprime_v1" "panic" (func $panic (param i32)))
  (memory 1)
  (func (export "main") (local $v i32)
    (if (call $tlm (i64.const 16777216) (i32.const 100) (i32.const 11) (i32.const 200) (i32.const 4))
      (then (call $panic (i32.const 3)) (unreachable)))
    (local.set $v (i32.load (i32.const 200)))
    (local.set $v
      (i32.xor
        (i32.shr_u
          (i32.and
            (i32.xor (local.get $v) (i32.rotr (local.get $v) (i32.const 16)))
            (i32.const -16711936))
          (i32.const 8))
        (i32.rotr (local.get $v) (i32.const 8))))
    (if (i32.gt_u (local.get $v) (i32.const 5))
      (then (call $event (i32.const 5) (i32.const 300) (i32.const 2)))))
  (data (i32.const 300) "hi"))
"#;
    let body = main_body(wat, Some(&dictionary()));
    assert!(
        body.contains("if CdhCore.cmdDisp.CommandsDispatched().0 > 5 {"),
        "{body}"
    );
    assert!(
        body.contains("message(EventSeverity::ActivityHigh, \"hi\");"),
        "{body}"
    );
}

#[test]
fn without_a_dictionary_a_command_is_its_bytes() {
    let body = main_body(CHECKED_DP, None);
    assert!(
        body.contains("unsafe { command(&[0, 0, 10, 17, 0, 0, 0, 0, 0, 0, 0, 2, 0]) };"),
        "{body}"
    );
}

#[test]
fn a_counted_loop_around_a_host_call_stays_a_loop() {
    // Unrolled, each copy of the call would get stack of its own: found by
    // `decompile_diff`, where three unrolled `SEND_NAMES` overran the guest stack.
    let wat = r#"
(module
  (import "fprime_v1" "cmd" (func $cmd (param i32 i32) (result i32)))
  (memory 1)
  (func (export "main") (local $i i32)
    (loop $again
      (drop (call $cmd (i32.const 16) (i32.const 4)))
      (local.set $i (i32.add (local.get $i) (i32.const 1)))
      (br_if $again (i32.lt_u (local.get $i) (i32.const 3)))))
  (data (i32.const 16) "\01\00\00\00"))
"#;
    let body = main_body(wat, Some(&dictionary()));
    assert_eq!(
        body.matches("CdhCore.cmdDisp.CMD_NO_OP();").count(),
        1,
        "{body}"
    );
    assert!(body.contains("for _ in 0..3 {"), "{body}");
}

#[test]
fn a_counted_copy_loop_is_unrolled() {
    // Five bytes copied into a command buffer by a counted loop, the way string truncation
    // compiles: unrolled, the command decodes.
    let wat = r#"
(module
  (import "fprime_v1" "cmd" (func $cmd (param i32 i32) (result i32)))
  (memory 1)
  (func (export "main") (local $i i32)
    (loop $copy
      (i32.store8 offset=106 (local.get $i) (i32.load8_u offset=200 (local.get $i)))
      (local.set $i (i32.add (local.get $i) (i32.const 1)))
      (br_if $copy (i32.lt_u (local.get $i) (i32.const 5))))
    (drop (call $cmd (i32.const 100) (i32.const 11))))
  (data (i32.const 100) "\01\00\00\01\00\05")
  (data (i32.const 200) "hello"))
"#;
    let body = main_body(wat, Some(&dictionary()));
    assert!(
        body.contains("CdhCore.cmdDisp.CMD_NO_OP_STRING(\"hello\");"),
        "{body}"
    );
    assert!(!body.contains("loop"), "{body}");
}

#[test]
fn a_loop_on_host_data_stays_a_loop() {
    let wat = r#"
(module
  (import "fprime_v1" "cmd" (func $cmd (param i32 i32) (result i32)))
  (memory 1)
  (func (export "main")
    (loop $again
      (br_if $again (call $cmd (i32.const 16) (i32.const 4)))))
  (data (i32.const 16) "\01\00\00\00"))
"#;
    let body = main_body(wat, Some(&dictionary()));
    assert!(
        body.contains("while CdhCore.cmdDisp.CMD_NO_OP() != CmdResponse::Ok {"),
        "{body}"
    );
}

#[test]
fn a_module_without_main_is_an_error() {
    let wasm = wat::parse_str("(module (func (export \"start\")))").unwrap();
    let err = decompile(
        &wasm,
        None,
        None,
        &Options {
            crate_name: "seq".into(),
            source_name: "test.wasm".into(),
        },
    )
    .err()
    .expect("no main");
    assert!(err.to_string().contains("no `main`"), "{err}");
}

// Regressions found by `crates/decompile_fuzz`.

fn decompiled(wat: &str, dictionary: Option<&Dictionary>) -> anyhow::Result<String> {
    let wasm = wat::parse_str(wat).expect("valid wat");
    decompile(
        &wasm,
        dictionary,
        None,
        &Options {
            crate_name: "seq".into(),
            source_name: "test.wasm".into(),
        },
    )
    .map(|d| d.source)
}

#[test]
fn a_cast_ending_the_left_of_a_comparison_is_parenthesised() {
    // `a ^ x as u32 < 3` reads as generics; it has to be `(a ^ x as u32) < 3`. The load
    // is past the module's memory, so it stays a real load.
    let wat = r#"
(module
  (import "fprime_v1" "rsleep" (func $rsleep (param i64)))
  (memory 1)
  (func (export "main") (local $x i32)
    (local.set $x (i32.load (i32.const 70000)))
    (if (i32.lt_u
          (i32.xor (i32.shr_u (local.get $x) (i32.const 8)) (local.get $x))
          (i32.const 3))
      (then (call $rsleep (i64.const 1))))))
"#;
    let body = main_body(wat, None);
    assert!(!body.contains(" as u32 <"), "{body}");
}

#[test]
fn an_invalid_module_is_refused_not_a_crash() {
    let wat = r#"(module (func (export "main") (drop (local.get 7))))"#;
    let err = decompiled(wat, None).expect_err("refused");
    assert!(err.to_string().contains("not a valid WebAssembly"), "{err}");
}

#[test]
fn a_branch_to_the_function_body_returns() {
    let body = main_body(r#"(module (func (export "main") (br 0)))"#, None);
    assert!(
        !body.contains("panic") && !body.contains("unreachable"),
        "{body}"
    );
}

#[test]
fn a_host_buffer_longer_than_memory_is_not_followed_byte_by_byte() {
    // A 2 GiB telemetry value: the decompiler must not walk it.
    let wat = r#"
(module
  (import "fprime_v1" "tlm" (func $tlm (param i64 i32 i32 i32 i32) (result i32)))
  (memory 1)
  (func (export "main")
    (drop (call $tlm (i64.const 16777216) (i32.const 0) (i32.const 11) (i32.const 16)
                     (i32.const 0x7fffffff)))))
"#;
    let started = std::time::Instant::now();
    decompiled(wat, Some(&dictionary())).expect("decompiles");
    assert!(started.elapsed() < std::time::Duration::from_secs(2));
}

#[test]
fn an_import_name_that_is_not_an_identifier_is_linked_by_name() {
    let wat = r#"
(module
  (import "fprime_v1" "pan\nc" (func $odd (param i32)))
  (import "elsewhere" "go" (func $go))
  (func (export "main") (call $go) (call $odd (i32.const 2))))
"#;
    let source = decompiled(wat, None).expect("decompiles");
    assert!(source.contains("#[link_name = \"pan\\nc\"]"), "{source}");
    assert!(
        source.contains("#[link(wasm_import_module = \"elsewhere\")]"),
        "{source}"
    );
    // Every warning is one comment line.
    assert!(source.lines().all(|l| !l.starts_with("c` ")), "{source}");
}

#[test]
fn a_serial_port_computed_at_run_time_is_opened_where_it_is_used() {
    let wat = r#"
(module
  (import "fprime_v1" "serial_send" (func $send (param i32 i32 i32)))
  (memory 1)
  (func (export "main")
    (call $send (i32.load (i32.const 70000)) (i32.const 16) (i32.const 4))))
"#;
    let body = main_body(wat, None);
    let load = body.find("let t0").expect("the port is loaded");
    let open = body.find("serial_out!(").expect("a port is opened");
    assert!(load < open, "{body}");
}

#[test]
fn a_checked_command_whose_failure_branches_out_through_loops() {
    // The failure path leaves an inner block, falls out of the loop, and branches on to
    // the block whose end is the `CmdFailed` panic: still the library's check.
    let wat = r#"
(module
  (import "fprime_v1" "cmd" (func $cmd (param i32 i32) (result i32)))
  (import "fprime_v1" "panic" (func $panic (param i32)))
  (memory 1)
  (func (export "main")
    (block $fail
      (block $ok
        (loop $again
          (block $bad
            (br_if $bad (call $cmd (i32.const 16) (i32.const 4)))
            (br $ok)))
        (br $fail))
      (return))
    (call $panic (i32.const 2))
    (unreachable))
  (data (i32.const 16) "\01\00\00\00"))
"#;
    let body = main_body(wat, Some(&dictionary()));
    assert!(body.contains("CdhCore.cmdDisp.CMD_NO_OP();"), "{body}");
    assert!(
        !body.contains("panic") && !body.contains("set_fail_mode"),
        "{body}"
    );
}

#[test]
fn a_narrow_signed_channel_read_is_zero_extended() {
    // `Ref.typeDemo.ScalarI16Ch`, loaded with `i32.load16_u`, byte-swapped, and sent
    // as a `u32` without sign extension: -1 must go out as 0x0000ffff. Found by
    // `decompile_diff`, where `field as u32` sign-extended it.
    let wat = r#"
(module
  (import "fprime_v1" "tlm" (func $tlm (param i64 i32 i32 i32 i32) (result i32)))
  (import "fprime_v1" "serial_send" (func $send (param i32 i32 i32)))
  (memory 1)
  (func (export "main") (local $v i32)
    (drop (call $tlm (i64.const 268455951) (i32.const 100) (i32.const 11) (i32.const 200) (i32.const 2)))
    (local.set $v (i32.load16_u (i32.const 200)))
    (local.set $v (i32.and
      (i32.or (i32.shl (local.get $v) (i32.const 8)) (i32.shr_u (local.get $v) (i32.const 8)))
      (i32.const 65535)))
    (i32.store (i32.const 300)
      (i32.or
        (i32.or (i32.shl (local.get $v) (i32.const 24))
                (i32.shl (i32.and (local.get $v) (i32.const 0xff00)) (i32.const 8)))
        (i32.or (i32.and (i32.shr_u (local.get $v) (i32.const 8)) (i32.const 0xff00))
                (i32.shr_u (local.get $v) (i32.const 24)))))
    (call $send (i32.const 0) (i32.const 300) (i32.const 4))))
"#;
    let body = main_body(wat, Some(&dictionary()));
    assert!(body.contains("as u16 as u32"), "{body}");
}

#[test]
fn odd_names_still_make_identifiers() {
    // An import whose name starts with a digit, and a negative serial port: both found by
    // `decompile_fuzz` printing `3lm(…)` and `serial_in_-23`.
    let wat = r#"
(module
  (import "fprime_v1" "3lm" (func $odd (param i32)))
  (import "fprime_v1" "serial_recv" (func $recv (param i32 i32 i32 i32 i32) (result i32)))
  (memory 1)
  (func (export "main")
    (call $odd (i32.const 1))
    (drop (call $recv (i32.const -23) (i32.const 16) (i32.const 4) (i32.const 32) (i32.const 0)))))
"#;
    let source = decompiled(wat, None).expect("decompiles");
    assert!(source.contains("fn import0_3lm("), "{source}");
    assert!(source.contains("serial_in_neg23"), "{source}");
}

#[test]
fn a_main_that_is_an_import_is_refused() {
    let wat = r#"(module (import "fprime_v1" "exit" (func $exit (param i32))) (export "main" (func $exit)))"#;
    let err = decompiled(wat, None).expect_err("refused");
    assert!(err.to_string().contains("is an import"), "{err}");
}

#[test]
fn a_store_through_a_merged_stack_pointer_keeps_the_data_segments() {
    // The pointer is one of two stack slots, chosen at run time. Storing through it may
    // change either slot, but not the event's message in a data segment: found by
    // `decompile_diff`, where the event was left raw and printed garbage.
    let wat = r#"
(module
  (import "fprime_v1" "event" (func $event (param i32 i32 i32)))
  (memory 1)
  (global $sp (mut i32) (i32.const 1024))
  (func (export "main") (local $p i32)
    (if (i32.load (i32.const 70000))
      (then (local.set $p (i32.sub (global.get $sp) (i32.const 16))))
      (else (local.set $p (i32.sub (global.get $sp) (i32.const 8)))))
    (i32.store (local.get $p) (i32.const 1))
    (call $event (i32.const 5) (i32.const 300) (i32.const 2)))
  (data (i32.const 300) "hi"))
"#;
    let body = main_body(wat, None);
    assert!(
        body.contains("message(EventSeverity::ActivityHigh, \"hi\");"),
        "{body}"
    );
}

#[test]
fn a_command_merged_from_two_branches_is_sent_per_branch() {
    // Each branch ends in a different const-encoded command; LLVM sends both with one
    // `cmd` call on a merged pointer. Found by `decompile_diff`, where the call was left
    // raw on the original's data addresses.
    let wat = r#"
(module
  (import "fprime_v1" "cmd" (func $cmd (param i32 i32) (result i32)))
  (memory 1)
  (func (export "main") (local $p i32)
    (if (i32.load (i32.const 70000))
      (then (local.set $p (i32.const 16)))
      (else (local.set $p (i32.const 32))))
    (drop (call $cmd (local.get $p) (i32.const 8))))
  (data (i32.const 16) "\00\00\0a\10\00\00\00\00")
  (data (i32.const 32) "\00\00\0a\10\00\00\00\02"))
"#;
    let body = main_body(wat, Some(&dictionary()));
    assert!(body.contains("Ref.dpDemo.SelectColor(RED)"), "{body}");
    assert!(body.contains("Ref.dpDemo.SelectColor(BLUE)"), "{body}");
    assert!(!body.contains("cmd("), "{body}");
}

#[test]
fn a_command_chosen_by_select_is_sent_per_arm() {
    let wat = r#"
(module
  (import "fprime_v1" "cmd" (func $cmd (param i32 i32) (result i32)))
  (memory 1)
  (func (export "main")
    (drop (call $cmd
      (select (i32.const 16) (i32.const 32) (i32.load (i32.const 70000)))
      (i32.const 8))))
  (data (i32.const 16) "\00\00\0a\10\00\00\00\00")
  (data (i32.const 32) "\00\00\0a\10\00\00\00\02"))
"#;
    let body = main_body(wat, Some(&dictionary()));
    assert!(body.contains("Ref.dpDemo.SelectColor(RED)"), "{body}");
    assert!(body.contains("Ref.dpDemo.SelectColor(BLUE)"), "{body}");
    assert!(!body.contains("cmd("), "{body}");
}

#[test]
fn a_merged_command_is_read_in_the_memory_of_its_own_path() {
    // One branch reads a channel into the bytes the other branch's command lives in, so
    // after the merge those bytes are unknown; on the path that sends it, they are not.
    let wat = r#"
(module
  (import "fprime_v1" "cmd" (func $cmd (param i32 i32) (result i32)))
  (import "fprime_v1" "tlm" (func $tlm (param i64 i32 i32 i32 i32) (result i32)))
  (memory 1)
  (func (export "main") (local $p i32)
    (if (i32.load (i32.const 70000))
      (then (local.set $p (i32.const 16)))
      (else
        (drop (call $tlm (i64.const 16777216) (i32.const 100) (i32.const 11) (i32.const 16) (i32.const 4)))
        (local.set $p (i32.const 32))))
    (drop (call $cmd (local.get $p) (i32.const 8))))
  (data (i32.const 16) "\00\00\0a\10\00\00\00\00")
  (data (i32.const 32) "\00\00\0a\10\00\00\00\02"))
"#;
    let body = main_body(wat, Some(&dictionary()));
    assert!(body.contains("Ref.dpDemo.SelectColor(RED)"), "{body}");
    assert!(body.contains("Ref.dpDemo.SelectColor(BLUE)"), "{body}");
    assert!(!body.contains("cmd("), "{body}");
}

#[test]
fn a_command_whose_length_is_merged_is_sent_per_branch() {
    // Both branches encode into the same scratch buffer, a different command each, and
    // share one `cmd` call with a merged length.
    let wat = r#"
(module
  (import "fprime_v1" "cmd" (func $cmd (param i32 i32) (result i32)))
  (memory 1)
  (func (export "main") (local $n i32)
    (if (i32.load (i32.const 70000))
      (then
        (i32.store (i32.const 16) (i32.const 0x01))
        (local.set $n (i32.const 4)))
      (else
        (i64.store (i32.const 16) (i64.const 0x0200_0000_100a_0000))
        (local.set $n (i32.const 8))))
    (drop (call $cmd (i32.const 16) (local.get $n)))))
"#;
    let body = main_body(wat, Some(&dictionary()));
    assert!(body.contains("CdhCore.cmdDisp.CMD_NO_OP()"), "{body}");
    assert!(body.contains("Ref.dpDemo.SelectColor(BLUE)"), "{body}");
    assert!(!body.contains("cmd("), "{body}");
}

#[test]
fn a_merged_command_goes_back_into_its_branch() {
    // One branch reads a channel and sends it on; the other sends a no-op; LLVM shares the
    // `cmd` call. Found by `decompile_diff`: sent after the merge, the channel's binding
    // was out of scope for Rust's initialisation check.
    let wat = r#"
(module
  (import "fprime_v1" "cmd" (func $cmd (param i32 i32) (result i32)))
  (import "fprime_v1" "tlm" (func $tlm (param i64 i32 i32 i32 i32) (result i32)))
  (memory 1)
  (func (export "main") (local $n i32)
    (if (i32.load (i32.const 70000))
      (then
        (drop (call $tlm (i64.const 268455948) (i32.const 100) (i32.const 11) (i32.const 200) (i32.const 4)))
        (i32.store (i32.const 16) (i32.const 0x19500010))
        (i32.store (i32.const 20) (i32.load (i32.const 200)))
        (local.set $n (i32.const 8)))
      (else
        (i32.store (i32.const 16) (i32.const 0x01))
        (local.set $n (i32.const 4))))
    (drop (call $cmd (i32.const 16) (local.get $n)))))
"#;
    let body = main_body(wat, Some(&dictionary()));
    assert!(
        body.contains(
            "        let (scalar_u32_ch, _) = Ref.typeDemo.ScalarU32Ch();\n        \
             Ref.typeDemo.SEND_ALIAS(scalar_u32_ch);\n"
        ),
        "{body}"
    );
    assert!(!body.contains("match"), "{body}");
}

#[test]
fn commands_encoded_into_one_buffer_on_each_branch_go_back_into_them() {
    // Same buffer, same length, a different command written into it on each branch, one
    // `cmd` call after: no merge variable says which. Found by `decompile_diff`.
    let wat = r#"
(module
  (import "fprime_v1" "cmd" (func $cmd (param i32 i32) (result i32)))
  (memory 1)
  (func (export "main")
    (if (i32.load (i32.const 70000))
      (then (i64.store (i32.const 16) (i64.const 0x0000_0000_100a_0000)))
      (else (i64.store (i32.const 16) (i64.const 0x0200_0000_100a_0000))))
    (drop (call $cmd (i32.const 16) (i32.const 8)))))
"#;
    let body = main_body(wat, Some(&dictionary()));
    assert!(body.contains("Ref.dpDemo.SelectColor(RED)"), "{body}");
    assert!(body.contains("Ref.dpDemo.SelectColor(BLUE)"), "{body}");
    assert!(!body.contains("cmd(") && !body.contains("match"), "{body}");
}

#[test]
fn a_command_moved_back_into_its_branch_uses_that_branch_s_values() {
    // LLVM merges the differing argument bytes into variables and writes them after the
    // merge; moved back onto each branch, the command must use what that branch
    // assigned. Found by `decompile_diff`, where `v1 & 255` stood in for an enum.
    let wat = r#"
(module
  (import "fprime_v1" "cmd" (func $cmd (param i32 i32) (result i32)))
  (memory 1)
  (func (export "main") (local $color i32)
    (if (i32.load (i32.const 70000))
      (then (local.set $color (i32.const 0)))
      (else (local.set $color (i32.const 2))))
    (i32.store (i32.const 16) (i32.const 0x100a0000))
    (i32.store8 (i32.const 23) (local.get $color))
    (drop (call $cmd (i32.const 16) (i32.const 8)))))
"#;
    let body = main_body(wat, Some(&dictionary()));
    assert!(body.contains("Ref.dpDemo.SelectColor(RED)"), "{body}");
    assert!(body.contains("Ref.dpDemo.SelectColor(BLUE)"), "{body}");
}

#[test]
fn the_fail_mode_after_a_branch_that_changed_it_is_set_again() {
    // One arm sends a command whose status the sequence tests (permissive); the other
    // and what follows send checked commands. Found by `decompile_diff`: the checked
    // command after the `if` ran permissive on one path.
    let wat = r#"
(module
  (import "fprime_v1" "cmd" (func $cmd (param i32 i32) (result i32)))
  (import "fprime_v1" "panic" (func $panic (param i32)))
  (import "fprime_v1" "rsleep" (func $rsleep (param i64)))
  (memory 1)
  (func (export "main")
    (if (i32.load (i32.const 70000))
      (then
        (if (call $cmd (i32.const 16) (i32.const 4)) (then (call $panic (i32.const 2)) (unreachable))))
      (else
        (if (call $cmd (i32.const 16) (i32.const 4)) (then (call $rsleep (i64.const 1))))))
    (if (call $cmd (i32.const 16) (i32.const 4)) (then (call $panic (i32.const 2)) (unreachable))))
  (data (i32.const 16) "\01\00\00\00"))
"#;
    let body = main_body(wat, Some(&dictionary()));
    // The last command is checked, and on every path into it the mode says so.
    let tail = &body[body
        .rfind("CdhCore.cmdDisp.CMD_NO_OP();")
        .expect("three sends")..];
    let before = &body[..body.len() - tail.len()];
    let last_switch = before.rfind("set_fail_mode(").expect("a switch before it");
    assert!(
        before[last_switch..].starts_with("set_fail_mode(FailMode::Checked)"),
        "{body}"
    );
    assert!(!before[last_switch..].contains('}'), "{body}");
}

#[test]
fn a_host_write_into_a_merged_stack_buffer_keeps_the_data_segments() {
    // A receive into one of two stack buffers, chosen at run time, then a const-encoded
    // command: found by `decompile_diff`, where the receive forgot all of memory and the
    // command was left raw.
    let wat = r#"
(module
  (import "fprime_v1" "serial_recv" (func $recv (param i32 i32 i32 i32 i32) (result i32)))
  (import "fprime_v1" "cmd" (func $cmd (param i32 i32) (result i32)))
  (memory 1)
  (global $sp (mut i32) (i32.const 1024))
  (func (export "main") (local $p i32)
    (if (i32.load (i32.const 70000))
      (then (local.set $p (i32.sub (global.get $sp) (i32.const 16))))
      (else (local.set $p (i32.sub (global.get $sp) (i32.const 8)))))
    (drop (call $recv (i32.const 0) (local.get $p) (i32.const 4) (i32.sub (global.get $sp) (i32.const 32)) (i32.const 0)))
    (drop (call $cmd (i32.const 300) (i32.const 4))))
  (data (i32.const 300) "\01\00\00\00"))
"#;
    let body = main_body(wat, Some(&dictionary()));
    assert!(body.contains("CdhCore.cmdDisp.CMD_NO_OP()"), "{body}");
}

#[test]
fn a_host_write_into_a_selected_stack_buffer_keeps_the_data_segments() {
    // As above, with the buffer chosen by `select`: found by `decompile_diff`.
    let wat = r#"
(module
  (import "fprime_v1" "serial_recv" (func $recv (param i32 i32 i32 i32 i32) (result i32)))
  (import "fprime_v1" "event" (func $event (param i32 i32 i32)))
  (memory 1)
  (global $sp (mut i32) (i32.const 1024))
  (func (export "main")
    (drop (call $recv (i32.const 0)
      (select (i32.sub (global.get $sp) (i32.const 16)) (i32.sub (global.get $sp) (i32.const 8))
              (i32.load (i32.const 70000)))
      (i32.const 4) (i32.sub (global.get $sp) (i32.const 32)) (i32.const 0)))
    (call $event (i32.const 5) (i32.const 300) (i32.const 2)))
  (data (i32.const 300) "hi"))
"#;
    let body = main_body(wat, None);
    assert!(
        body.contains("message(EventSeverity::ActivityHigh, \"hi\");"),
        "{body}"
    );
}

#[test]
fn nested_counted_loops_do_not_unroll_without_bound() {
    // 40 × 40 × 40 iterations, each loop retried by the fixpoint: found as a timeout by
    // `decompile_fuzz` (`--repro mutate:119`), since unrolling was bounded per loop only.
    let wat = r#"
(module
  (memory 1)
  (func (export "main") (local $i i32) (local $j i32) (local $k i32)
    (loop $a
      (local.set $j (i32.const 0))
      (loop $b
        (local.set $k (i32.const 0))
        (loop $c
          (i32.store8 (i32.add (i32.const 100) (local.get $k)) (local.get $j))
          (local.set $k (i32.add (local.get $k) (i32.const 1)))
          (br_if $c (i32.lt_u (local.get $k) (i32.const 40))))
        (local.set $j (i32.add (local.get $j) (i32.const 1)))
        (br_if $b (i32.lt_u (local.get $j) (i32.const 40))))
      (local.set $i (i32.add (local.get $i) (i32.const 1)))
      (br_if $a (i32.lt_u (local.get $i) (i32.const 40))))))
"#;
    let started = std::time::Instant::now();
    decompiled(wat, None).expect("decompiles");
    assert!(
        started.elapsed() < std::time::Duration::from_secs(5),
        "{:?}",
        started.elapsed()
    );
}

/// A loop around `rsleep(counter)`, the counter running `$start`, stepped by `$step`
/// while `$cond` holds of the stepped value, then read after the loop if `$after`.
fn counted(start: i32, step: i32, cond: &str, after: &str) -> String {
    format!(
        r#"
(module
  (import "fprime_v1" "rsleep" (func $rsleep (param i64)))
  (import "fprime_v1" "exit" (func $exit (param i32)))
  (memory 1)
  (func (export "main") (local $i i32)
    (local.set $i (i32.const {start}))
    (loop $again
      (call $rsleep (i64.extend_i32_u (local.get $i)))
      (local.set $i (i32.add (local.get $i) (i32.const {step})))
      (br_if $again ({cond} (local.get $i))))
    {after}))
"#
    )
}

#[test]
fn a_counted_loop_whose_counter_is_read_is_a_range() {
    let body = main_body(&counted(0, 1, "i32.ne (i32.const 3)", ""), None);
    assert!(body.contains("for i in 0..3 {"), "{body}");
    assert!(!body.contains("let mut"), "{body}");
}

#[test]
fn a_counted_loop_down_is_a_reversed_range() {
    let body = main_body(&counted(3, -1, "i32.ne (i32.const -1)", ""), None);
    assert!(body.contains("for i in (0..4).rev() {"), "{body}");
}

#[test]
fn a_counted_loop_by_twos_is_a_stepped_range() {
    let body = main_body(&counted(0, 2, "i32.gt_u (i32.const 10)", ""), None);
    assert!(body.contains("for i in (0..9).step_by(2) {"), "{body}");
}

#[test]
fn a_counter_read_after_its_loop_stays_a_loop() {
    let wat = counted(0, 1, "i32.ne (i32.const 3)", "(call $exit (local.get $i))");
    let body = main_body(&wat, None);
    assert!(!body.contains("for "), "{body}");
    assert!(body.contains("loop {"), "{body}");
}

#[test]
fn a_counter_that_does_not_step_evenly_stays_a_loop() {
    // Doubling: 1, 2, 4, 8.
    let wat = r#"
(module
  (import "fprime_v1" "rsleep" (func $rsleep (param i64)))
  (memory 1)
  (func (export "main") (local $i i32)
    (local.set $i (i32.const 1))
    (loop $again
      (call $rsleep (i64.extend_i32_u (local.get $i)))
      (local.set $i (i32.shl (local.get $i) (i32.const 1)))
      (br_if $again (i32.lt_u (local.get $i) (i32.const 16))))))
"#;
    let body = main_body(wat, None);
    assert!(!body.contains("for "), "{body}");
}

#[test]
fn a_loop_tested_at_the_bottom_breaks_where_the_test_fails() {
    // A counter stepped until a command succeeds: not counted, since the status is not
    // the counter's.
    let wat = r#"
(module
  (import "fprime_v1" "cmd" (func $cmd (param i32 i32) (result i32)))
  (import "fprime_v1" "rsleep" (func $rsleep (param i64)))
  (memory 1)
  (func (export "main") (local $i i32)
    (loop $again
      (call $rsleep (i64.extend_i32_u (local.get $i)))
      (local.set $i (i32.add (local.get $i) (i32.const 1)))
      (br_if $again (call $cmd (i32.const 16) (i32.const 4)))))
  (data (i32.const 16) "\01\00\00\00"))
"#;
    let body = main_body(wat, Some(&dictionary()));
    assert!(body.contains("    loop {\n"), "{body}");
    assert!(body.contains("break;"), "{body}");
    assert!(!body.contains("continue"), "{body}");
    assert!(!body.contains("'l"), "{body}");
}

#[test]
fn leaving_a_block_that_a_loop_ends_is_leaving_the_loop() {
    // `while CMD_NO_OP() == Ok { rsleep }`, as a block around a loop that breaks out of it.
    let wat = r#"
(module
  (import "fprime_v1" "cmd" (func $cmd (param i32 i32) (result i32)))
  (import "fprime_v1" "rsleep" (func $rsleep (param i64)))
  (memory 1)
  (func (export "main")
    (block $done
      (loop $again
        (br_if $done (call $cmd (i32.const 16) (i32.const 4)))
        (call $rsleep (i64.const 100))
        (br $again)))
    (call $rsleep (i64.const 7)))
  (data (i32.const 16) "\01\00\00\00"))
"#;
    let body = main_body(wat, Some(&dictionary()));
    assert!(
        body.contains("while CdhCore.cmdDisp.CMD_NO_OP() == CmdResponse::Ok {"),
        "{body}"
    );
    assert!(!body.contains("'b"), "{body}");
    assert!(!body.contains("'l"), "{body}");
}

#[test]
fn a_loop_whose_body_binds_what_is_read_after_it_stays_a_loop() {
    // As a `for`, `response` would be possibly-uninitialised after it: Rust holds that a
    // `for` may not run, where the module's loop always runs once.
    let wat = r#"(module
  (import "fprime_v1" "cmd" (func $cmd (param i32 i32) (result i32)))
  (import "fprime_v1" "exit" (func $exit (param i32)))
  (memory 1)
  (func (export "main") (local $i i32) (local $s i32)
    (local.set $i (i32.const 0))
    (loop $again
      (local.set $s (call $cmd (i32.const 16) (i32.const 4)))
      (local.set $i (i32.add (local.get $i) (i32.const 1)))
      (br_if $again (i32.ne (local.get $i) (i32.const 3))))
    (call $exit (local.get $s)))
  (data (i32.const 16) "\01\00\00\00"))
"#;
    let body = main_body(wat, Some(&dictionary()));
    assert!(!body.contains("for "), "{body}");
}

#[test]
fn a_counter_whose_span_overflows_stays_a_loop() {
    // From -2^62 by 2^62 until it wraps to i64::MIN: `last - first` does not fit.
    let wat = r#"(module
  (import "fprime_v1" "rsleep" (func $rsleep (param i64)))
  (memory 1)
  (func (export "main") (local $i i64)
    (local.set $i (i64.const -4611686018427387904))
    (loop $again
      (call $rsleep (i64.const 5))
      (local.set $i (i64.add (local.get $i) (i64.const 4611686018427387904)))
      (br_if $again (i64.ne (i64.const -9223372036854775808) (local.get $i))))))
"#;
    let body = main_body(wat, None);
    assert!(!body.contains("for "), "{body}");
}

#[test]
fn a_step_wider_than_a_wasm32_usize_stays_a_loop() {
    // `step_by` takes a `usize`, which a step of 2^32 does not fit on the target.
    let wat = r#"(module
  (import "fprime_v1" "rsleep" (func $rsleep (param i64)))
  (memory 1)
  (func (export "main") (local $i i64)
    (local.set $i (i64.const 0))
    (loop $again
      (call $rsleep (local.get $i))
      (local.set $i (i64.add (local.get $i) (i64.const 4294967296)))
      (br_if $again (i64.ne (i64.const 17179869184) (local.get $i))))))
"#;
    let body = main_body(wat, None);
    assert!(!body.contains("step_by"), "{body}");
}

/// Two channel reads, `CommandsDispatched` (u32 at 200) then `ScalarU32Ch` (u32 at
/// 300), each checked by the library; then `$tail`.
fn two_reads(tail: &str) -> String {
    format!(
        r#"
(module
  (import "fprime_v1" "tlm" (func $tlm (param i64 i32 i32 i32 i32) (result i32)))
  (import "fprime_v1" "rsleep" (func $rsleep (param i64)))
  (import "fprime_v1" "panic" (func $panic (param i32)))
  (memory 1)
  (func (export "main")
    (if (call $tlm (i64.const 16777216) (i32.const 100) (i32.const 11) (i32.const 200) (i32.const 4))
      (then (call $panic (i32.const 3)) (unreachable)))
    (if (call $tlm (i64.const 268455948) (i32.const 120) (i32.const 11) (i32.const 300) (i32.const 4))
      (then (call $panic (i32.const 3)) (unreachable)))
    {tail}))
"#
    )
}

#[test]
fn a_read_to_the_right_of_a_short_circuit_is_not_written_into_it() {
    // `a && b` in Rust skips `b` when `a` is false; the module read both first.
    let wat = two_reads(
        "(if (i32.and (i32.ne (i32.load (i32.const 200)) (i32.const 0))
                      (i32.ne (i32.load (i32.const 300)) (i32.const 0)))
           (then (call $rsleep (i64.const 1))))",
    );
    let body = main_body(&wat, Some(&dictionary()));
    assert!(
        body.contains("let (scalar_u32_ch, _) = Ref.typeDemo.ScalarU32Ch();"),
        "{body}"
    );
}

#[test]
fn a_value_read_twice_is_not_written_into_the_if() {
    let wat = two_reads(
        "(if (i32.gt_u (i32.load (i32.const 300)) (i32.const 1))
           (then (call $rsleep (i64.extend_i32_u (i32.load (i32.const 300))))))",
    );
    let body = main_body(&wat, Some(&dictionary()));
    assert!(
        body.contains("let (scalar_u32_ch, _) = Ref.typeDemo.ScalarU32Ch();"),
        "{body}"
    );
}

#[test]
fn a_loop_whose_test_needs_a_mode_switch_stays_a_loop() {
    // The command the test reads is permissive, after a checked one in the loop: its
    // `set_fail_mode` cannot go into a `while` condition.
    let wat = r#"
(module
  (import "fprime_v1" "cmd" (func $cmd (param i32 i32) (result i32)))
  (import "fprime_v1" "panic" (func $panic (param i32)))
  (memory 1)
  (func (export "main")
    (block $done
      (loop $again
        (br_if $done (call $cmd (i32.const 16) (i32.const 4)))
        (if (call $cmd (i32.const 16) (i32.const 4)) (then (call $panic (i32.const 2)) (unreachable)))
        (br $again))))
  (data (i32.const 16) "\01\00\00\00"))
"#;
    let body = main_body(wat, Some(&dictionary()));
    assert!(!body.contains("while"), "{body}");
    assert!(body.contains("loop {"), "{body}");
    assert!(
        body.contains("set_fail_mode(FailMode::Permissive);"),
        "{body}"
    );
}

#[test]
fn a_mask_a_truncating_cast_implies_is_dropped() {
    // `CMD_TEST_CMD_1(0, 0.0, x)` with `x` the low byte of a value the decompiler cannot
    // follow, masked before it is stored as the `u8` argument: the cast says that alone.
    let wat = r#"
(module
  (import "fprime_v1" "cmd" (func $cmd (param i32 i32) (result i32)))
  (memory 1)
  (func (export "main")
    (i32.store8 (i32.const 28) (i32.and (i32.load (i32.const 70000)) (i32.const 255)))
    (drop (call $cmd (i32.const 16) (i32.const 13))))
  (data (i32.const 16) "\01\00\00\02\00\00\00\00\00\00\00\00\00"))
"#;
    let body = main_body(wat, Some(&dictionary()));
    assert!(
        body.contains("CdhCore.cmdDisp.CMD_TEST_CMD_1(0, 0.0, t0 as u8);"),
        "{body}"
    );
}

#[test]
fn a_read_spanning_several_fields_is_not_written_into_the_if() {
    // `ChoicesCh` is two enums: testing all 8 bytes for zero prints a test per field,
    // which inlined would read the channel once per field.
    let wat = r#"
(module
  (import "fprime_v1" "tlm" (func $tlm (param i64 i32 i32 i32 i32) (result i32)))
  (import "fprime_v1" "rsleep" (func $rsleep (param i64)))
  (import "fprime_v1" "panic" (func $panic (param i32)))
  (memory 1)
  (func (export "main")
    (if (call $tlm (i64.const 268455937) (i32.const 100) (i32.const 11) (i32.const 200) (i32.const 8))
      (then (call $panic (i32.const 3)) (unreachable)))
    (if (i64.eqz (i64.load (i32.const 200)))
      (then (call $rsleep (i64.const 1))))))
"#;
    let body = main_body(wat, Some(&dictionary()));
    assert_eq!(body.matches("ChoicesCh()").count(), 1, "{body}");
}

#[test]
fn returning_from_a_loop_that_ends_the_function_is_a_while() {
    let wat = r#"
(module
  (import "fprime_v1" "cmd" (func $cmd (param i32 i32) (result i32)))
  (import "fprime_v1" "rsleep" (func $rsleep (param i64)))
  (memory 1)
  (func (export "main")
    (loop $again
      (if (call $cmd (i32.const 16) (i32.const 4)) (then (return)))
      (call $rsleep (i64.const 100))
      (br $again)))
  (data (i32.const 16) "\01\00\00\00"))
"#;
    let body = main_body(wat, Some(&dictionary()));
    assert!(
        body.contains("while CdhCore.cmdDisp.CMD_NO_OP() == CmdResponse::Ok {"),
        "{body}"
    );
    assert!(!body.contains("return"), "{body}");
}

#[test]
fn an_event_merged_from_two_branches_is_emitted_per_branch() {
    // Each branch ends in its own `message`; LLVM merges them into one call on a merged
    // pointer. Found by `decompile_diff`: the merged pointer was the original's data
    // address, which the recompiled module lays out elsewhere.
    let wat = r#"
(module
  (import "fprime_v1" "event" (func $event (param i32 i32 i32)))
  (import "fprime_v1" "rsleep" (func $rsleep (param i64)))
  (memory 1)
  (func (export "main") (local $p i32)
    (if (i32.load (i32.const 70000))
      (then (call $rsleep (i64.const 1)) (local.set $p (i32.const 300)))
      (else (call $rsleep (i64.const 2)) (local.set $p (i32.const 310))))
    (call $event (i32.const 7) (local.get $p) (i32.const 3)))
  (data (i32.const 300) "vue")
  (data (i32.const 310) "rnh"))
"#;
    let body = main_body(wat, None);
    assert!(
        body.contains("message(EventSeverity::Diagnostic, \"vue\");"),
        "{body}"
    );
    assert!(
        body.contains("message(EventSeverity::Diagnostic, \"rnh\");"),
        "{body}"
    );
    assert!(!body.contains("event("), "{body}");
}

#[test]
fn an_inequality_of_two_comparisons_parenthesises_both() {
    // `(a == 0) != (b == 0)`: comparisons do not chain in Rust. Found by
    // `decompile_fuzz`, where the left one was left bare.
    let wat = r#"
(module
  (import "fprime_v1" "exit" (func $exit (param i32)))
  (memory 1)
  (func (export "main")
    (call $exit
      (i32.xor
        (i32.eqz (i32.load (i32.const 70000)))
        (i32.eqz (i32.load (i32.const 70004)))))))
"#;
    let body = main_body(wat, None);
    assert!(body.contains("(t0 == 0) != (t1 == 0)"), "{body}");
}

#[test]
fn a_host_buffer_past_the_cap_is_not_followed_byte_by_byte() {
    // A quarter-gigabyte command on a pointer chosen by `select`, in a memory that holds
    // it: decoding it a byte at a time per arm did not finish under the fuzzer.
    let wat = r#"
(module
  (import "fprime_v1" "cmd" (func $cmd (param i32 i32) (result i32)))
  (memory 4096)
  (func (export "main")
    (drop (call $cmd (select (i32.const 300) (i32.const 310) (i32.load (i32.const -4))) (i32.const 0x10000000)))))
"#;
    let body = main_body(wat, None);
    assert!(body.contains("cmd("), "{body}");
}

#[test]
fn a_merged_event_is_not_moved_past_memory_forgotten_since() {
    // Each branch stores its own byte at 300, then a store the decompiler cannot follow
    // may overwrite it before the event reads it: what a branch stored is not the message.
    let wat = r#"
(module
  (import "fprime_v1" "event" (func $event (param i32 i32 i32)))
  (import "fprime_v1" "rsleep" (func $rsleep (param i64)))
  (memory 1)
  (func (export "main")
    (if (i32.load (i32.const 70000))
      (then (call $rsleep (i64.const 1)) (i32.store8 (i32.const 300) (i32.const 0x61)))
      (else (call $rsleep (i64.const 2)) (i32.store8 (i32.const 300) (i32.const 0x62))))
    (i32.store8 (i32.load (i32.const 70008)) (i32.const 0x7a))
    (call $event (i32.const 7) (i32.const 300) (i32.const 1))))
"#;
    let body = main_body(wat, None);
    assert!(!body.contains("\"a\""), "{body}");
    assert!(!body.contains("\"b\""), "{body}");
}

#[test]
fn an_event_merged_with_its_severity_is_emitted_per_branch() {
    let wat = r#"
(module
  (import "fprime_v1" "event" (func $event (param i32 i32 i32)))
  (import "fprime_v1" "rsleep" (func $rsleep (param i64)))
  (memory 1)
  (func (export "main") (local $p i32) (local $s i32)
    (if (i32.load (i32.const 70000))
      (then (call $rsleep (i64.const 1)) (local.set $s (i32.const 7)) (local.set $p (i32.const 300)))
      (else (call $rsleep (i64.const 2)) (local.set $s (i32.const 3)) (local.set $p (i32.const 310))))
    (call $event (local.get $s) (local.get $p) (i32.const 3)))
  (data (i32.const 300) "vue")
  (data (i32.const 310) "rnh"))
"#;
    let body = main_body(wat, None);
    assert!(
        body.contains("message(EventSeverity::Diagnostic, \"vue\");"),
        "{body}"
    );
    assert!(
        body.contains("message(EventSeverity::WarningLow, \"rnh\");"),
        "{body}"
    );
    assert!(!body.contains("event("), "{body}");
}

#[test]
fn a_select_arm_that_starts_with_a_block_is_parenthesised() {
    // `if c { 0 } else { unsafe { GLOBAL_0 } as i64 }` does not parse: first in a block,
    // `unsafe { .. }` is a statement. Found by `decompile_fuzz`; the recursive call is
    // what leaves the global unknown.
    let wat = r#"
(module
  (import "fprime_v1" "rsleep" (func $rsleep (param i64)))
  (global $g (mut f64) (f64.const 1))
  (memory 1)
  (func $main (export "main")
    (call $main)
    (call $rsleep
      (select
        (i64.const 0)
        (i64.trunc_f64_s (global.get $g))
        (i32.load8_s (i32.const 70000))))))
"#;
    let body = main_body(wat, None);
    assert!(body.contains("{ (unsafe { GLOBAL_0 }"), "{body}");
}

#[test]
fn a_byte_swap_of_bare_literals_names_its_type() {
    // A send of a value chosen between constants, stored little-endian: the wire value is
    // their byte swap, and `(if c { 4_294_967_295 } else { 7 }).swap_bytes()` does not
    // compile. Found by the differential fuzzer (seed 82589).
    let wat = r#"
(module
  (import "fprime_v1" "tlm" (func $tlm (param i64 i32 i32 i32 i32) (result i32)))
  (import "fprime_v1" "panic" (func $panic (param i32)))
  (import "fprime_v1" "serial_send" (func $send (param i32 i32 i32)))
  (memory 1)
  (func (export "main") (local $v i32)
    (if (call $tlm (i64.const 16777216) (i32.const 100) (i32.const 11) (i32.const 200) (i32.const 4))
      (then (call $panic (i32.const 3)) (unreachable)))
    (local.set $v
      (select (i32.const -1) (i32.const 7) (i32.gt_u (i32.load (i32.const 200)) (i32.const 5))))
    (i32.store (i32.const 400) (local.get $v))
    (call $send (i32.const 0) (i32.const 400) (i32.const 4))))
"#;
    let body = main_body(wat, Some(&dictionary()));
    assert!(body.contains("u32::swap_bytes(if "), "{body}");
    assert!(!body.contains("}.swap_bytes()"), "{body}");
}

#[test]
fn a_load_through_a_merged_stack_pointer_reads_only_its_frame() {
    // A load through one of two stack slots, chosen at run time, cannot read a static
    // buffer: the scratch store there is dead. Kept, it wrote over whatever the
    // recompiled module put at that address (a command's bytes), found by
    // `decompile_diff` (seed 66404).
    let wat = r#"
(module
  (import "fprime_v1" "rsleep" (func $rsleep (param i64)))
  (memory 1)
  (global $sp (mut i32) (i32.const 1024))
  (func (export "main") (local $p i32)
    (if (i32.load (i32.const 70000))
      (then (local.set $p (i32.sub (global.get $sp) (i32.const 16))))
      (else (local.set $p (i32.sub (global.get $sp) (i32.const 8)))))
    (i32.store (i32.const 2000) (i32.const 77))
    (call $rsleep (i64.extend_i32_u (i32.load (local.get $p))))))
"#;
    let body = main_body(wat, None);
    assert!(body.contains("rsleep("), "{body}");
    assert!(!body.contains("2000"), "{body}");
}

#[test]
fn a_load_of_bytes_two_branches_wrote_takes_each_branchs_value() {
    // Each branch reads a different channel into one static buffer; LLVM checks the
    // time's base once, after they meet. Left a raw load of the buffer's address, the
    // recompiled module read whatever it keeps there, and panicked: found by
    // `decompile_diff` (seeds 95517, 101766).
    let wat = r#"
(module
  (import "fprime_v1" "tlm" (func $tlm (param i64 i32 i32 i32 i32) (result i32)))
  (import "fprime_v1" "panic" (func $panic (param i32)))
  (memory 1)
  (func (export "main")
    (if (i32.load (i32.const 70000))
      (then (drop (call $tlm (i64.const 16777216) (i32.const 100) (i32.const 11) (i32.const 200) (i32.const 4))))
      (else (drop (call $tlm (i64.const 268455948) (i32.const 100) (i32.const 11) (i32.const 200) (i32.const 4)))))
    (if (i32.ge_u (i32.load16_u (i32.const 100)) (i32.const 4))
      (then (call $panic (i32.const 6)) (unreachable)))))
"#;
    let body = main_body(wat, Some(&dictionary()));
    assert!(!body.contains("__load::<u16>(100)"), "{body}");
    assert!(body.contains("PanicCode::InvalidEnum"), "{body}");
}

#[test]
fn a_command_chosen_by_nested_selects_is_sent_per_arm() {
    // `if a || b || c { X } else { Y }` compiles to selects of selects on the command's
    // address: found by `decompile_diff` (seed 122939), where the call was left raw.
    let wat = r#"
(module
  (import "fprime_v1" "cmd" (func $cmd (param i32 i32) (result i32)))
  (memory 1)
  (func (export "main")
    (drop (call $cmd
      (select
        (i32.const 16)
        (select (i32.const 32) (i32.const 16) (i32.load (i32.const 70004)))
        (i32.load (i32.const 70000)))
      (i32.const 8))))
  (data (i32.const 16) "\00\00\0a\10\00\00\00\00")
  (data (i32.const 32) "\00\00\0a\10\00\00\00\02"))
"#;
    let body = main_body(wat, Some(&dictionary()));
    assert_eq!(
        body.matches("Ref.dpDemo.SelectColor(RED)").count(),
        2,
        "{body}"
    );
    assert!(body.contains("Ref.dpDemo.SelectColor(BLUE)"), "{body}");
    assert!(!body.contains("cmd("), "{body}");
}

#[test]
fn a_command_on_a_merge_of_merges_is_sent_per_address() {
    // One path sets the pointer to another merge's pointer, whose paths repeat an
    // address: no path-by-path way back, but the pointer is one of two addresses. Found
    // by `decompile_diff` (seed 146760), where the call was left raw.
    let wat = r#"
(module
  (import "fprime_v1" "cmd" (func $cmd (param i32 i32) (result i32)))
  (memory 1)
  (func (export "main") (local $p i32) (local $q i32)
    (if (i32.load (i32.const 70000))
      (then (local.set $p (i32.const 16)))
      (else
        (if (i32.load (i32.const 70004))
          (then (local.set $q (i32.const 32)))
          (else (local.set $q (i32.const 16))))
        (local.set $p (local.get $q))))
    (drop (call $cmd (local.get $p) (i32.const 8))))
  (data (i32.const 16) "\00\00\0a\10\00\00\00\00")
  (data (i32.const 32) "\00\00\0a\10\00\00\00\02"))
"#;
    let body = main_body(wat, Some(&dictionary()));
    assert!(body.contains("Ref.dpDemo.SelectColor(RED)"), "{body}");
    assert!(body.contains("Ref.dpDemo.SelectColor(BLUE)"), "{body}");
    assert!(!body.contains("cmd("), "{body}");
}

#[test]
fn a_string_length_check_against_the_largest_u32_does_not_overflow() {
    // `len > u32::MAX` then panic 7: the bound plus the length prefix overflowed. Found by
    // `decompile_fuzz` (bytes:39848098).
    let wat = r#"
(module
  (import "fprime_v1" "serial_recv" (func $recv (param i32 i32 i32 i32 i32) (result i32)))
  (import "fprime_v1" "panic" (func $panic (param i32)))
  (memory 1)
  (func (export "main") (local $v i32)
    (drop (call $recv (i32.const 0) (i32.const 16) (i32.const 42) (i32.const 100) (i32.const 0)))
    (local.set $v (i32.load16_u (i32.const 16)))
    (if (i32.gt_u
          (i32.and
            (i32.or (i32.shl (local.get $v) (i32.const 8)) (i32.shr_u (local.get $v) (i32.const 8)))
            (i32.const 65535))
          (i32.const -1))
      (then (call $panic (i32.const 7)) (unreachable)))))
"#;
    decompiled(wat, None).expect("decompiles");
}

#[test]
fn a_data_segment_past_4_gib_is_an_error() {
    // Found by `decompile_fuzz` (bytes:23215017): the address overflowed.
    let wat = r#"
(module
  (memory 1)
  (func (export "main"))
  (data (i32.const -1) "ab"))
"#;
    let err = decompiled(wat, None).expect_err("does not instantiate");
    assert!(err.to_string().contains("past the end of memory"), "{err}");
}

#[test]
fn a_merge_in_main_says_nothing_about_another_functions_memory() {
    // `main` merges two values of one byte, then calls `$f`, which is recursive and so
    // decompiled on its own. `$f` starts on unknown memory, forgets twice (its own calls),
    // and reads the byte: once the count of forgets matched `main`'s merge, and the read
    // became a variable assigned on `main`'s paths, out of scope in `$f`. Found in review.
    let wat = r#"
(module
  (import "fprime_v1" "rsleep" (func $rsleep (param i64)))
  (memory 1)
  (func $f
    (call $f)
    (call $f)
    (call $rsleep (i64.extend_i32_u (i32.load8_u (i32.const 100)))))
  (func (export "main")
    (if (i32.load (i32.const 70000))
      (then (i32.store8 (i32.const 100) (i32.const 1)))
      (else (i32.store8 (i32.const 100) (i32.const 2))))
    (call $f)))
"#;
    let out = decompiled(wat, None).expect("decompiles");
    let f = &out[out.find("fn f").expect("`$f` is decompiled")..];
    assert!(f.contains("__load::<u8>(100)"), "{out}");
}

#[test]
fn a_path_that_left_before_the_last_merge_does_not_take_its_values() {
    // The early-return branch merges its own two values of the byte; the path that reads
    // it never went through that merge, though its memory had forgotten as often. Found in
    // review.
    let wat = r#"
(module
  (import "fprime_v1" "rsleep" (func $rsleep (param i64)))
  (memory 1)
  (func (export "main")
    (if (i32.load (i32.const 70000))
      (then (i32.store8 (i32.const 100) (i32.const 1)))
      (else (i32.store8 (i32.const 100) (i32.const 2))))
    (if (i32.load (i32.const 70004))
      (then
        (if (i32.load (i32.const 70008))
          (then (i32.store8 (i32.const 100) (i32.const 3)))
          (else (i32.store8 (i32.const 100) (i32.const 4))))
        (call $rsleep (i64.const 9))
        (return)))
    (call $rsleep (i64.extend_i32_u (i32.load8_u (i32.const 100))))))
"#;
    let body = main_body(wat, None);
    assert!(!body.contains("= 3;"), "{body}");
    assert!(!body.contains("= 4;"), "{body}");
}

#[test]
fn a_merge_before_a_loop_does_not_speak_for_later_iterations() {
    // The byte is merged before the loop and merged again inside it, so it is unknown at
    // the head either way and the loop looks stable. Read at the top of the body, it was
    // the value from before the loop on every iteration. Found in review.
    let wat = r#"
(module
  (import "fprime_v1" "rsleep" (func $rsleep (param i64)))
  (memory 1)
  (func (export "main")
    (if (i32.load (i32.const 70000))
      (then (i32.store8 (i32.const 100) (i32.const 1)))
      (else (i32.store8 (i32.const 100) (i32.const 2))))
    (loop $l
      (call $rsleep (i64.extend_i32_u (i32.load8_u (i32.const 100))))
      (if (i32.load (i32.const 70004))
        (then (i32.store8 (i32.const 100) (i32.const 3)))
        (else (i32.store8 (i32.const 100) (i32.const 4))))
      (br_if $l (i32.load (i32.const 70008))))))
"#;
    let body = main_body(wat, None);
    assert!(body.contains("__load::<u8>(100)"), "{body}");
}

#[test]
fn leaving_a_block_that_ends_main_is_returning() {
    // A no-op retried until it is accepted, then a sleep that the accepted path skips.
    // The block ends `main` once the store after it is gone.
    let wat = r#"
(module
  (import "fprime_v1" "cmd" (func $cmd (param i32 i32) (result i32)))
  (import "fprime_v1" "rsleep" (func $rsleep (param i64)))
  (memory 1)
  (func (export "main")
    (block $done
      (loop $retry
        (br_if $done (i32.eqz (call $cmd (i32.const 16) (i32.const 13))))
        (call $rsleep (i64.const 1000))
        (br_if $retry (call $cmd (i32.const 16) (i32.const 13))))
      (call $rsleep (i64.const 5000)))
    ;; Dropped as a dead store, but only after the block has been structured.
    (i32.store (i32.const 64) (i32.const 1)))
  (data (i32.const 16) "\00\00\0a\11\00\00\00\00\00\00\00\02\00"))
"#;
    let body = main_body(wat, Some(&dictionary()));
    assert!(!body.contains("'b"), "{body}");
    assert!(body.contains("return;"), "{body}");
    assert!(body.contains("rsleep(5000);"), "{body}");
}

#[test]
fn an_if_that_only_returned_at_the_end_goes() {
    // From review: the trailing `if` in the block that ends `$h` only returned, so once
    // the block is flattened, it is empty.
    let wat = r#"
(module
  (import "fprime_v1" "cmd" (func $cmd (param i32 i32) (result i32)))
  (import "fprime_v1" "rsleep" (func $rsleep (param i64)))
  (memory 1)
  (func $h (param i32)
    (block $b
      (br_if $b (local.get 0))
      (call $rsleep (i64.const 1))
      (call $h (i32.sub (local.get 0) (i32.const 1)))
      (if (local.get 0) (then (return))))
    (i32.store (i32.const 64) (i32.const 1)))
  (func (export "main")
    (call $h (call $cmd (i32.const 16) (i32.const 13))))
  (data (i32.const 16) "\00\00\0a\11\00\00\00\00\00\00\00\02\00"))
"#;
    let source = decompiled(wat, Some(&dictionary())).expect("decompiles");
    assert!(!source.contains("{\n        }"), "{source}");
    assert!(!source.contains("{\n            }"), "{source}");
    assert!(source.contains("rsleep(1);"), "{source}");
}

#[test]
fn guards_that_end_main_are_one_if() {
    // `if !a { return } if !b { return } x`, as `if a && b { x }`: `tidy` turns the guards
    // into nested `if`s, and `render` joins them although the second command, written
    // into its `if`, sits between.
    let wat = r#"
(module
  (import "fprime_v1" "cmd" (func $cmd (param i32 i32) (result i32)))
  (import "fprime_v1" "rsleep" (func $rsleep (param i64)))
  (memory 1)
  (func (export "main")
    (if (call $cmd (i32.const 16) (i32.const 13)) (then (return)))
    (if (call $cmd (i32.const 16) (i32.const 13)) (then (return)))
    (call $rsleep (i64.const 5)))
  (data (i32.const 16) "\00\00\0a\11\00\00\00\00\00\00\00\02\00"))
"#;
    let body = main_body(wat, Some(&dictionary()));
    let dp = "Ref.dpDemo.Dp(IMMEDIATE, 2, PROC_TYPE_NONE) == CmdResponse::Ok";
    assert!(
        body.contains(&format!(
            "    if {dp} && {dp} {{\n        rsleep(5);\n    }}\n}}"
        )),
        "{body}"
    );
    assert!(!body.contains("return"), "{body}");
}

/// A `select` of 1 and 0 counts as a truth value but prints as an integer, so an `&&`
/// with it is a bitwise `&`, which evaluates both sides.
fn assert_no_bitwise_join(body: &str) {
    assert!(!body.contains(" & ") && !body.contains(" | "), "{body}");
}

#[test]
fn a_command_is_not_joined_into_a_bitwise_and() {
    // From review: joined, the second command ran even when the first was accepted.
    let wat = r#"
(module
  (import "fprime_v1" "cmd" (func $cmd (param i32 i32) (result i32)))
  (import "fprime_v1" "rsleep" (func $rsleep (param i64)))
  (memory 1)
  (func (export "main")
    (if (call $cmd (i32.const 16) (i32.const 13))
      (then (if (select (i32.const 1) (i32.const 0) (call $cmd (i32.const 16) (i32.const 13)))
        (then (call $rsleep (i64.const 5)))))))
  (data (i32.const 16) "\00\00\0a\11\00\00\00\00\00\00\00\02\00"))
"#;
    let body = main_body(wat, Some(&dictionary()));
    assert_no_bitwise_join(&body);
    assert!(body.contains("rsleep(5);"), "{body}");
}

#[test]
fn a_guarded_division_is_not_joined_into_a_bitwise_and() {
    // From review: joined, `10 / b` ran (and trapped on 0) although `a` returned first.
    let wat = r#"
(module
  (import "fprime_v1" "cmd" (func $cmd (param i32 i32) (result i32)))
  (import "fprime_v1" "rsleep" (func $rsleep (param i64)))
  (memory 1)
  (func $f (param i32 i32)
    (if (local.get 0) (then (return)))
    (if (select (i32.const 1) (i32.const 0) (i32.div_u (i32.const 10) (local.get 1)))
      (then (call $rsleep (i64.const 5)))))
  (func (export "main")
    (call $f (call $cmd (i32.const 16) (i32.const 13)) (call $cmd (i32.const 16) (i32.const 13))))
  (data (i32.const 16) "\00\00\0a\11\00\00\00\00\00\00\00\02\00"))
"#;
    let source = decompiled(wat, Some(&dictionary())).expect("decompiles");
    assert_no_bitwise_join(&source[source.find("pub fn main").expect("main")..]);
    assert!(source.contains("rsleep(5);"), "{source}");
}

#[test]
fn a_nested_division_is_not_joined_into_a_bitwise_and() {
    // `simplify`'s `if a { if b { x } }`: joined, `10 / b` ran even when `a` was false.
    let wat = r#"
(module
  (import "fprime_v1" "cmd" (func $cmd (param i32 i32) (result i32)))
  (import "fprime_v1" "rsleep" (func $rsleep (param i64)))
  (memory 1)
  (func $f (param i32 i32)
    (if (local.get 0)
      (then (if (select (i32.const 1) (i32.const 0) (i32.div_u (i32.const 10) (local.get 1)))
        (then (call $rsleep (i64.const 5))))))
    (call $rsleep (i64.const 6)))
  (func (export "main")
    (call $f (call $cmd (i32.const 16) (i32.const 13)) (call $cmd (i32.const 16) (i32.const 13))))
  (data (i32.const 16) "\00\00\0a\11\00\00\00\00\00\00\00\02\00"))
"#;
    let source = decompiled(wat, Some(&dictionary())).expect("decompiles");
    assert_no_bitwise_join(&source[source.find("pub fn main").expect("main")..]);
    assert!(source.contains("rsleep(5);"), "{source}");
}

/// A no-op retried while the dispatcher refuses it, `$found` left once one is accepted.
const RETRY: &str = r#"
(module
  (import "fprime_v1" "cmd" (func $cmd (param i32 i32) (result i32)))
  (import "fprime_v1" "rsleep" (func $rsleep (param i64)))
  (memory 1)
  (func (export "main")
    (block $found
      (loop $retry
        BODY
        (br_if $retry (call $cmd (i32.const 16) (i32.const 13))))
      (call $rsleep (i64.const 7)))
    (call $rsleep (i64.const 9)))
  (data (i32.const 16) "\00\00\0a\11\00\00\00\00\00\00\00\02\00"))
"#;

#[test]
fn leaving_a_loop_to_skip_what_follows_it_sets_a_flag() {
    let wat = RETRY.replace(
        "BODY",
        "(br_if $found (i32.eqz (call $cmd (i32.const 16) (i32.const 13))))
         (call $rsleep (i64.const 1000))",
    );
    let body = main_body(&wat, Some(&dictionary()));
    assert!(!body.contains("'b"), "{body}");
    assert!(
        body.contains("    let mut found = false;\n    loop {\n"),
        "{body}"
    );
    assert!(
        body.contains("found = true;\n            break;\n"),
        "{body}"
    );
    assert!(
        body.contains("    if !found {\n        rsleep(7);\n    }\n    rsleep(9);\n}"),
        "{body}"
    );
}

#[test]
fn a_flag_set_in_an_inner_loop_breaks_the_outer_one() {
    let wat = RETRY.replace(
        "BODY",
        "(loop $inner
           (br_if $found (i32.eqz (call $cmd (i32.const 16) (i32.const 13))))
           (call $rsleep (i64.const 1000))
           (br_if $inner (call $cmd (i32.const 16) (i32.const 13))))",
    );
    let body = main_body(&wat, Some(&dictionary()));
    assert!(body.contains("found = true;\n"), "{body}");
    // The flag's loop is named, and the inner `break` names it.
    let outer = body.find(": loop {").expect("a named outer loop");
    let label = &body[body[..outer].rfind(char::is_whitespace).unwrap() + 1..outer];
    assert!(body.contains(&format!("break {label};")), "{body}");
    assert!(
        body.contains("if !found {\n        rsleep(7);\n    }"),
        "{body}"
    );
}

#[test]
fn a_break_that_carries_a_value_out_keeps_its_block() {
    // From review: as a flag, `v1` (set before the `break` and at the tail's end) was
    // possibly uninitialised where it is read, which Rust rejects.
    let wat = r#"
(module
  (import "fprime_v1" "cmd" (func $cmd (param i32 i32) (result i32)))
  (import "fprime_v1" "rsleep" (func $rsleep (param i64)))
  (memory 1)
  (func $f (param $x i32) (result i32) (local $i i32)
    (local.set $i (i32.const 5))
    (block $b
      (loop $L
        (br_if $b (i32.eqz (call $cmd (local.get $x) (i32.const 13))))
        (local.set $i (i32.sub (local.get $i) (i32.const 1)))
        (br_if $L (local.get $i)))
      (call $rsleep (i64.const 7)))
    (call $rsleep (i64.const 9))
    (local.get $i))
  (func (export "main")
    (call $rsleep (i64.extend_i32_u (call $f (i32.const 16)))))
  (data (i32.const 16) "\00\00\0a\11\00\00\00\00\00\00\00\02\00"))
"#;
    let source = decompiled(wat, Some(&dictionary())).expect("decompiles");
    assert!(!source.contains("found"), "{source}");
    assert!(source.contains("rsleep(7);"), "{source}");
}

#[test]
fn a_value_only_the_loops_normal_exit_sets_keeps_its_block() {
    // From fuzzing (seed 1100020095): `$v` is set only on the way out of the loop's
    // end, and read after it. Behind a flag, the early exit reaches that read too, and
    // Rust rejects it as possibly uninitialised.
    let wat = r#"
(module
  (import "fprime_v1" "cmd" (func $cmd (param i32 i32) (result i32)))
  (import "fprime_v1" "rsleep" (func $rsleep (param i64)))
  (memory 1)
  (func (export "main") (local $i i32) (local $v i32)
    (local.set $i (i32.const 2))
    (block $b
      (loop $L
        (br_if $b (i32.eqz (call $cmd (i32.const 16) (i32.const 13))))
        (local.set $i (i32.sub (local.get $i) (i32.const 1)))
        (br_if $L (local.get $i))
        (local.set $v (call $cmd (i32.const 16) (i32.const 13))))
      (call $rsleep (i64.extend_i32_u (local.get $v))))
    (call $rsleep (i64.const 9)))
  (data (i32.const 16) "\00\00\0a\11\00\00\00\00\00\00\00\02\00"))
"#;
    let body = main_body(wat, Some(&dictionary()));
    assert!(!body.contains("found"), "{body}");
}

#[test]
fn a_flag_tested_to_leave_an_outer_loop_reads_as_a_bool() {
    // From review: `test_first` negates the flag's `!found`, which printed as
    // `(found as u32) != 0`.
    let wat = RETRY
        .replace(
            "BODY",
            "(br_if $found (i32.eqz (call $cmd (i32.const 16) (i32.const 13))))
             (call $rsleep (i64.const 1000))",
        )
        .replace("(block $found", "(loop $outer (block $found")
        .replace(
            "(call $rsleep (i64.const 7)))",
            "(call $rsleep (i64.const 7)) (br $outer)))",
        );
    let body = main_body(&wat, Some(&dictionary()));
    assert!(body.contains("let mut found = false;"), "{body}");
    assert!(!body.contains("found as"), "{body}");
    assert!(body.contains("if found {"), "{body}");
}

#[test]
fn a_jump_table_gets_its_arms_code() {
    // A `match` as LLVM emits it: a `br_table` out of nested blocks, each arm's code
    // after its block, all leaving `$end`.
    let wat = r#"
(module
  (import "fprime_v1" "cmd" (func $cmd (param i32 i32) (result i32)))
  (import "fprime_v1" "rsleep" (func $rsleep (param i64)))
  (memory 1)
  (func (export "main")
    (block $end
      (block $one
        (block $zero
          (block $other
            (br_table $zero $one $other (call $cmd (i32.const 16) (i32.const 13))))
          (call $rsleep (i64.const 3))
          (br $end))
        (call $rsleep (i64.const 1))
        (br $end))
      (call $rsleep (i64.const 2)))
    (call $rsleep (i64.const 9)))
  (data (i32.const 16) "\00\00\0a\11\00\00\00\00\00\00\00\02\00"))
"#;
    let body = main_body(wat, Some(&dictionary()));
    assert!(!body.contains("'b"), "{body}");
    let arms = [
        ("0 => {", "rsleep(1);"),
        ("1 => {", "rsleep(2);"),
        ("_ => {", "rsleep(3);"),
    ];
    for (arm, code) in arms {
        assert!(
            body.contains(&format!("        {arm}\n            {code}\n        }}")),
            "{body}"
        );
    }
    assert!(body.ends_with("    }\n    rsleep(9);\n}\n"), "{body}");
}

#[test]
fn a_loops_step_stays_out_of_a_match_arm() {
    // From review: the one arm that falls through took the loop's step and test, which
    // then read as `if v0 + 1 < 10 { v0 = v0 + 1; continue; } break;` inside the arm.
    let wat = r#"
(module
  (import "fprime_v1" "cmd" (func $cmd (param i32 i32) (result i32)))
  (import "fprime_v1" "rsleep" (func $rsleep (param i64)))
  (memory 1)
  (func (export "main") (local i32)
    (loop $l
      (block $one
        (block $zero
          (block $other
            (br_table $zero $one $other (call $cmd (i32.const 16) (i32.const 13))))
          (call $rsleep (i64.const 3))
          (br $l))
        (call $rsleep (i64.const 1))
        (return))
      (call $rsleep (i64.const 2))
      (local.set 0 (i32.add (local.get 0) (i32.const 1)))
      (br_if $l (i32.lt_u (local.get 0) (i32.const 10)))))
  (data (i32.const 16) "\00\00\0a\11\00\00\00\00\00\00\00\02\00"))
"#;
    let body = main_body(wat, Some(&dictionary()));
    assert!(!body.contains("'b"), "{body}");
    assert!(body.contains("            1 => {}\n"), "{body}");
    // The step and test end the loop's body, as `test_first` writes them.
    assert!(
        body.contains(
            "        rsleep(2);\n        if ((v0 + 1) as u32) >= 10 {\n            break;\n"
        ),
        "{body}"
    );
}

/// A command sent from a frame, of a length the decompiler cannot know: the frame stays
/// bytes. Its first byte used is 4 above the stack pointer.
const FRAME: &str = r#"
(module
  (import "fprime_v1" "cmd" (func $cmd (param i32 i32) (result i32)))
  (memory 1)
  (global $sp (mut i32) (i32.const 1024))
  (func (export "main") (local $p i32)
    (local.set $p (i32.sub (global.get $sp) (i32.const 32)))
    (global.set $sp (local.get $p))
    (i32.store8 offset=4 (local.get $p) (call $cmd (i32.const 16) (i32.const 13)))
    ;; A length the decompiler cannot know: the command stays raw, its buffer a frame.
    (drop (call $cmd (i32.add (local.get $p) (i32.const 4))
      (call $cmd (i32.const 16) (i32.const 13))))
    (global.set $sp (i32.add (local.get $p) (i32.const 32))))
  (data (i32.const 16) "\00\00\0a\11\00\00\00\00\00\00\00\02\00"))
"#;

#[test]
fn raw_memory_reserves_the_originals() {
    // Found by `decompile_diff` (seed 940004349): a raw command buffer at the original's
    // address lay past the end of the recompiled module's smaller memory, and trapped.
    // In bytes, whatever size the pages: here three of 64 KiB.
    let wat = r#"
(module
  (import "fprime_v1" "cmd" (func $cmd (param i32 i32) (result i32)))
  (memory 3)
  (func (export "main")
    (i32.store8 (i32.const 70000) (call $cmd (i32.const 16) (i32.const 13)))
    (drop (call $cmd (i32.const 70000) (call $cmd (i32.const 16) (i32.const 13)))))
  (data (i32.const 16) "\00\00\0a\11\00\00\00\00\00\00\00\02\00"))
"#;
    let source = decompiled(wat, Some(&dictionary())).expect("decompiles");
    assert!(
        source.contains("#[used]\nstatic mut __MEMORY: [u8; 196608] = [0; 196608];\n"),
        "{source}"
    );
    // Nothing at the original's addresses, nothing to reserve.
    let source = decompiled(CHECKED_DP, Some(&dictionary())).expect("decompiles");
    assert!(!source.contains("__MEMORY"), "{source}");
}

#[test]
fn a_frame_copy_keeps_the_stack_pointers_alignment() {
    // Found by `decompile_diff` (seed 940004349): the executor folds alignment tests on
    // the stack pointer, 16-byte aligned, so the frame copy must start at an aligned
    // offset from it and be aligned itself. Here the first byte used is 4 bytes above
    // the stack pointer: the copy starts at the stack pointer.
    let source = decompiled(FRAME, Some(&dictionary())).expect("decompiles");
    assert!(
        source.contains("#[repr(C, align(16))]\nstruct __Frame<const N: usize>"),
        "{source}"
    );
    // From 4 below the byte used, to just past it.
    assert!(source.contains("__Frame([0u8; 5])"), "{source}");
    assert!(
        source.contains("__frame0.as_mut_ptr() as usize + 4"),
        "{source}"
    );
}

#[test]
fn an_indirect_call_takes_its_own_types_arguments() {
    // From fuzzing (smith:1300878965): the call's signature was taken from a function
    // in the table, which need not have it. With none of its arguments taken, the `7`
    // stood in for its result here; in the fuzzer's module a leftover `i64` reached a
    // 32-bit shift, whose byte view then indexed past its four bytes.
    let wat = r#"
(module
  (type $none (func))
  (type $id (func (param i64) (result i64)))
  (import "fprime_v1" "rsleep" (func $rsleep (param i64)))
  (table 1 funcref)
  (elem (i32.const 0) $f)
  (memory 1)
  (func $f)
  (func (export "main")
    (call $rsleep (call_indirect (type $id) (i64.const 7) (i32.const 0)))))
"#;
    let source = decompiled(wat, None).expect("decompiles");
    assert!(source.contains("call_indirect"), "{source}");
    assert!(!source.contains("rsleep(7)"), "{source}");
}

#[test]
fn raw_code_finds_the_originals_data_at_its_addresses() {
    // From fuzzing (seed 1300018578): once memory was lost track of, a constant command
    // in a data segment was sent raw from the original's address, where the recompiled
    // module keeps something else. That memory is now `__MEMORY`, laid out with the
    // original's data, and the original's addresses are looked up in it.
    let wat = r#"
(module
  (import "fprime_v1" "cmd" (func $cmd (param i32 i32) (result i32)))
  (memory 1)
  (global $sp (mut i32) (i32.const 1024))
  (func (export "main") (param $p i32)
    ;; Somewhere unknown: everything memory held is forgotten.
    (i32.store (local.get $p) (i32.const 0))
    (drop (call $cmd (i32.const 2048) (i32.const 13))))
  (data (i32.const 2048) "\00\00\0a\11\00\00\00\00\00\00\00\02\00"))
"#;
    let source = decompiled(wat, Some(&dictionary())).expect("decompiles");
    assert!(
        source.contains("cmd(__at(2048 as usize) as i32, 13)"),
        "{source}"
    );
    assert!(source.contains("unsafe { __image() };"), "{source}");
    assert!(
        source.contains("memory[2048..2061].copy_from_slice(b\"\\x00\\x00\\x0a\\x11"),
        "{source}"
    );
    assert!(source.contains("if a >= 1024 && a < 65536"), "{source}");
}

#[test]
fn a_value_squared_over_and_over_is_named_not_spelled_out() {
    // From fuzzing (mutate:1500766192, mutate:1500582912): a value built from reused
    // ones is a small DAG that spells an exponential tree. Comparing passes by their
    // `Debug` text, counting reads by walking the tree, and printing it each took that
    // long. A value that big is now bound to a variable where it is computed, whichever
    // way it was reused: a local, a global, memory.
    let through = [
        (
            "(local $x i64) (local.set $x (local.get $p))",
            "(local.set $x (i64.mul (local.get $x) (local.get $x)))",
            "(local.get $x)",
        ),
        (
            "(global.set $g (local.get $p))",
            "(global.set $g (i64.mul (global.get $g) (global.get $g)))",
            "(global.get $g)",
        ),
        (
            "(i64.store (i32.const 64) (local.get $p))",
            "(i64.store (i32.const 64) (i64.mul (i64.load (i32.const 64)) (i64.load (i32.const 64))))",
            "(i64.load (i32.const 64))",
        ),
    ];
    for (init, square, result) in through {
        let squares = format!("{square}\n").repeat(60);
        let wat = format!(
            r#"
(module
  (import "fprime_v1" "rsleep" (func $rsleep (param i64)))
  (memory 1)
  (global $g (mut i64) (i64.const 0))
  (func (export "main") (param $p i64)
    {init}
    {squares}
    (call $rsleep {result})))
"#
        );
        let begun = std::time::Instant::now();
        let source = decompiled(&wat, None).expect("decompiles");
        assert!(
            begun.elapsed().as_secs() < 10,
            "{init}: took {:?}",
            begun.elapsed()
        );
        assert!(source.len() < 100_000, "{init}: {} bytes", source.len());
        assert!(source.contains("rsleep("), "{source}");
    }
}

// With a symbol file.

mod with_symbols {
    use super::*;
    use crate::decompile::Symbols;
    use gimli::write::{
        Address, AttributeValue, DwarfUnit, EndianVec, LineProgram, LineString, Sections,
    };
    use gimli::{Encoding, Format, LineEncoding, LittleEndian};
    use wasmparser::{Operator, Parser, Payload};

    const FILE: &str = "src/bin/seq.rs";
    const ROOT: &str = "/work/seqs";

    /// What the DWARF says. Lines are of [`FILE`].
    #[derive(Default)]
    struct Debug {
        /// The line of the `n`th `call` in the code section, in order.
        call_lines: Vec<u64>,
        /// `(name, type name, declared line)`, in `main`.
        locals: Vec<(&'static str, &'static str, u64)>,
        /// `(inlined function, constant first argument, call line)`, in `main`.
        inlined: Vec<(&'static str, i64, u64)>,
        /// A subprogram for defined function `n` (counted from the first one the module
        /// defines): its mangled name and parameter names.
        functions: Vec<(usize, &'static str, Vec<&'static str>)>,
    }

    /// The offsets, into the code section's contents, of each `call`, and of each defined
    /// function's body.
    fn code_offsets(wasm: &[u8]) -> (Vec<u64>, Vec<std::ops::Range<u64>>, u64) {
        let mut calls = Vec::new();
        let mut bodies = Vec::new();
        let mut start = 0;
        let mut end = 0;
        for payload in Parser::new(0).parse_all(wasm) {
            match payload.unwrap() {
                Payload::CodeSectionStart { range, .. } => {
                    start = range.start as u64;
                    end = range.end as u64 - start;
                }
                Payload::CodeSectionEntry(body) => {
                    let mut reader = body.get_operators_reader().unwrap();
                    let first = reader.original_position() as u64 - start;
                    bodies.push(first..body.range().end as u64 - start);
                    while !reader.eof() {
                        let (op, at) = reader.read_with_offset().unwrap();
                        if let Operator::Call { .. } = op {
                            calls.push(at as u64 - start);
                        }
                    }
                }
                _ => {}
            }
        }
        (calls, bodies, end)
    }

    /// `wasm` with `debug` as its DWARF: a module linked with debug info, which is its
    /// own symbol file.
    fn with_dwarf(wasm: &[u8], debug: &Debug) -> Vec<u8> {
        let (calls, bodies, code_len) = code_offsets(wasm);
        let encoding = Encoding {
            format: Format::Dwarf32,
            version: 4,
            address_size: 4,
        };
        let mut dwarf = DwarfUnit::new(encoding);
        let mut program = LineProgram::new(
            encoding,
            LineEncoding::default(),
            LineString::String(ROOT.into()),
            None,
            LineString::String(FILE.into()),
            None,
        );
        let dir = program.default_directory();
        let file = program.add_file(LineString::String(FILE.into()), dir, None);
        program.begin_sequence(Some(Address::Constant(0)));
        for (at, line) in calls.iter().zip(&debug.call_lines) {
            program.row().address_offset = *at;
            program.row().file = file;
            program.row().line = *line;
            program.generate_row();
        }
        program.end_sequence(code_len);
        dwarf.unit.line_program = program;

        let root = dwarf.unit.root();
        let entry = dwarf.unit.get_mut(root);
        entry.set(gimli::DW_AT_name, AttributeValue::String(FILE.into()));
        entry.set(gimli::DW_AT_comp_dir, AttributeValue::String(ROOT.into()));
        entry.set(
            gimli::DW_AT_low_pc,
            AttributeValue::Address(Address::Constant(0)),
        );
        entry.set(gimli::DW_AT_high_pc, AttributeValue::Udata(code_len));
        entry.set(gimli::DW_AT_stmt_list, AttributeValue::LineProgramRef);

        let main = dwarf.unit.add(root, gimli::DW_TAG_subprogram);
        let range = bodies[0].clone();
        let e = dwarf.unit.get_mut(main);
        e.set(gimli::DW_AT_name, AttributeValue::String("main".into()));
        e.set(
            gimli::DW_AT_low_pc,
            AttributeValue::Address(Address::Constant(range.start)),
        );
        e.set(
            gimli::DW_AT_high_pc,
            AttributeValue::Udata(range.end - range.start),
        );

        let mut types = std::collections::HashMap::new();
        for (name, ty, line) in &debug.locals {
            let ty = *types.entry(*ty).or_insert_with(|| {
                let t = dwarf.unit.add(root, gimli::DW_TAG_structure_type);
                dwarf.unit.get_mut(t).set(
                    gimli::DW_AT_name,
                    AttributeValue::String(ty.as_bytes().to_vec()),
                );
                t
            });
            let v = dwarf.unit.add(main, gimli::DW_TAG_variable);
            let e = dwarf.unit.get_mut(v);
            e.set(
                gimli::DW_AT_name,
                AttributeValue::String(name.as_bytes().to_vec()),
            );
            e.set(
                gimli::DW_AT_decl_file,
                AttributeValue::FileIndex(Some(file)),
            );
            e.set(gimli::DW_AT_decl_line, AttributeValue::Udata(*line));
            e.set(gimli::DW_AT_type, AttributeValue::UnitRef(ty));
        }
        for (function, arg, line) in &debug.inlined {
            let origin = dwarf.unit.add(root, gimli::DW_TAG_subprogram);
            dwarf.unit.get_mut(origin).set(
                gimli::DW_AT_linkage_name,
                AttributeValue::String(function.as_bytes().to_vec()),
            );
            let call = dwarf.unit.add(main, gimli::DW_TAG_inlined_subroutine);
            let e = dwarf.unit.get_mut(call);
            e.set(
                gimli::DW_AT_abstract_origin,
                AttributeValue::UnitRef(origin),
            );
            e.set(
                gimli::DW_AT_call_file,
                AttributeValue::FileIndex(Some(file)),
            );
            e.set(gimli::DW_AT_call_line, AttributeValue::Udata(*line));
            let p = dwarf.unit.add(call, gimli::DW_TAG_formal_parameter);
            dwarf
                .unit
                .get_mut(p)
                .set(gimli::DW_AT_const_value, AttributeValue::Sdata(*arg));
        }
        for (n, name, params) in &debug.functions {
            let range = bodies[*n].clone();
            let f = dwarf.unit.add(root, gimli::DW_TAG_subprogram);
            let e = dwarf.unit.get_mut(f);
            e.set(
                gimli::DW_AT_linkage_name,
                AttributeValue::String(name.as_bytes().to_vec()),
            );
            e.set(
                gimli::DW_AT_low_pc,
                AttributeValue::Address(Address::Constant(range.start)),
            );
            e.set(
                gimli::DW_AT_high_pc,
                AttributeValue::Udata(range.end - range.start),
            );
            for param in params {
                let p = dwarf.unit.add(f, gimli::DW_TAG_formal_parameter);
                dwarf.unit.get_mut(p).set(
                    gimli::DW_AT_name,
                    AttributeValue::String(param.as_bytes().to_vec()),
                );
            }
        }

        let mut sections = Sections::new(EndianVec::new(LittleEndian));
        dwarf.write(&mut sections).unwrap();
        let mut out = wasm.to_vec();
        sections
            .for_each(|id, data| {
                if !data.slice().is_empty() {
                    use wasm_encoder::{CustomSection, Section};
                    CustomSection {
                        name: id.name().into(),
                        data: data.slice().into(),
                    }
                    .append_to(&mut out);
                }
                Ok::<_, ()>(())
            })
            .unwrap();
        out
    }

    fn decompiled_with(wat: &str, debug: &Debug) -> String {
        let wasm = wat::parse_str(wat).expect("valid wat");
        let symbols = Symbols::parse(&with_dwarf(&wasm, debug), &wasm).expect("symbols");
        let dictionary = dictionary();
        decompile(
            &wasm,
            Some(&dictionary),
            Some(&symbols),
            &Options {
                crate_name: "seq".into(),
                source_name: "test.wasm".into(),
            },
        )
        .expect("decompiles")
        .source
    }

    const SERVE: &str = r#"
(module
  (import "fprime_v1" "serial_recv" (func $recv (param i32 i32 i32 i32 i32) (result i32)))
  (import "fprime_v1" "serial_send" (func $send (param i32 i32 i32)))
  (import "fprime_v1" "cmd" (func $cmd (param i32 i32) (result i32)))
  (memory 1)
  (func (export "main")
    (drop (call $recv (i32.const 0) (i32.const 64) (i32.const 4) (i32.const 80) (i32.const 0)))
    (call $send (i32.const 0) (i32.const 64) (i32.const 4))
    (if (call $cmd (i32.const 16) (i32.const 13))
      (then (call $send (i32.const 0) (i32.const 64) (i32.const 4)))))
  (data (i32.const 16) "\00\00\0a\11\00\00\00\00\00\00\00\02\00"))
"#;

    fn serve_debug() -> Debug {
        Debug {
            call_lines: vec![12, 13, 14, 15],
            locals: vec![
                ("requests", "Queue<u32, 4>", 9),
                ("replies", "Sender<u32, 4>", 10),
                ("request", "u32", 12),
                ("iter", "Range<u32>", 11),
                ("dp", "CmdResponse", 14),
            ],
            inlined: vec![
                (
                    "_RNvMNtCs1_11fprime_core6serialINtB2_5QueuemKj4_E3newCs2_3seq",
                    0,
                    9,
                ),
                (
                    "_RNvMs_NtCs1_11fprime_core6serialINtB4_6SendermKj4_E3newCs2_3seq",
                    0,
                    10,
                ),
            ],
            functions: vec![],
        }
    }

    #[test]
    fn names_ports_and_values_as_the_source_did() {
        let source = decompiled_with(SERVE, &serve_debug());
        assert!(
            source.contains("let requests = serial_in!(u32, 0);"),
            "{source}"
        );
        assert!(
            source.contains("let replies = serial_out!(u32, 0);"),
            "{source}"
        );
        assert!(
            source.contains("let request = requests.recv_block(); // line 12"),
            "{source}"
        );
        assert!(
            source.contains("replies.send(request); // line 13"),
            "{source}"
        );
        // Written into its `if`, the response has no binding to name.
        assert!(
            source.contains("    // line 14\n    if Ref.dpDemo.Dp("),
            "{source}"
        );
        assert!(source.contains("of `src/bin/seq.rs`"), "{source}");
    }

    #[test]
    fn a_line_that_declares_two_values_names_neither() {
        let mut debug = serve_debug();
        debug.locals.push(("other", "u32", 12));
        let source = decompiled_with(SERVE, &debug);
        assert!(
            source.contains("let received = requests.recv_block();"),
            "{source}"
        );
    }

    #[test]
    fn a_call_written_into_its_if_says_its_line_above_it() {
        let source = decompiled_with(
            r#"
(module
  (import "fprime_v1" "cmd" (func $cmd (param i32 i32) (result i32)))
  (import "fprime_v1" "rsleep" (func $rsleep (param i64)))
  (memory 1)
  (func (export "main")
    (if (i32.eqz (call $cmd (i32.const 16) (i32.const 13)))
      (then (call $rsleep (i64.const 5)))))
  (data (i32.const 16) "\00\00\0a\11\00\00\00\00\00\00\00\02\00"))
"#,
            &Debug {
                call_lines: vec![20, 21],
                ..Debug::default()
            },
        );
        assert!(
            source.contains(
                "    // line 20\n    if Ref.dpDemo.Dp(IMMEDIATE, 2, PROC_TYPE_NONE) == CmdResponse::Ok {\n        rsleep(5); // line 21\n"
            ),
            "{source}"
        );
    }

    #[test]
    fn names_a_helper_and_its_parameters() {
        // Recursive, so decompiled on its own rather than inlined.
        let wat = r#"
(module
  (import "fprime_v1" "rsleep" (func $rsleep (param i64)))
  (memory 1)
  (func (export "main")
    (call $wait (i32.load (i32.const 70000))))
  (func $wait (param $n i32)
    (if (local.get $n)
      (then
        (call $rsleep (i64.extend_i32_u (local.get $n)))
        (call $wait (i32.sub (local.get $n) (i32.const 1)))))))
"#;
        let plain = decompiled(wat, Some(&dictionary())).expect("decompiles");
        assert!(plain.contains("unsafe fn func_2(t1: i32)"), "{plain}");
        let source = decompiled_with(
            wat,
            &Debug {
                call_lines: vec![5, 30, 31],
                functions: vec![(1, "_RNvCs2_3seq12wait_a_while", vec!["micros"])],
                ..Debug::default()
            },
        );
        assert!(
            source.contains("unsafe fn wait_a_while(micros: i32)"),
            "{source}"
        );
        assert!(source.contains("unsafe { wait_a_while("), "{source}");
        assert!(
            source.contains("rsleep(micros as u32 as u64); // line 30"),
            "{source}"
        );
        assert!(!source.contains("func_"), "{source}");
    }

    #[test]
    fn symbols_for_another_build_are_refused() {
        let wasm = wat::parse_str(SERVE).unwrap();
        let symbols = with_dwarf(&wasm, &serve_debug());
        let other = wat::parse_str(&SERVE.replace("(i32.const 13)", "(i32.const 12)")).unwrap();
        let err = Symbols::parse(&symbols, &other).err().expect("refused");
        assert!(err.to_string().contains("no `spacewasm.code`"), "{err}");

        // Split, its hash says which code it is for.
        let mut split = symbols.clone();
        use wasm_encoder::{CustomSection, Section};
        CustomSection {
            name: "spacewasm.code".into(),
            data: vec![0; 8].into(),
        }
        .append_to(&mut split);
        let err = Symbols::parse(&split, &wasm).err().expect("refused");
        assert!(err.to_string().contains("another build"), "{err}");
    }

    #[test]
    fn symbols_without_debug_info_are_refused() {
        let wasm = wat::parse_str(SERVE).unwrap();
        let err = Symbols::parse(&wasm, &wasm).err().expect("refused");
        assert!(err.to_string().contains("no debug info"), "{err}");
    }
}
