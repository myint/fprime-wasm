//! Decompiled from `serial_struct.wasm` by `fprime-wasm decompile`.
//!
//! Names, comments and the original structure are gone: what is here is what the
//! module does, written back in the sequencing DSL.
#![no_std]
#![no_main]

use roundtrip::*;

#[fprime_main]
pub fn main() {
    let serial_in_0 = serial_in!([u8; 42], 0);
    let serial_out_0 = serial_out!([u8; 42], 0);
    let received = serial_in_0.recv_block();
    serial_out_0.send([
        received[0],
        received[1],
        received[2],
        received[3],
        received[4],
        received[5],
        received[6],
        received[7],
        received[8],
        received[9],
        received[10],
        received[11],
        received[12],
        received[13],
        received[14],
        received[15],
        received[16],
        received[17],
        (u32::from_be_bytes([received[18], received[19], received[20], received[21]]) + 1 >> 24
            & 255) as u8,
        (u32::from_be_bytes([received[18], received[19], received[20], received[21]]) + 1 >> 16
            & 255) as u8,
        (u32::from_be_bytes([received[18], received[19], received[20], received[21]]) + 1 >> 8
            & 255) as u8,
        (u32::from_be_bytes([received[18], received[19], received[20], received[21]]) + 1 & 255)
            as u8,
        received[22],
        received[23],
        received[24],
        received[25],
        received[26],
        received[27],
        received[28],
        received[29],
        received[30],
        received[31],
        received[32],
        received[33],
        received[34],
        received[35],
        received[36],
        received[37],
        received[38],
        received[39],
        received[40],
        received[41],
    ]);
}
