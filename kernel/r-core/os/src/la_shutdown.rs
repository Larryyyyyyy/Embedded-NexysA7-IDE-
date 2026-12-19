//! LoongArch QEMU virt shutdown — delegates to [`crate::board::QEMU_EXIT_HANDLE`].

use crate::board::QEMUExit;

/// Request QEMU poweroff (panic / fatal path).
pub fn shutdown() -> ! {
    crate::board::QEMU_EXIT_HANDLE.exit_failure();
}
