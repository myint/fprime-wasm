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
    assert!(
        body.contains("let response = Ref.dpDemo.Dp(IMMEDIATE, 2, PROC_TYPE_NONE);"),
        "{body}"
    );
    assert!(body.contains("if response != CmdResponse::Ok {"), "{body}");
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
        body.contains("let (commands_dispatched, _) = CdhCore.cmdDisp.CommandsDispatched();"),
        "{body}"
    );
    assert!(body.contains("if commands_dispatched > 5 {"), "{body}");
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
fn a_loop_with_a_known_trip_count_is_unrolled() {
    // Three sends of the same command, by a counted loop.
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
        3,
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
    assert!(body.contains("loop {"), "{body}");
    assert!(body.contains("CdhCore.cmdDisp.CMD_NO_OP()"), "{body}");
}

#[test]
fn a_module_without_main_is_an_error() {
    let wasm = wat::parse_str("(module (func (export \"start\")))").unwrap();
    let err = decompile(
        &wasm,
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
