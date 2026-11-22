//! Decompiled from `fallback_scalar.wasm` by `fprime-wasm decompile`.
//!
//! Names, comments and the original structure are gone: what is here is what the
//! module does, written back in the sequencing DSL.
#![no_std]
#![no_main]

use roundtrip::*;

#[fprime_main]
pub fn main() {
    let (commands_dispatched, _) = CdhCore.cmdDisp.CommandsDispatched();
    Ref.dpDemo
        .Dp(IMMEDIATE, commands_dispatched, PROC_TYPE_NONE);
}
