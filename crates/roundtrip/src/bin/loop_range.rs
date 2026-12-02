//! Decompiled from `loop_range.wasm` by `fprime-wasm decompile`.
//!
//! Names, comments and the original structure are gone: what is here is what the
//! module does, written back in the sequencing DSL.
#![no_std]
#![no_main]

use roundtrip::*;

#[fprime_main]
pub fn main() {
    for i in 0..3 {
        Ref.dpDemo.Dp(IMMEDIATE, i as u32, PROC_TYPE_NONE);
        if i == 1 {
            Ref.dpDemo.SelectColor(BLUE);
        }
    }
    for i in (0..4).rev() {
        Ref.dpDemo.Dp(ASYNC, i as u32, PROC_TYPE_ONE);
    }
    for i in (0..10).step_by(3) {
        Ref.dpDemo.Dp(IMMEDIATE, i as u32, PROC_TYPE_TWO);
    }
}
