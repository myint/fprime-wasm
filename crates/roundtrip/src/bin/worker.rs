//! Decompiled from `worker.wasm` by `fprime-wasm decompile`.
//!
//! Names, comments and the original structure are gone: what is here is what the
//! module does, written back in the sequencing DSL.
#![no_std]
#![no_main]

use roundtrip::*;

#[fprime_main]
pub fn main() {
    set_fail_mode(FailMode::Permissive);
    let serial_in_0 = serial_in!(u32, 0);
    let serial_out_0 = serial_out!(u32, 0);
    loop {
        let received = serial_in_0.recv_block();
        let time = now();
        let response = CdhCore.cmdDisp.CMD_NO_OP();
        let (events_dropped, _) = CdhCore.events.EventsDropped();
        let instruction_fuel = Ref.wasmSeq.INSTRUCTION_FUEL();
        if response == CmdResponse::Ok {
            message(EventSeverity::ActivityHigh, "handled a request");
        } else {
            message(EventSeverity::WarningHi, "the dispatcher refused a no-op");
        }
        rsleep(1_000_000);
        let time_1 = now();
        serial_out_0.send(
            time_1.seconds + (instruction_fuel as u32 + (received + events_dropped as u32))
                - time.seconds,
        );
    }
}
