//! The panic handler and backtrace

#[cfg(target_arch = "riscv64")]
use crate::sbi::shutdown as arch_shutdown;
#[cfg(target_arch = "loongarch64")]
use crate::la_shutdown::shutdown as arch_shutdown;



use core::panic::PanicInfo;

#[panic_handler]
/// panic handler
fn panic(info: &PanicInfo) -> ! {
    if let Some(location) = info.location() {
        println!(
            "[kernel] Panicked at {}:{} {}",
            location.file(),
            location.line(),
            info.message().unwrap()
        );
    } else {
        println!("[kernel] Panicked: {}", info.message().unwrap());
    }
    // unsafe {
    //     backtrace();
    // }
    arch_shutdown()
}

