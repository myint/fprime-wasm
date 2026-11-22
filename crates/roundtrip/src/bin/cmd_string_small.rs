//! Decompiled from `cmd_string_small.wasm` by `fprime-wasm decompile`.
//!
//! Names, comments and the original structure are gone: what is here is what the
//! module does, written back in the sequencing DSL.
#![no_std]
#![no_main]

use roundtrip::*;

#[fprime_main]
pub fn main() {
    CdhCore.cmdDisp.CMD_NO_OP_STRING("a small string argument");
}
