//! The main module and entrypoint
//!
//! Various facilities of the kernels are implemented as submodules. The most
//! important ones are:
//!
//! - [`trap`]: Handles all cases of switching from userspace to the kernel
//! - [`task`]: Task management
//! - [`syscall`]: System call handling and implementation
//! - [`mm`]: Address map using SV39
//! - [`sync`]: Wrap a static data structure inside it so that we are able to access it without any `unsafe`.
//! - [`fs`]: Separate user from file system with some structures
//!
//! The operating system also starts in this module. Kernel code starts
//! executing from `entry.asm`, after which [`rust_main()`] is called to
//! initialize various pieces of functionality. (See its source code for
//! details.)
//!
//! We then call [`task::run_tasks()`] and for the first time go to
//! userspace.

#![deny(missing_docs)]
#![deny(warnings)]
#![no_std]
#![no_main]
#![feature(panic_info_message)]
#![feature(alloc_error_handler)]

#[macro_use]
extern crate log;

extern crate alloc;

#[cfg(target_arch = "loongarch64")]
extern crate virtio_drivers_la as virtio_drivers;

#[macro_use]
extern crate bitflags;

#[cfg(all(target_arch = "riscv64", feature = "board-vf2"))]
#[path = "boards/vf2.rs"]
mod board;

#[cfg(all(target_arch = "riscv64", feature = "board-nexys"))]
#[path = "boards/nexys.rs"]
mod board;

#[cfg(any(
    all(target_arch = "riscv64", not(feature = "board-vf2"), not(feature = "board-nexys")),
    all(target_arch = "loongarch64", board = "qemu")
))]
#[path = "boards/qemu.rs"]
mod board;
#[cfg(all(target_arch = "loongarch64", board = "2k1000"))]
#[path = "boards/ls2k1000.rs"]
mod board;

#[cfg(target_arch = "loongarch64")]
mod la_shutdown;

#[macro_use]
mod console;
pub mod cpu;
#[cfg(target_arch = "loongarch64")]
pub mod arch;
pub mod config;
pub mod drivers;
pub mod fs;
pub mod lang_items;
pub mod logging;
pub mod mm;
#[cfg(all(target_arch = "riscv64", feature = "board-nexys"))]
pub mod net;

#[cfg(target_arch = "riscv64")]
pub mod sbi;
pub mod sync;
pub mod syscall;
pub mod task;
pub mod timer;
pub mod trap;

use core::arch::global_asm;
#[cfg(target_arch = "riscv64")]
global_asm!(include_str!("entry-rv.asm"));
#[cfg(target_arch = "loongarch64")]
global_asm!(include_str!("entry-la.asm"));

#[cfg(target_arch = "loongarch64")]
const BSP_HART_ID: usize = 0;
#[cfg(target_arch = "riscv64")]
use core::sync::atomic::AtomicUsize;
#[cfg(target_arch = "riscv64")]
static BSP_HART_ID: AtomicUsize = AtomicUsize::new(0);

#[cfg(target_arch = "riscv64")]
fn riscv_hart_should_run(hart_id: usize) -> bool {
    let boot_hart_id = BSP_HART_ID.load(core::sync::atomic::Ordering::Relaxed);
    if hart_id == boot_hart_id {
        return true;
    }
    let mut active = 1usize;
    for candidate in 0..cpu::HART_CAPACITY {
        if candidate == boot_hart_id {
            continue;
        }
        if active >= cpu::MAX_CPUS {
            break;
        }
        if candidate == hart_id {
            return true;
        }
        active += 1;
    }
    false
}

fn clear_bss() {
    extern "C" {
        fn sbss();
        fn ebss();
    }
    unsafe {
        core::slice::from_raw_parts_mut(sbss as usize as *mut u8, ebss as usize - sbss as usize)
            .fill(0);
    }
}

