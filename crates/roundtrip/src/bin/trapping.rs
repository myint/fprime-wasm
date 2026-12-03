//! Decompiled from `trapping.wasm` by `fprime-wasm decompile`.
//!
//! Names, comments and the original structure are gone: what is here is what the
//! module does, written back in the sequencing DSL.
#![no_std]
#![no_main]

use roundtrip::*;

#[fprime_main]
pub fn main() {
    unsafe { __store::<u8>(2147483632, 1) };
}

/// Linear memory the decompiler could not follow, read and written as is.
unsafe fn __load<T>(address: usize) -> T {
    unsafe { core::ptr::read_unaligned(address as *const T) }
}

unsafe fn __store<T>(address: usize, value: T) {
    unsafe { core::ptr::write_unaligned(address as *mut T, value) }
}

/// As much memory as the original had: the addresses read and written as is are
/// its, and may lie past the end of what this module needs for itself.
#[used]
static mut __MEMORY: [u8; 512] = [0; 512];
