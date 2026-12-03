//! Decompiled from `loop_serve.wasm` by `fprime-wasm decompile`.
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
    let mut found = false;
    for _ in 0..5 {
        if CdhCore.cmdDisp.CMD_NO_OP() == CmdResponse::Ok {
            found = true;
            break;
        }
        rsleep(1000);
    }
    if !found {
        message(EventSeverity::WarningHi, "no-op never accepted");
        return;
    }
    while CdhCore.events.EventsDropped().0 > 5 {
        rsleep(100);
    }
    for i in 0..3 {
        let received = serial_in_0.recv_block();
        let (commands_dispatched, _) = CdhCore.cmdDisp.CommandsDispatched();
        serial_out_0.send((i + (received + commands_dispatched) as i32) as u32);
        'b87: {
            'b88: {
                'b89: {
                    match received {
                        0 => {
                            break 'b89;
                        }
                        1 => {
                            break 'b88;
                        }
                        _ => {}
                    }
                    message(EventSeverity::ActivityLo, "unknown request");
                    break 'b87;
                }
                Ref.typeDemo.SEND_SCALARS(ScalarStruct {
                    i8: -1,
                    i16: 2,
                    i32: 3,
                    i64: 4,
                    u8: 5,
                    u16: 6,
                    u32: commands_dispatched,
                    u64: 8,
                    f32: 1.5,
                    f64: 2.5,
                });
                break 'b87;
            }
            Ref.typeDemo.CHOICE_PAIR(ChoicePair {
                firstChoice: ONE,
                secondChoice: RED,
            });
        }
    }
}
