//! Decompiled from `cmd_mixed_scalars.wasm` by `fprime-wasm decompile`.
//!
//! Names, comments and the original structure are gone: what is here is what the
//! module does, written back in the sequencing DSL.
#![no_std]
#![no_main]

use roundtrip::*;

#[fprime_main]
pub fn main() {
    CdhCore.cmdDisp.CMD_TEST_CMD_1(-1, -2.5, 3);
}
