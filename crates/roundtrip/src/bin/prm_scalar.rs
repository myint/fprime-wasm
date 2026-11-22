//! Decompiled from `prm_scalar.wasm` by `fprime-wasm decompile`.
//!
//! Names, comments and the original structure are gone: what is here is what the
//! module does, written back in the sequencing DSL.
#![no_std]
#![no_main]

use roundtrip::*;

#[fprime_main]
pub fn main() {
    let parameter1 = Ref.recvBuffComp.parameter1();
    if parameter1 != 0 {
        CdhCore.cmdDisp.CMD_NO_OP();
    }
}
