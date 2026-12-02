//! Counted loops over ranges: up, down and stepped, the counter used in commands.
#![no_std]
#![no_main]

use bench::*;

#[fprime_main]
pub fn main() {
    for i in 0..3 {
        Ref.dpDemo.Dp(IMMEDIATE, i, PROC_TYPE_NONE);
        if i == 1 {
            Ref.dpDemo.SelectColor(BLUE);
        }
    }
    for i in (0..4).rev() {
        Ref.dpDemo.Dp(ASYNC, i, PROC_TYPE_ONE);
    }
    for i in (0..10).step_by(3) {
        Ref.dpDemo.Dp(IMMEDIATE, i, PROC_TYPE_TWO);
    }
}
