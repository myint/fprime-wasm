//! Decompiled from `poller.wasm` by `fprime-wasm decompile`.
//!
//! Names, comments and the original structure are gone: what is here is what the
//! module does, written back in the sequencing DSL.
#![no_std]
#![no_main]

use roundtrip::*;

#[fprime_main]
pub fn main() {
    set_fail_mode(FailMode::Permissive);
    let serial_in_1 = serial_in!(u32, 1);
    let serial_out_1 = serial_out!(u32, 1);
    loop {
        let received = serial_in_1.recv_poll();
        if received.is_some() {
            CdhCore.cmdDisp.CMD_NO_OP();
            serial_out_1.send(received.unwrap());
        } else {
            rsleep(100_000);
        }
    }
}
