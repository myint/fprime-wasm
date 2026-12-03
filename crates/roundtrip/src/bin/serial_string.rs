//! Decompiled from `serial_string.wasm` by `fprime-wasm decompile`.
//!
//! Names, comments and the original structure are gone: what is here is what the
//! module does, written back in the sequencing DSL.
//!
//! Not everything could be lifted:
//! - a "serial_send" host call could not be lifted and is called directly
#![no_std]
#![no_main]

use roundtrip::*;

#[fprime_main]
pub fn main() {
    let mut v0: i32;
    let mut v1: i32;
    let mut v2: i32;
    let v3: i32;
    let v4: i32;
    let v5: i32;
    let v6: i32;
    let v7: i32;
    let v8: i32;
    let mut v9: i32;
    let mut v10: i32;
    let mut v11: i32;
    let v12: i32;
    let v13: i32;
    let mut v14: i32;
    let mut v15: i32;
    let mut v16: i32;
    let mut v17: i32;
    let mut v18: i32;
    let v19: i32;
    let v20: i32;
    let v21: i32;
    let v22: i32;
    let v23: i32;
    let v24: i32;
    let mut v25: i32;
    let mut v26: i32;
    let mut v27: i32;
    let v28: i32;
    let v29: i32;
    let mut v30: i32;
    let mut v31: i32;
    let mut __frame0_bytes = __Frame([0u8; 192]);
    let __frame0 = &mut __frame0_bytes.0;
    let serial_in_0 = serial_in!(String<40>, 0);
    unsafe { __store::<u32>(__frame0.as_mut_ptr() as usize + 16, 0) };
    unsafe { __store::<u32>(__frame0.as_mut_ptr() as usize + 20, 0) };
    unsafe { __store::<u32>(__frame0.as_mut_ptr() as usize + 24, 0) };
    unsafe { __store::<u32>(__frame0.as_mut_ptr() as usize + 28, 0) };
    unsafe { __store::<u32>(__frame0.as_mut_ptr() as usize + 32, 0) };
    unsafe { __store::<u32>(__frame0.as_mut_ptr() as usize + 36, 0) };
    unsafe { __store::<u32>(__frame0.as_mut_ptr() as usize + 40, 0) };
    unsafe { __store::<u32>(__frame0.as_mut_ptr() as usize + 44, 0) };
    unsafe { __store::<u32>(__frame0.as_mut_ptr() as usize + 48, 0) };
    unsafe { __store::<u32>(__frame0.as_mut_ptr() as usize + 52, 0) };
    unsafe { __store::<u32>(__frame0.as_mut_ptr() as usize + 56, 0) };
    unsafe { __store::<u8>(__frame0.as_mut_ptr() as usize + 60, 0) };
    unsafe { __store::<u8>(__frame0.as_mut_ptr() as usize + 61, 0) };
    unsafe { __store::<u32>(__frame0.as_mut_ptr() as usize + 64, 0) };
    unsafe { __store::<u32>(__frame0.as_mut_ptr() as usize + 68, 0) };
    unsafe { __store::<u32>(__frame0.as_mut_ptr() as usize + 72, 0) };
    unsafe { __store::<u32>(__frame0.as_mut_ptr() as usize + 76, 0) };
    unsafe { __store::<u32>(__frame0.as_mut_ptr() as usize + 80, 0) };
    unsafe { __store::<u32>(__frame0.as_mut_ptr() as usize + 84, 0) };
    unsafe { __store::<u32>(__frame0.as_mut_ptr() as usize + 88, 0) };
    unsafe { __store::<u32>(__frame0.as_mut_ptr() as usize + 92, 0) };
    unsafe { __store::<u32>(__frame0.as_mut_ptr() as usize + 96, 0) };
    unsafe { __store::<u32>(__frame0.as_mut_ptr() as usize + 100, 0) };
    unsafe { __store::<u32>(__frame0.as_mut_ptr() as usize + 104, 0) };
    unsafe { __store::<u8>(__frame0.as_mut_ptr() as usize + 108, 0) };
    unsafe { __store::<u8>(__frame0.as_mut_ptr() as usize + 109, 0) };
    unsafe { __store::<u32>(__frame0.as_mut_ptr() as usize + 152, 0) };
    let received = serial_in_0.recv_block();
    if (received.len() as u16) >= 16 {
        unsafe { __store::<u32>(__frame0.as_mut_ptr() as usize + 12, 0) };
        unsafe {
            __store::<u16>(
                __frame0.as_mut_ptr() as usize + 14,
                (__wire::<_, 42>(&received, 2, 2, false) as i32) as u16,
            )
        };
        if ((__frame0.as_mut_ptr() as i32
            + 112
            + (received.len() as u16 as u32 & 4_294_967_292) as i32) as u32)
            > (__frame0.as_mut_ptr() as i32 + 116) as u32
        {
            let mut t0;
            v0 = __frame0.as_mut_ptr() as i32 + 20;
            v1 = __frame0.as_mut_ptr() as i32 + 112;
            v2 = (__wire::<_, 42>(&received, 2, 1, false) as i32) << 16
                | (__wire::<_, 42>(&received, 3, 1, false) as i32) << 24;
            loop {
                t0 = unsafe { __load::<u32>(__at(((v0 + 4) as u32) as usize)) } as i32;
                unsafe {
                    __store::<u32>(
                        __at((v1 as u32) as usize),
                        v2 as u32 >> 16 | (t0 << 16) as u32,
                    )
                };
                if ((v1 + 8) as u32)
                    >= (__frame0.as_mut_ptr() as i32
                        + 112
                        + (received.len() as u16 as u32 & 4_294_967_292) as i32)
                        as u32
                {
                    break;
                }
                let t1 = v0 + 4;
                let t2 = v1 + 4;
                let t3 = t0;
                v0 = t1;
                v1 = t2;
                v2 = t3;
            }
            v3 = v0 + 4;
            v4 = v1 + 4;
            v5 = t0;
        } else {
            v3 = __frame0.as_mut_ptr() as i32 + 20;
            v4 = __frame0.as_mut_ptr() as i32 + 112;
            v5 = (__wire::<_, 42>(&received, 2, 1, false) as i32) << 16
                | (__wire::<_, 42>(&received, 3, 1, false) as i32) << 24;
        }
        unsafe { __store::<u8>(__frame0.as_mut_ptr() as usize + 8, 0) };
        unsafe { __store::<u8>(__frame0.as_mut_ptr() as usize + 6, 0) };
        let t4 = unsafe { __load::<u8>(__at((v3 as u32) as usize + 4)) } as i32;
        unsafe { __store::<u8>(__frame0.as_mut_ptr() as usize + 8, t4 as u8) };
        let t5 = unsafe { __load::<u8>(__at((v3 as u32) as usize + 5)) } as i32;
        unsafe {
            __store::<u32>(
                __at((v4 as u32) as usize),
                ((t4 & 255) + (t5 << 8) << 16 | (v5 as u32 >> 16) as i32) as u32,
            )
        };
        v6 = __frame0.as_mut_ptr() as i32
            + 112
            + (received.len() as u16 as u32 & 4_294_967_292) as i32;
        v7 = __frame0.as_mut_ptr() as i32
            + 22
            + (received.len() as u16 as u32 & 4_294_967_292) as i32;
        v8 = (received.len() as u16 as u32 & 3) as i32;
    } else {
        v6 = __frame0.as_mut_ptr() as i32 + 112;
        v7 = __frame0.as_mut_ptr() as i32 + 22;
        v8 = received.len() as u16 as i32;
    }
    if (v6 as u32) < (v6 + v8) as u32 {
        if v8 & 7 == 0 {
            v12 = v6;
            v13 = v7;
        } else {
            v9 = v6;
            v10 = v7;
            v11 = v8 & 7;
            loop {
                let t6 = unsafe { __load::<u8>(__at((v10 as u32) as usize)) } as i32;
                unsafe { __store::<u8>(__at((v9 as u32) as usize), t6 as u8) };
                if v11 + -1 == 0 {
                    break;
                }
                let t7 = v9 + 1;
                let t8 = v10 + 1;
                let t9 = v11 + -1;
                v9 = t7;
                v10 = t8;
                v11 = t9;
            }
            v12 = v9 + 1;
            v13 = v10 + 1;
        }
        if ((v8 + -1) as u32) >= 7 {
            v14 = v12;
            v15 = v13;
            loop {
                let t10 = unsafe { __load::<u8>(__at((v15 as u32) as usize)) } as i32;
                unsafe { __store::<u8>(__at((v14 as u32) as usize), t10 as u8) };
                let t11 = unsafe { __load::<u8>(__at((v15 as u32) as usize + 1)) } as i32;
                unsafe { __store::<u8>(__at((v14 as u32) as usize + 1), t11 as u8) };
                let t12 = unsafe { __load::<u8>(__at((v15 as u32) as usize + 2)) } as i32;
                unsafe { __store::<u8>(__at((v14 as u32) as usize + 2), t12 as u8) };
                let t13 = unsafe { __load::<u8>(__at((v15 as u32) as usize + 3)) } as i32;
                unsafe { __store::<u8>(__at((v14 as u32) as usize + 3), t13 as u8) };
                let t14 = unsafe { __load::<u8>(__at((v15 as u32) as usize + 4)) } as i32;
                unsafe { __store::<u8>(__at((v14 as u32) as usize + 4), t14 as u8) };
                let t15 = unsafe { __load::<u8>(__at((v15 as u32) as usize + 5)) } as i32;
                unsafe { __store::<u8>(__at((v14 as u32) as usize + 5), t15 as u8) };
                let t16 = unsafe { __load::<u8>(__at((v15 as u32) as usize + 6)) } as i32;
                unsafe { __store::<u8>(__at((v14 as u32) as usize + 6), t16 as u8) };
                let t17 = unsafe { __load::<u8>(__at((v15 as u32) as usize + 7)) } as i32;
                unsafe { __store::<u8>(__at((v14 as u32) as usize + 7), t17 as u8) };
                if v14 + 8 == v6 + v8 {
                    break;
                }
                let t18 = v14 + 8;
                let t19 = v15 + 8;
                v14 = t18;
                v15 = t19;
            }
        }
    }
    if !received.is_empty() {
        let t20 = unsafe { __load::<u32>(__frame0.as_mut_ptr() as usize + 112) } as i32;
        unsafe { __store::<u32>(__frame0.as_mut_ptr() as usize + 152, t20 as u32) };
        let t21 = unsafe { __load::<u32>(__frame0.as_mut_ptr() as usize + 116) } as i32;
        unsafe { __store::<u32>(__frame0.as_mut_ptr() as usize + 156, t21 as u32) };
        let t22 = unsafe { __load::<u32>(__frame0.as_mut_ptr() as usize + 120) } as i32;
        unsafe { __store::<u32>(__frame0.as_mut_ptr() as usize + 160, t22 as u32) };
        let t23 = unsafe { __load::<u32>(__frame0.as_mut_ptr() as usize + 124) } as i32;
        unsafe { __store::<u32>(__frame0.as_mut_ptr() as usize + 164, t23 as u32) };
        let t24 = unsafe { __load::<u32>(__frame0.as_mut_ptr() as usize + 128) } as i32;
        unsafe { __store::<u32>(__frame0.as_mut_ptr() as usize + 168, t24 as u32) };
        let t25 = unsafe { __load::<u32>(__frame0.as_mut_ptr() as usize + 132) } as i32;
        unsafe { __store::<u32>(__frame0.as_mut_ptr() as usize + 172, t25 as u32) };
        let t26 = unsafe { __load::<u32>(__frame0.as_mut_ptr() as usize + 136) } as i32;
        unsafe { __store::<u32>(__frame0.as_mut_ptr() as usize + 176, t26 as u32) };
        let t27 = unsafe { __load::<u32>(__frame0.as_mut_ptr() as usize + 140) } as i32;
        unsafe { __store::<u32>(__frame0.as_mut_ptr() as usize + 180, t27 as u32) };
        let t28 = unsafe { __load::<u32>(__frame0.as_mut_ptr() as usize + 144) } as i32;
        unsafe { __store::<u32>(__frame0.as_mut_ptr() as usize + 184, t28 as u32) };
        let t29 = unsafe { __load::<u32>(__frame0.as_mut_ptr() as usize + 148) } as i32;
        unsafe { __store::<u32>(__frame0.as_mut_ptr() as usize + 188, t29 as u32) };
        unsafe {
            __store::<u16>(
                __frame0.as_mut_ptr() as usize + 68,
                (received.len() as u16).swap_bytes(),
            )
        };
        if (received.len() as u16) >= 16 {
            unsafe { __store::<u8>(__frame0.as_mut_ptr() as usize + 70, t20 as u8) };
            unsafe { __store::<u8>(__frame0.as_mut_ptr() as usize + 71, (t20 as u32 >> 8) as u8) };
            unsafe { __store::<u32>(__frame0.as_mut_ptr() as usize + 12, 0) };
            unsafe {
                __store::<u16>(
                    __frame0.as_mut_ptr() as usize + 14,
                    (t20 as u32 >> 16 & 255 | (t20 as u32 >> 24 & 255) << 8) as u16,
                )
            };
            if ((__frame0.as_mut_ptr() as i32
                + 72
                + (received.len() as u16 as u32 + 4_294_967_294 & 4_294_967_292) as i32)
                as u32)
                > (__frame0.as_mut_ptr() as i32 + 76) as u32
            {
                let mut t30;
                v16 = __frame0.as_mut_ptr() as i32 + 152;
                v17 = __frame0.as_mut_ptr() as i32 + 72;
                v18 = ((t20 as u32 >> 16 & 255) << 16 | (t20 as u32 >> 24 & 255) << 24) as i32;
                loop {
                    t30 = unsafe { __load::<u32>(__at(((v16 + 4) as u32) as usize)) } as i32;
                    unsafe {
                        __store::<u32>(
                            __at((v17 as u32) as usize),
                            v18 as u32 >> 16 | (t30 << 16) as u32,
                        )
                    };
                    if ((v17 + 8) as u32)
                        >= (__frame0.as_mut_ptr() as i32
                            + 72
                            + (received.len() as u16 as u32 + 4_294_967_294 & 4_294_967_292) as i32)
                            as u32
                    {
                        break;
                    }
                    let t31 = v16 + 4;
                    let t32 = v17 + 4;
                    let t33 = t30;
                    v16 = t31;
                    v17 = t32;
                    v18 = t33;
                }
                v19 = v16 + 4;
                v20 = v17 + 4;
                v21 = t30;
            } else {
                v19 = __frame0.as_mut_ptr() as i32 + 152;
                v20 = __frame0.as_mut_ptr() as i32 + 72;
                v21 = ((t20 as u32 >> 16 & 255) << 16 | (t20 as u32 >> 24 & 255) << 24) as i32;
            }
            unsafe { __store::<u8>(__frame0.as_mut_ptr() as usize + 8, 0) };
            unsafe { __store::<u8>(__frame0.as_mut_ptr() as usize + 6, 0) };
            let t34 = unsafe { __load::<u8>(__at((v19 as u32) as usize + 4)) } as i32;
            unsafe { __store::<u8>(__frame0.as_mut_ptr() as usize + 8, t34 as u8) };
            let t35 = unsafe { __load::<u8>(__at((v19 as u32) as usize + 5)) } as i32;
            unsafe {
                __store::<u32>(
                    __at((v20 as u32) as usize),
                    ((t34 & 255) + (t35 << 8) << 16 | (v21 as u32 >> 16) as i32) as u32,
                )
            };
            v22 = __frame0.as_mut_ptr() as i32
                + 72
                + (received.len() as u16 as u32 + 4_294_967_294 & 4_294_967_292) as i32;
            v23 = __frame0.as_mut_ptr() as i32
                + 154
                + (received.len() as u16 as u32 + 4_294_967_294 & 4_294_967_292) as i32;
            v24 = (received.len() as u16 as u32 + 4_294_967_294 & 3) as i32;
        } else {
            v22 = __frame0.as_mut_ptr() as i32 + 70;
            v23 = __frame0.as_mut_ptr() as i32 + 152;
            v24 = received.len() as u16 as i32;
        }
        if (v22 as u32) < (v22 + v24) as u32 {
            if v24 & 7 == 0 {
                v28 = v22;
                v29 = v23;
            } else {
                v25 = v22;
                v26 = v23;
                v27 = v24 & 7;
                loop {
                    let t36 = unsafe { __load::<u8>(__at((v26 as u32) as usize)) } as i32;
                    unsafe { __store::<u8>(__at((v25 as u32) as usize), t36 as u8) };
                    if v27 + -1 == 0 {
                        break;
                    }
                    let t37 = v25 + 1;
                    let t38 = v26 + 1;
                    let t39 = v27 + -1;
                    v25 = t37;
                    v26 = t38;
                    v27 = t39;
                }
                v28 = v25 + 1;
                v29 = v26 + 1;
            }
            if ((v24 + -1) as u32) >= 7 {
                v30 = v28;
                v31 = v29;
                loop {
                    let t40 = unsafe { __load::<u8>(__at((v31 as u32) as usize)) } as i32;
                    unsafe { __store::<u8>(__at((v30 as u32) as usize), t40 as u8) };
                    let t41 = unsafe { __load::<u8>(__at((v31 as u32) as usize + 1)) } as i32;
                    unsafe { __store::<u8>(__at((v30 as u32) as usize + 1), t41 as u8) };
                    let t42 = unsafe { __load::<u8>(__at((v31 as u32) as usize + 2)) } as i32;
                    unsafe { __store::<u8>(__at((v30 as u32) as usize + 2), t42 as u8) };
                    let t43 = unsafe { __load::<u8>(__at((v31 as u32) as usize + 3)) } as i32;
                    unsafe { __store::<u8>(__at((v30 as u32) as usize + 3), t43 as u8) };
                    let t44 = unsafe { __load::<u8>(__at((v31 as u32) as usize + 4)) } as i32;
                    unsafe { __store::<u8>(__at((v30 as u32) as usize + 4), t44 as u8) };
                    let t45 = unsafe { __load::<u8>(__at((v31 as u32) as usize + 5)) } as i32;
                    unsafe { __store::<u8>(__at((v30 as u32) as usize + 5), t45 as u8) };
                    let t46 = unsafe { __load::<u8>(__at((v31 as u32) as usize + 6)) } as i32;
                    unsafe { __store::<u8>(__at((v30 as u32) as usize + 6), t46 as u8) };
                    let t47 = unsafe { __load::<u8>(__at((v31 as u32) as usize + 7)) } as i32;
                    unsafe { __store::<u8>(__at((v30 as u32) as usize + 7), t47 as u8) };
                    if v30 + 8 == v22 + v24 {
                        break;
                    }
                    let t48 = v30 + 8;
                    let t49 = v31 + 8;
                    v30 = t48;
                    v31 = t49;
                }
            }
        }
        unsafe {
            serial_send(
                0,
                __at(((__frame0.as_mut_ptr() as i32 + 68) as u32) as usize) as i32,
                (received.len() as u16 as u32 + 2) as i32,
            )
        };
    }
}

#[link(wasm_import_module = "fprime_v1")]
unsafe extern "C" {
    fn serial_send(a0: i32, a1: i32, a2: i32);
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

/// Where the original's address `a` is here. Its data, and the memory past it, are
/// in `__MEMORY`; below the top of its stack are this module's own stack frames.
fn __at(a: usize) -> usize {
    if a >= 512 && a < 512 {
        (&raw mut __MEMORY) as usize + a
    } else {
        a
    }
}

/// A stack frame kept as its bytes, aligned as the original's stack pointer was:
/// the code that reads it may depend on that.
#[repr(C, align(16))]
struct __Frame<const N: usize>([u8; N]);

/// `len` bytes at `offset` of `value`'s wire form, as an integer.
fn __wire<T: Serializable, const N: usize>(
    value: &T,
    offset: usize,
    len: usize,
    big_endian: bool,
) -> u64 {
    let mut bytes = [0u8; N];
    value.serialize_to(&mut bytes, &mut 0);
    let mut out = 0u64;
    for i in 0..len {
        let byte = bytes[offset + if big_endian { i } else { len - 1 - i }];
        out = (out << 8) | u64::from(byte);
    }
    out
}
