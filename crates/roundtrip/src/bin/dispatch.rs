//! Decompiled from `dispatch.wasm` by `fprime-wasm decompile`.
//!
//! Names, comments and the original structure are gone: what is here is what the
//! module does, written back in the sequencing DSL.
#![no_std]
#![no_main]

use roundtrip::*;

#[fprime_main]
pub fn main() {
    set_fail_mode(FailMode::Permissive);
    Ref.wasmSeq.LOAD("helloworld");
}
