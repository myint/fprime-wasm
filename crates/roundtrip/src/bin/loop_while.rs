//! Decompiled from `loop_while.wasm` by `fprime-wasm decompile`.
//!
//! Names, comments and the original structure are gone: what is here is what the
//! module does, written back in the sequencing DSL.
#![no_std]
#![no_main]

use roundtrip::*;

#[fprime_main]
pub fn main() {
    set_fail_mode(FailMode::Permissive);
    loop {
        let (events_dropped, _) = CdhCore.events.EventsDropped();
        if events_dropped <= 5 {
            break;
        }
        CdhCore.cmdDisp.CMD_NO_OP();
        rsleep(100);
    }
    message(EventSeverity::ActivityHigh, "events flowing");
}
