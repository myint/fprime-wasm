//! Decompiled from `tlm_scalar_x8.wasm` by `fprime-wasm decompile`.
//!
//! Names, comments and the original structure are gone: what is here is what the
//! module does, written back in the sequencing DSL.
#![no_std]
#![no_main]

use roundtrip::*;

#[fprime_main]
pub fn main() {
    let (scalar_u8_ch, _) = Ref.typeDemo.ScalarU8Ch();
    let (scalar_u16_ch, _) = Ref.typeDemo.ScalarU16Ch();
    let (scalar_u32_ch, _) = Ref.typeDemo.ScalarU32Ch();
    let (scalar_u64_ch, _) = Ref.typeDemo.ScalarU64Ch();
    let (scalar_i8_ch, _) = Ref.typeDemo.ScalarI8Ch();
    let (scalar_i16_ch, _) = Ref.typeDemo.ScalarI16Ch();
    let (scalar_i32_ch, _) = Ref.typeDemo.ScalarI32Ch();
    let (scalar_i64_ch, _) = Ref.typeDemo.ScalarI64Ch();
    if (scalar_i32_ch as i64
        + (scalar_i8_ch as i64 as u64
            + (scalar_u32_ch as u64 + (scalar_u8_ch as u64 + scalar_u16_ch as u64) + scalar_u64_ch)
            + scalar_i16_ch as i64 as u64) as i64)
        != 0 - scalar_i64_ch
    {
        CdhCore.cmdDisp.CMD_NO_OP();
    }
}
