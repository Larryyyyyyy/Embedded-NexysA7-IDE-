//!Stdin & Stdout
use super::File;
use crate::console::getchar;
use crate::mm::UserBuffer;
use crate::task::suspend_current_and_run_next;

/// stdin file for getting chars from console
pub struct Stdin;

/// stdout file for putting chars to console
pub struct Stdout;

impl File for Stdin {
    fn readable(&self) -> bool {
        true
    }
    fn writable(&self) -> bool {
        false
    }
    fn read(&self, user_buf: UserBuffer) -> usize {
        let max_len = user_buf.len();
        if max_len == 0 {
            return 0;
        }
        // Block until at least one valid byte arrives from console input.
        let mut first: usize;
        loop {
            first = getchar();
            if first == 0 || first > 255 {
                suspend_current_and_run_next();
                continue;
            }
            break;
        }
        let mut iter = user_buf.into_iter();
        let mut count = 0usize;
        if let Some(slot) = iter.next() {
            unsafe {
                slot.write_volatile(first as u8);
            }
            count += 1;
        }
        // Drain any additional buffered characters without blocking further.
        while count < max_len {
            let next = getchar();
            if next == 0 || next > 255 {
                break;
            }
            if let Some(slot) = iter.next() {
                unsafe {
                    slot.write_volatile(next as u8);
                }
                count += 1;
            } else {
                break;
            }
        }
        count
    }
    fn write(&self, _user_buf: UserBuffer) -> usize {
        panic!("Cannot write to stdin!");
    }
    fn write_any(&self, _user_buf: &[u8]) -> usize { 
        panic!("Cannot write to stdin!");
     }
    fn as_any(&self) -> &dyn core::any::Any {
        self
    }
}

impl File for Stdout {
    fn readable(&self) -> bool {
        false
    }
    fn writable(&self) -> bool {
        true
    }
    fn read(&self, _user_buf: UserBuffer) -> usize {
        panic!("Cannot read from stdout!");
    }
    fn write(&self, user_buf: UserBuffer) -> usize {
        for buffer in user_buf.buffers.iter() {
            print!("{}", core::str::from_utf8(buffer).unwrap_or("\u{FFFD}"));
        }
        user_buf.len()
    }
    fn write_any(&self, buf: &[u8]) -> usize { buf.len() }
    fn as_any(&self) -> &dyn core::any::Any {
        self
    }
}
