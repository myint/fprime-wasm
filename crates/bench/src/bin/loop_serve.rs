//! The decompiler README's worked example: a retry with a flag, a `while` on telemetry,
//! and a loop serving serial requests through a `match`.
#![no_std]
#![no_main]

use bench::*;

#[fprime_main]
pub fn main() {
    set_fail_mode(FailMode::Permissive);
    let requests = serial_in!(u32, 0);
    let replies = serial_out!(u32, 0);

    // Retry a command, up to five times.
    let mut ok = false;
    for _ in 0..5 {
        if CdhCore.cmdDisp.CMD_NO_OP() == CmdResponse::Ok {
            ok = true;
            break;
        }
        rsleep(1_000);
    }
    if !ok {
        message(EventSeverity::WarningHi, "no-op never accepted");
        return;
    }

    // Wait for the event queue to drain.
    while CdhCore.events.EventsDropped().0 > 5 {
        rsleep(100);
    }

    // Serve requests: echo each one back with the dispatch count added.
    for i in 0..3u32 {
        let request = requests.recv_block();
        let count = CdhCore.cmdDisp.CommandsDispatched().0;
        replies.send(request + count + i);
        match request {
            0 => {
                Ref.typeDemo.SEND_SCALARS(ScalarStruct {
                    i8: -1,
                    i16: 2,
                    i32: 3,
                    i64: 4,
                    u8: 5,
                    u16: 6,
                    u32: count,
                    u64: 8,
                    f32: 1.5,
                    f64: 2.5,
                });
            }
            1 => {
                Ref.typeDemo.CHOICE_PAIR(ChoicePair {
                    firstChoice: ONE,
                    secondChoice: RED,
                });
            }
            _ => message(EventSeverity::ActivityLo, "unknown request"),
        }
    }
}
