//! Decompiled from `mixed_small.wasm` by `fprime-wasm decompile`.
//!
//! Names, comments and the original structure are gone: what is here is what the
//! module does, written back in the sequencing DSL.
#![no_std]
#![no_main]

use roundtrip::*;

#[fprime_main]
pub fn main() {
    CdhCore.cmdDisp.CMD_NO_OP();
    CdhCore.cmdDisp.CMD_NO_OP_STRING("starting");
    Ref.dpDemo.SelectColor(BLUE);
    Ref.dpDemo.Dp(IMMEDIATE, 0, PROC_TYPE_NONE);
}
