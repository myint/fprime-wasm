//! Decompiled from `cmd_struct_with_friends.wasm` by `fprime-wasm decompile`.
//!
//! Names, comments and the original structure are gone: what is here is what the
//! module does, written back in the sequencing DSL.
#![no_std]
#![no_main]

use roundtrip::*;

#[fprime_main]
pub fn main() {
    Ref.typeDemo.CHOICE_PAIR_WITH_FRIENDS(
        1,
        ChoicePair {
            firstChoice: RED,
            secondChoice: BLUE,
        },
        2,
    );
}
