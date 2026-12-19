//! LoongArch QEMU virt UART (16550).

use crate::config::UART_BASE;

/// Write one byte to the serial console.
pub fn base_putchar(c: u8) {
    let ptr = UART_BASE as *mut u8;
    loop {
        unsafe {
            if ptr.add(5).read_volatile() & (1 << 5) != 0 {
                break;
            }
        }
    }
    unsafe {
        ptr.add(0).write_volatile(c);
    }
}

#[allow(unused)]
/// Read one byte from the serial console if available.
pub fn base_getchar() -> Option<u8> {
    let ptr = UART_BASE as *mut u8;
    unsafe {
        if ptr.add(5).read_volatile() & 1 == 0 {
            None
        } else {
            Some(ptr.add(0).read_volatile())
        }
    }
}
