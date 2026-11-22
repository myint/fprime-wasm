//! Decompiled from `example.wasm` by `fprime-wasm decompile`.
//!
//! Names, comments and the original structure are gone: what is here is what the
//! module does, written back in the sequencing DSL.
#![no_std]
#![no_main]

use roundtrip::*;

#[fprime_main]
pub fn main() {
    set_fail_mode(FailMode::Permissive);
    CdhCore.cmdDisp.CMD_NO_OP();
    CdhCore.cmdDisp.CMD_NO_OP_STRING("STRINGS");
    CdhCore.events.SET_EVENT_FILTER(ACTIVITY_HI, DISABLED);
    CdhCore.health.HLTH_PING_ENABLE("asd", ENABLED);
    let (events_dropped, _) = CdhCore.events.EventsDropped();
    if events_dropped > 2 {
        CdhCore.cmdDisp.CMD_NO_OP_STRING("DROPPED 2");
    }
    Ref.dpDemo.Dp(IMMEDIATE, 0, PROC_TYPE_NONE);
    Ref.wasmSeq.LOAD("helloworld");
    Ref.dpDemo.Dp(ASYNC, 2, PROC_TYPE_ONE);
    Ref.dpDemo.Dp(IMMEDIATE, 0, PROC_TYPE_NONE);
    Ref.dpDemo.SelectColor(BLUE);
    Ref.dpDemo.Dp(IMMEDIATE, 2, PROC_TYPE_TWO);
    Ref.typeDemo.GLUTTON_OF_CHOICE(ChoiceSlurry {
        tooManyChoices: [[BLUE, RED], [TWO, TWO]],
        separateChoice: ONE,
        choicePair: ChoicePair {
            firstChoice: RED,
            secondChoice: BLUE,
        },
        choiceAsMemberArray: [2, 3],
    });
    Ref.dpDemo.Dp(IMMEDIATE, 0, PROC_TYPE_NONE);
    Ref.wasmSeq.LOAD("helloworld");
    Ref.dpDemo.Dp(IMMEDIATE, 0, PROC_TYPE_NONE);
    Ref.wasmSeq.LOAD("helloworld");
    Ref.dpDemo.Dp(IMMEDIATE, 0, PROC_TYPE_NONE);
    Ref.wasmSeq.LOAD("helloworld");
    Ref.dpDemo.Dp(IMMEDIATE, 0, PROC_TYPE_NONE);
    Ref.dpDemo.SelectColor(GREEN);
}
