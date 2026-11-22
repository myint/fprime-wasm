//! Decompiled from `tlm_string.wasm` by `fprime-wasm decompile`.
//!
//! Names, comments and the original structure are gone: what is here is what the
//! module does, written back in the sequencing DSL.
#![no_std]
#![no_main]

use roundtrip::*;

#[fprime_main]
pub fn main() {
    let (name_ch, _) = Ref.typeDemo.NameCh();
    if !name_ch.is_empty() {
        CdhCore.cmdDisp.CMD_NO_OP();
    }
}
