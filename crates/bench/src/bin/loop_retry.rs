//! Counted loops that leave early: a command retried until it succeeds, and a wait on
//! telemetry with a bound.
#![no_std]
#![no_main]

use bench::*;

#[fprime_main]
pub fn main() {
    set_fail_mode(FailMode::Permissive);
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
    let mut n = 0;
    while n < 10 && CdhCore.events.EventsDropped().0 > 5 {
        CdhCore.cmdDisp.CMD_NO_OP_STRING("WAIT");
        n += 1;
    }
    if n == 10 {
        message(EventSeverity::WarningLow, "timed out");
    }
}
