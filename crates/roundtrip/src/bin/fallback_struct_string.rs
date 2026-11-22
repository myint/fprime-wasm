//! Decompiled from `fallback_struct_string.wasm` by `fprime-wasm decompile`.
//!
//! Names, comments and the original structure are gone: what is here is what the
//! module does, written back in the sequencing DSL.
#![no_std]
#![no_main]

use roundtrip::*;

#[fprime_main]
pub fn main() {
    Ref.typeDemo.SEND_COLOR_INFO(ColorInfoStruct {
        color: RED,
        name: StrTruncate::truncate("crimson"),
    });
}
