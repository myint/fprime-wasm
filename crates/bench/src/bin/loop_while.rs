//! A loop on telemetry, with no bound: as long as the channel says so.
#![no_std]
#![no_main]

use bench::*;

#[fprime_main]
pub fn main() {
    set_fail_mode(FailMode::Permissive);
    while CdhCore.events.EventsDropped().0 > 5 {
        CdhCore.cmdDisp.CMD_NO_OP();
        rsleep(100);
    }
    message(EventSeverity::ActivityHigh, "events flowing");
}
