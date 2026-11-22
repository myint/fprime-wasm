//! Decompiled from `fallback_string.wasm` by `fprime-wasm decompile`.
//!
//! Names, comments and the original structure are gone: what is here is what the
//! module does, written back in the sequencing DSL.
#![no_std]
#![no_main]

use roundtrip::*;

#[fprime_main]
pub fn main() {
    let (events_dropped, _) = CdhCore.events.EventsDropped();
    CdhCore
        .cmdDisp
        .CMD_NO_OP_STRING(if events_dropped == 0 { "idle" } else { "busy" });
}
