//! SBI call wrappers

#![allow(unused)]

use core::arch::asm;

/// set timer sbi call id
const SBI_SET_TIMER: usize = 0;
/// console putchar sbi call id
const SBI_CONSOLE_PUTCHAR: usize = 1;
/// console getchar sbi call id
const SBI_CONSOLE_GETCHAR: usize = 2;
/// shutdown sbi call id
const SBI_SHUTDOWN: usize = 8;
/// SBI hart state management extension id
const SBI_EXT_HSM: usize = 0x48534D;
/// SBI inter-processor interrupt extension id
const SBI_EXT_IPI: usize = 0x735049;
/// SBI remote fence extension id
const SBI_EXT_RFENCE: usize = 0x52464E43;
/// SBI hart start function id
const SBI_HSM_HART_START: usize = 0;
/// SBI hart get status function id
const SBI_HSM_HART_GET_STATUS: usize = 2;
/// Send an inter-processor interrupt function id
const SBI_IPI_SEND_IPI: usize = 0;
/// Remote SFENCE.VMA function id
const SBI_RFENCE_REMOTE_SFENCE_VMA: usize = 1;

/// SBI return value for v0.2+ extension calls.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Sbiret {
    /// SBI error code in `a0`
    pub error: isize,
    /// SBI return value in `a1`
    pub value: usize,
}

/// SBI HSM hart status values.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HartState {
    /// Hart is started and running.
    Started,
    /// Hart is stopped and may be started.
    Stopped,
    /// Hart is in a start pending transition.
    StartPending,
    /// Hart is in a stop pending transition.
    StopPending,
    /// Hart is suspended.
    Suspended,
    /// Hart is in a suspend pending transition.
    SuspendPending,
    /// Unknown implementation-defined state.
    Unknown(usize),
}

impl HartState {
    fn from_raw(value: usize) -> Self {
        match value {
            0 => Self::Started,
            1 => Self::Stopped,
            2 => Self::StartPending,
            3 => Self::StopPending,
            4 => Self::Suspended,
            5 => Self::SuspendPending,
            other => Self::Unknown(other),
        }
    }
}

/// general sbi call
#[inline(always)]
fn sbi_call(which: usize, arg0: usize, arg1: usize, arg2: usize) -> usize {
    let mut ret;
    unsafe {
        asm!(
            "ecall",     // sbi call
            inlateout("x10") arg0 => ret, // sbi call arg0 and return value
            in("x11") arg1, // sbi call arg1
            in("x12") arg2, // sbi call arg2
            in("x16") 0, // for sbi call id args need 2 reg (x16, x17)
            in("x17") which,// sbi call id
        );
    }
    ret
}

/// General SBI v0.2+ extension call.
#[inline(always)]
fn sbi_call_ext(
    extension_id: usize,
    function_id: usize,
    arg0: usize,
    arg1: usize,
    arg2: usize,
) -> Sbiret {
    let error: isize;
    let value: usize;
    unsafe {
        asm!(
            "ecall",
            inlateout("x10") arg0 => error,
            inlateout("x11") arg1 => value,
            in("x12") arg2,
            in("x13") 0,
            in("x14") 0,
            in("x15") 0,
            in("x16") function_id,
            in("x17") extension_id,
        );
    }
    Sbiret { error, value }
}

/// General SBI v0.2+ extension call with four arguments.
#[inline(always)]
fn sbi_call_ext4(
    extension_id: usize,
    function_id: usize,
    arg0: usize,
    arg1: usize,
    arg2: usize,
    arg3: usize,
) -> Sbiret {
    let error: isize;
    let value: usize;
    unsafe {
        asm!(
            "ecall",
            inlateout("x10") arg0 => error,
            inlateout("x11") arg1 => value,
            in("x12") arg2,
            in("x13") arg3,
            in("x14") 0,
            in("x15") 0,
            in("x16") function_id,
            in("x17") extension_id,
        );
    }
    Sbiret { error, value }
}

/// use sbi call to set timer
pub fn set_timer(timer: usize) {
    sbi_call(SBI_SET_TIMER, timer, 0, 0);
}

/// use sbi call to putchar in console (qemu uart handler)
pub fn console_putchar(c: usize) {
    sbi_call(SBI_CONSOLE_PUTCHAR, c, 0, 0);
}

/// use sbi call to getchar from console (qemu uart handler)
pub fn console_getchar() -> usize {
    sbi_call(SBI_CONSOLE_GETCHAR, 0, 0, 0)
}

/// use sbi call to shutdown the kernel
pub fn shutdown() -> ! {
    sbi_call(SBI_SHUTDOWN, 0, 0, 0);
    panic!("It should shutdown!");
}

/// Start a secondary hart via the SBI HSM extension.
///
/// `hart_id` is the target hart, `start_addr` is the supervisor-mode entry
/// point, and `opaque` is passed to the target hart in `a1`.
pub fn hart_start(hart_id: usize, start_addr: usize, opaque: usize) -> Result<(), isize> {
    let ret = sbi_call_ext(
        SBI_EXT_HSM,
        SBI_HSM_HART_START,
        hart_id,
        start_addr,
        opaque,
    );
    if ret.error == 0 {
        Ok(())
    } else {
        Err(ret.error)
    }
}

/// Get the current HSM state of a hart.
pub fn hart_get_status(hart_id: usize) -> Result<HartState, isize> {
    let ret = sbi_call_ext(SBI_EXT_HSM, SBI_HSM_HART_GET_STATUS, hart_id, 0, 0);
    if ret.error == 0 {
        Ok(HartState::from_raw(ret.value))
    } else {
        Err(ret.error)
    }
}

/// Send a supervisor software interrupt to harts in `hart_mask`.
pub fn send_ipi(hart_mask: usize) -> Result<(), isize> {
    let ret = sbi_call_ext(SBI_EXT_IPI, SBI_IPI_SEND_IPI, hart_mask, 0, 0);
    if ret.error == 0 { Ok(()) } else { Err(ret.error) }
}

/// Clear the current hart's pending supervisor software interrupt.
pub fn clear_ipi() {
    unsafe {
        asm!("csrc sip, {mask}", mask = in(reg) 1usize << 1, options(nomem, nostack));
    }
}

/// Execute SFENCE.VMA for an address range on remote harts.
pub fn remote_sfence_vma(
    hart_mask: usize,
    start_addr: usize,
    size: usize,
) -> Result<(), isize> {
    if hart_mask == 0 {
        return Ok(());
    }
    let ret = sbi_call_ext4(
        SBI_EXT_RFENCE,
        SBI_RFENCE_REMOTE_SFENCE_VMA,
        hart_mask,
        0,
        start_addr,
        size,
    );
    if ret.error == 0 { Ok(()) } else { Err(ret.error) }
}

