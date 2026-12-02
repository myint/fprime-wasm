//! Decompiled from `loop_retry.wasm` by `fprime-wasm decompile`.
//!
//! Names, comments and the original structure are gone: what is here is what the
//! module does, written back in the sequencing DSL.
#![no_std]
#![no_main]

use roundtrip::*;

#[fprime_main]
pub fn main() {
    set_fail_mode(FailMode::Permissive);
    'b3: {
        for _ in 0..5 {
            let response = CdhCore.cmdDisp.CMD_NO_OP();
            if response == CmdResponse::Ok {
                for _ in 0..10 {
                    let (events_dropped, _) = CdhCore.events.EventsDropped();
                    if events_dropped < 6 {
                        break 'b3;
                    }
                    CdhCore.cmdDisp.CMD_NO_OP_STRING("WAIT");
                }
                message(EventSeverity::WarningLow, "timed out");
                return;
            }
            rsleep(1000);
        }
        message(EventSeverity::WarningHi, "no-op never accepted");
    }
}