#[cfg(target_arch = "riscv64")]
fn start_secondary_harts() {
    extern "C" {
        fn secondary_start();
    }
    let boot_hart_id = BSP_HART_ID.load(core::sync::atomic::Ordering::Relaxed);
    for hart_id in 0..cpu::HART_CAPACITY {
        if hart_id == boot_hart_id || !riscv_hart_should_run(hart_id) {
            continue;
        }
        match sbi::hart_get_status(hart_id) {
            Ok(sbi::HartState::Stopped) => {}
            Ok(state) => {
                info!("skipping secondary hart {} with HSM state {:?}", hart_id, state);
                continue;
            }
            Err(err) => {
                warn!("failed to query secondary hart {} state: SBI error {}", hart_id, err);
                continue;
            }
        }
        match sbi::hart_start(hart_id, secondary_start as usize, 0) {
            Ok(()) => info!("started secondary hart {}", hart_id),
            Err(err) => {
                warn!("failed to start secondary hart {}: SBI error {}", hart_id, err);
            }
        }
    }
}

#[cfg(target_arch = "loongarch64")]
fn start_secondary_harts() {
    const SMP_BOOT_CPU_IPI: u32 = 1;
    extern "C" {
        fn secondary_start();
    }
    let entry = secondary_start as usize as u64;
    for hart_id in 1..cpu::MAX_CPUS {
        loongArch64::ipi::csr_mail_send(entry, hart_id, 0);
        loongArch64::ipi::send_ipi_single(hart_id, SMP_BOOT_CPU_IPI);
        info!(
            "started secondary hart {} via mailbox entry={:#x}",
            hart_id, entry
        );
    }
}

#[cfg(target_arch = "riscv64")]
fn global_init(dtb_pa: usize) {
    clear_bss();
    BSP_HART_ID.store(cpu::current_hart_id(), core::sync::atomic::Ordering::Relaxed);
    logging::init();
    mm::init(dtb_pa);
    mm::remap_test();
    #[cfg(feature = "board-nexys")]
    net::init();
    let boot_hart_id = BSP_HART_ID.load(core::sync::atomic::Ordering::Relaxed);
    cpu::mark_started(boot_hart_id);
    cpu::set_online(boot_hart_id, true);
    task::add_initproc();
}

#[cfg(target_arch = "riscv64")]
fn local_init(hart_id: usize) {
    task::init_processor_for_hart(hart_id);
    trap::init();
    trap::enable_timer_interrupt();
    timer::set_next_trigger();
    cpu::set_timer_enabled(hart_id, true);
}

#[cfg(target_arch = "loongarch64")]
fn global_init() {
    clear_bss();
    logging::init();
    // arch::print_arch_info();
    mm::init();
    cpu::mark_started(BSP_HART_ID);
    cpu::set_online(BSP_HART_ID, true);
    task::add_initproc();
}

#[cfg(target_arch = "loongarch64")]
fn local_init(hart_id: usize) {
    mm::init_local();
    task::init_processor_for_hart(hart_id);
    trap::init();
    trap::enable_timer_interrupt();
    timer::set_next_trigger();
    cpu::set_timer_enabled(hart_id, true);
}

#[cfg(target_arch = "riscv64")]
#[no_mangle]
/// The Rust entry-point for RISC-V harts.
pub fn rust_main(hart_id: usize, dtb_pa: usize) {
    global_init(dtb_pa);
    local_init(hart_id);
    start_secondary_harts();
    if riscv_hart_should_run(hart_id) {
        task::run_tasks();
        panic!("Unreachable in rust_main!");
    }
}

#[cfg(target_arch = "riscv64")]
#[no_mangle]
/// The Rust entry-point for already-started secondary harts.
pub fn rust_secondary_main(hart_id: usize) {
    cpu::mark_started(hart_id);
    local_init(hart_id);
    mm::activate_kernel_space();
    if riscv_hart_should_run(hart_id) {
        cpu::set_online(hart_id, true);
        task::run_tasks();
        panic!("Unreachable in rust_secondary_main!");
    }
}

#[cfg(target_arch = "loongarch64")]
#[no_mangle]
/// the rust entry-point of os
pub fn rust_main(hart_id: usize) {
    global_init();
    local_init(hart_id);
    start_secondary_harts();
    task::run_tasks();
}

#[cfg(target_arch = "loongarch64")]
#[no_mangle]
/// The Rust entry-point for already-started secondary harts.
pub fn rust_secondary_main(hart_id: usize) {
    if hart_id < cpu::MAX_CPUS {
        cpu::mark_started(hart_id);
        local_init(hart_id);
        mm::activate_kernel_space();
        cpu::set_online(hart_id, true);
        task::run_tasks();
    }
}
