//! Console output for QEMU virt (SBI on RISC-V, UART on LoongArch).

#[cfg(target_arch = "loongarch64")]
#[path = "la_console.rs"]
mod la_console;

use alloc::string::String;
use core::fmt::{self, Write};
use crate::sync::SpinLock;

struct Stdout;

static CONSOLE_OUTPUT_LOCK: SpinLock<()> = SpinLock::new(());

#[cfg(target_arch = "riscv64")]
#[inline]
pub fn putchar(c: u8) {
    crate::sbi::console_putchar(c as usize);
}

#[cfg(target_arch = "loongarch64")]
#[inline]
pub fn putchar(c: u8) {
    #[cfg(board = "2k1000")]
    {
        if c == b'\n' {
            la_console::base_putchar(b'\r');
        }
    }
    la_console::base_putchar(c);
}

/// Read a character from the console. Returns 0 if none is available.
pub fn getchar() -> usize {
    cfg_getchar()
}

#[cfg(target_arch = "riscv64")]
#[inline]
fn cfg_getchar() -> usize {
    crate::sbi::console_getchar()
}

#[cfg(target_arch = "loongarch64")]
#[inline]
fn cfg_getchar() -> usize {
    la_console::base_getchar().map(|c| c as usize).unwrap_or(0)
}

impl Write for Stdout {
    /// write str to console
    fn write_str(&mut self, s: &str) -> fmt::Result {
        for c in s.chars() {
            putchar(c as u8);
        }
        Ok(())
    }
}

/// print to the host console using the format string and arguments.
pub fn print(args: fmt::Arguments) {
    let mut line = String::new();
    fmt::write(&mut line, args).unwrap();
    let _guard = CONSOLE_OUTPUT_LOCK.lock();
    Stdout.write_str(&line).unwrap();
}

/// Print! macro to the host console using the format string and arguments.
#[macro_export]
macro_rules! print {
    ($fmt: literal $(, $($arg: tt)+)?) => {
        $crate::console::print(format_args!($fmt $(, $($arg)+)?))
    }
}

/// Println! macro to the host console using the format string and arguments.
#[macro_export]
macro_rules! println {
    ($fmt: literal $(, $($arg: tt)+)?) => {
        $crate::console::print(format_args!(concat!($fmt, "\n") $(, $($arg)+)?))
    }
}
