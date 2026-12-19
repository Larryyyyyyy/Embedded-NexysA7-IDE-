#![no_std]
#![no_main]

extern crate user_lib;

use user_lib::yield_;

#[no_mangle]
pub fn main() {
    loop {
        yield_();
    }
}