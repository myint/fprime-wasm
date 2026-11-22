//! Decompiled from `hungry.wasm` by `fprime-wasm decompile`.
//!
//! Names, comments and the original structure are gone: what is here is what the
//! module does, written back in the sequencing DSL.
#![no_std]
#![no_main]

use roundtrip::*;

#[fprime_main]
pub fn main() {
    core::arch::wasm32::memory_grow(0, 100_000 as usize) as i32;
}
