//! Decompiled from `tlm_struct.wasm` by `fprime-wasm decompile`.
//!
//! Names, comments and the original structure are gone: what is here is what the
//! module does, written back in the sequencing DSL.
#![no_std]
#![no_main]

use roundtrip::*;

#[fprime_main]
pub fn main() {
    let (scalar_struct_ch, _) = Ref.typeDemo.ScalarStructCh();
    if scalar_struct_ch.u32 == 0 {
        return;
    }
    CdhCore.cmdDisp.CMD_NO_OP();
}
