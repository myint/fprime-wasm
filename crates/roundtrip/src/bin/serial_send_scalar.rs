//! Decompiled from `serial_send_scalar.wasm` by `fprime-wasm decompile`.
//!
//! Names, comments and the original structure are gone: what is here is what the
//! module does, written back in the sequencing DSL.
#![no_std]
#![no_main]

use roundtrip::*;

#[fprime_main]
pub fn main() {
    let serial_out_0 = serial_out!(u32, 0);
    serial_out_0.send(7);
}
