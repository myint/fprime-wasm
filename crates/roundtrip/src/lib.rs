//! Dictionary for the decompiled sequences: the same `Ref` deployment the originals use.
#![no_std]
#![allow(nonstandard_style)]
#![allow(dead_code)]
#![allow(unused_imports)]

include!(concat!(env!("OUT_DIR"), "/dictionary.rs"));
pub use Defs::*;
pub use fprime_core::*;
