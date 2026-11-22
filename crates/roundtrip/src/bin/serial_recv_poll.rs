//! Decompiled from `serial_recv_poll.wasm` by `fprime-wasm decompile`.
//!
//! Names, comments and the original structure are gone: what is here is what the
//! module does, written back in the sequencing DSL.
#![no_std]
#![no_main]

use roundtrip::*;

#[fprime_main]
pub fn main() {
    let serial_in_0 = serial_in!(u32, 0);
    let received = serial_in_0.recv_poll();
    if received.is_some() && received.unwrap() > 2 {
        CdhCore.cmdDisp.CMD_NO_OP();
    } else {
        rsleep(100_000);
    }
}
