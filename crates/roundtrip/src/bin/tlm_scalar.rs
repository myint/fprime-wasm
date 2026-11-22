//! Decompiled from `tlm_scalar.wasm` by `fprime-wasm decompile`.
//!
//! Names, comments and the original structure are gone: what is here is what the
//! module does, written back in the sequencing DSL.
#![no_std]
#![no_main]

use roundtrip::*;

#[fprime_main]
pub fn main() {
    let (scalar_u32_ch, scalar_u32_ch_time) = Ref.typeDemo.ScalarU32Ch();
    if scalar_u32_ch < 3 {
        return;
    }
    if scalar_u32_ch_time.seconds <= 1 {
        return;
    }
    CdhCore.cmdDisp.CMD_NO_OP();
}
