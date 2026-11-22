//! Decompiled from `cmd_struct_nested.wasm` by `fprime-wasm decompile`.
//!
//! Names, comments and the original structure are gone: what is here is what the
//! module does, written back in the sequencing DSL.
#![no_std]
#![no_main]

use roundtrip::*;

#[fprime_main]
pub fn main() {
    Ref.typeDemo.GLUTTON_OF_CHOICE(ChoiceSlurry {
        tooManyChoices: [[BLUE, RED], [TWO, TWO]],
        separateChoice: ONE,
        choicePair: ChoicePair {
            firstChoice: RED,
            secondChoice: BLUE,
        },
        choiceAsMemberArray: [2, 3],
    });
}
