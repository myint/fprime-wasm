//! Decompiled from `serial_ports_x4.wasm` by `fprime-wasm decompile`.
//!
//! Names, comments and the original structure are gone: what is here is what the
//! module does, written back in the sequencing DSL.
#![no_std]
#![no_main]

use roundtrip::*;

#[fprime_main]
pub fn main() {
    let serial_in_0 = serial_in!(u32, 0);
    let serial_in_1 = serial_in!(u32, 1);
    let serial_in_2 = serial_in!(u32, 2);
    let serial_in_3 = serial_in!(u32, 3);
    let received = serial_in_0.recv_block();
    let received_1 = serial_in_1.recv_block();
    let received_2 = serial_in_2.recv_block();
    let received_3 = serial_in_3.recv_block();
    if received + received_1 + received_2 + received_3 >= 3 {
        CdhCore.cmdDisp.CMD_NO_OP();
    }
}
