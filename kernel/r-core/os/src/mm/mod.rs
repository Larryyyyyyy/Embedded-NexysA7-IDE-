//! Memory management implementation
//!
//! SV39 page-based virtual-memory architecture for RV64 systems, and
//! everything about memory management, like frame allocator, page table,
//! map area and memory set, is implemented here.
//!
//! Every task or process has a memory_set to control its virtual memory.

mod address;
mod frame_allocator;
mod heap_allocator;
mod memory_set;
mod page_table;
#[cfg(target_arch = "loongarch64")]
mod tlb;
#[cfg(target_arch = "loongarch64")]
pub use tlb::handle_page_modify;
pub use address::{PhysAddr, PhysPageNum, StepByOne, VirtAddr, VirtPageNum};
pub use frame_allocator::{
    buddy_frame_alloc, frame_alloc, frame_alloc_contiguous, frame_allocator_test, frame_available,
    frame_dealloc, frame_stats, ElfImage, FrameBlock, FrameTracker, MemInfo,
};
#[cfg(target_arch = "riscv64")]
pub use memory_set::remap_test;
pub use memory_set::{kernel_token, map_permission_to_pte_flags, MapPermission, MemorySet, TlsInfo, KERNEL_SPACE};
pub use page_table::{
    translated_ref, translated_refmut, PageTable,
    PageTableEntry, UserBuffer, UserBufferIterator,
};
use address::VPNRange;
use page_table::PTEFlags;
use core::sync::atomic::{AtomicUsize, Ordering};
#[cfg(any(
    board = "qemu",
    all(target_arch = "riscv64", any(feature = "board-vf2", feature = "board-nexys"))
))]
use fdt::Fdt;

#[cfg(target_arch = "riscv64")]
static RUNTIME_MEMORY_END: AtomicUsize = AtomicUsize::new(crate::config::DEFAULT_MEMORY_END);
#[cfg(target_arch = "riscv64")]
static RUNTIME_HEAP_START: AtomicUsize = AtomicUsize::new(0);
#[cfg(target_arch = "riscv64")]
static RUNTIME_HEAP_SIZE: AtomicUsize = AtomicUsize::new(0);

#[cfg(all(target_arch = "riscv64", feature = "board-vf2"))]
const DEFAULT_KERNEL_HEAP_SIZE: usize = 1024 * 1024 * 1024;
#[allow(unused)]
#[cfg(not(all(target_arch = "riscv64", feature = "board-vf2")))]
const DEFAULT_KERNEL_HEAP_SIZE: usize = 0;
#[cfg(target_arch = "loongarch64")]
static RUNTIME_LOW_START: AtomicUsize = AtomicUsize::new(crate::config::MEMORY_LOW_START);
#[cfg(target_arch = "loongarch64")]
static RUNTIME_LOW_END: AtomicUsize = AtomicUsize::new(crate::config::DEFAULT_MEMORY_LOW_END);
#[cfg(target_arch = "loongarch64")]
static RUNTIME_HIGH_START: AtomicUsize = AtomicUsize::new(crate::config::MEMORY_HIGH_START);
#[cfg(target_arch = "loongarch64")]
static RUNTIME_HIGH_END: AtomicUsize = AtomicUsize::new(crate::config::DEFAULT_MEMORY_HIGH_END);
#[cfg(target_arch = "loongarch64")]
static RUNTIME_HEAP_PHYS_START: AtomicUsize = AtomicUsize::new(0);
#[cfg(target_arch = "loongarch64")]
static RUNTIME_HEAP_SIZE: AtomicUsize = AtomicUsize::new(0);
#[cfg(all(target_arch = "loongarch64", board = "qemu"))]
const LOONGARCH_QEMU_FDT_BASE: usize = 0x0010_0000;

#[cfg(target_arch = "riscv64")]
fn parse_runtime_memory_layout(dtb_pa: usize) -> (usize, usize) {
    let fdt = unsafe { Fdt::from_ptr(dtb_pa as *const u8) }
        .unwrap_or_else(|err| panic!("failed to parse FDT at {:#x}: {:?}", dtb_pa, err));
    let mut total_ram = 0usize;
    let mut max_end = 0usize;
    for region in fdt.memory().regions() {
        let start = region.starting_address as usize;
        let size = region.size.unwrap_or(0);
        let end = start.saturating_add(size);
        total_ram = total_ram.saturating_add(size);
        max_end = max_end.max(end);
    }
    assert!(max_end != 0, "FDT /memory/reg reported no usable RAM");
    (total_ram, max_end)
}

#[cfg(any(
    all(board = "qemu", not(all(target_arch = "riscv64", feature = "board-nexys"))),
    all(target_arch = "riscv64", feature = "board-vf2")
))]
fn choose_heap_size(_total_ram: usize) -> usize {
    DEFAULT_KERNEL_HEAP_SIZE
}

#[cfg(all(target_arch = "riscv64", feature = "board-nexys"))]
fn choose_heap_size(available_ram: usize) -> usize {
    const MIN_HEAP: usize = 8 * 1024 * 1024;
    const MAX_HEAP: usize = 24 * 1024 * 1024;
    let target = (available_ram / 6).clamp(MIN_HEAP, MAX_HEAP);
    let cap = (available_ram / 2) & !(crate::config::PAGE_SIZE - 1);
    target.min(cap) & !(crate::config::PAGE_SIZE - 1)
}

#[cfg(target_arch = "riscv64")]
fn init_runtime_memory_layout(dtb_pa: usize) {
    extern "C" {
        fn ekernel();
    }
    let (total_ram, memory_end) = parse_runtime_memory_layout(dtb_pa);
    let heap_start = (ekernel as usize + crate::config::PAGE_SIZE - 1) & !(crate::config::PAGE_SIZE - 1);
    #[cfg(feature = "board-nexys")]
    let heap_size = {
        let _ = total_ram;
        choose_heap_size(memory_end.saturating_sub(heap_start))
    };
    #[cfg(not(feature = "board-nexys"))]
    let heap_size = choose_heap_size(total_ram);
    let heap_end = heap_start
        .checked_add(heap_size)
        .unwrap_or_else(|| panic!("kernel heap overflow: start={:#x} size={:#x}", heap_start, heap_size));
    assert!(
        heap_end <= memory_end,
        "kernel heap [{:#x}, {:#x}) exceeds RAM end {:#x}",
        heap_start,
        heap_end,
        memory_end
    );
    RUNTIME_MEMORY_END.store(memory_end, Ordering::Relaxed);
    RUNTIME_HEAP_START.store(heap_start, Ordering::Relaxed);
    RUNTIME_HEAP_SIZE.store(heap_size, Ordering::Relaxed);
}

/// 获取动态确定的内存边界
#[cfg(target_arch = "riscv64")]
pub fn runtime_memory_end() -> usize {
    RUNTIME_MEMORY_END.load(Ordering::Relaxed)
}

/// Exclusive physical RAM upper bound from the device tree (high RAM end on LoongArch).
pub fn runtime_ram_upper_bound() -> usize {
    #[cfg(target_arch = "riscv64")]
    {
        runtime_memory_end()
    }
    #[cfg(target_arch = "loongarch64")]
    {
        RUNTIME_HIGH_END.load(Ordering::Relaxed)
    }
}

/// True when RAM is small enough to run the 初赛 initproc.
pub fn use_preliminary_initproc() -> bool {
    runtime_ram_upper_bound() <= crate::config::PRELIMINARY_INITPROC_RAM_END
}

/// 获取动态确定的内核堆位置
#[cfg(target_arch = "riscv64")]
pub fn runtime_heap_range() -> (usize, usize) {
    let start = RUNTIME_HEAP_START.load(Ordering::Relaxed);
    let size = RUNTIME_HEAP_SIZE.load(Ordering::Relaxed);
    (start, size)
}

#[cfg(all(target_arch = "loongarch64", board = "qemu"))]
fn init_runtime_memory_layout() {
    extern "C" {
        fn ekernel();
    }
    let fdt_ptr = crate::config::phys_to_cached_va(LOONGARCH_QEMU_FDT_BASE) as *const u8;
    let fdt = unsafe { Fdt::from_ptr(fdt_ptr) }
        .unwrap_or_else(|err| panic!("failed to parse LoongArch FDT at phys {:#x}: {:?}", LOONGARCH_QEMU_FDT_BASE, err));
    let mut total_ram = 0usize;
    let mut low_start = usize::MAX;
    let mut low_end = 0usize;
    let mut high_start = usize::MAX;
    let mut high_end = 0usize;
    for region in fdt.memory().regions() {
        let start = region.starting_address as usize;
        let size = region.size.unwrap_or(0);
        let end = start.saturating_add(size);
        total_ram = total_ram.saturating_add(size);
        if end <= crate::config::MEMORY_HOLE_START {
            low_start = low_start.min(start);
            low_end = low_end.max(end);
        } else if start >= crate::config::MEMORY_HIGH_START {
            high_start = high_start.min(start);
            high_end = high_end.max(end);
        }
    }
    assert!(high_end > high_start, "LoongArch FDT reported no high memory region");
    if low_start == usize::MAX {
        low_start = crate::config::MEMORY_LOW_START;
    }
    let heap_size = choose_heap_size(total_ram);
    let ekernel_phys = crate::config::dmw_to_phys(ekernel as usize);
    let heap_phys_start = (ekernel_phys + crate::config::PAGE_SIZE - 1) & !(crate::config::PAGE_SIZE - 1);
    let heap_phys_end = heap_phys_start
        .checked_add(heap_size)
        .unwrap_or_else(|| panic!("LoongArch heap overflow: start={:#x} size={:#x}", heap_phys_start, heap_size));
    assert!(
        heap_phys_end <= high_end,
        "LoongArch kernel heap [{:#x}, {:#x}) exceeds high RAM end {:#x}",
        heap_phys_start,
        heap_phys_end,
        high_end
    );
    RUNTIME_LOW_START.store(low_start, Ordering::Relaxed);
    RUNTIME_LOW_END.store(low_end, Ordering::Relaxed);
    RUNTIME_HIGH_START.store(high_start, Ordering::Relaxed);
    RUNTIME_HIGH_END.store(high_end, Ordering::Relaxed);
    RUNTIME_HEAP_PHYS_START.store(heap_phys_start, Ordering::Relaxed);
    RUNTIME_HEAP_SIZE.store(heap_size, Ordering::Relaxed);
}

///
#[cfg(target_arch = "loongarch64")]
pub fn runtime_low_memory_range() -> (usize, usize) {
    (
        RUNTIME_LOW_START.load(Ordering::Relaxed),
        RUNTIME_LOW_END.load(Ordering::Relaxed),
    )
}

///
#[cfg(target_arch = "loongarch64")]
pub fn runtime_high_memory_range() -> (usize, usize) {
    (
        RUNTIME_HIGH_START.load(Ordering::Relaxed),
        RUNTIME_HIGH_END.load(Ordering::Relaxed),
    )
}

///
#[cfg(target_arch = "loongarch64")]
pub fn runtime_heap_phys_range() -> (usize, usize) {
    (
        RUNTIME_HEAP_PHYS_START.load(Ordering::Relaxed),
        RUNTIME_HEAP_SIZE.load(Ordering::Relaxed),
    )
}

/// Flush TLB entries covering `vaddr`.
#[inline]
pub fn flush_vaddr(vaddr: VirtAddr) {
    flush_vaddr_for(crate::cpu::active_token(crate::cpu::current_hart_id()), vaddr);
}

/// Flush one virtual address from the current hart only.
///
/// Installing a previously invalid PTE does not require a remote shootdown,
/// but the local hart may have cached an invalid translation for the address.
#[inline]
pub fn flush_vaddr_local(vaddr: VirtAddr) {
    #[cfg(target_arch = "riscv64")]
    unsafe {
        riscv::asm::sfence_vma(0, vaddr.0);
    }
    #[cfg(target_arch = "loongarch64")]
    unsafe {
        let va = vaddr.0 & !(crate::config::PAGE_SIZE - 1);
        core::arch::asm!(
            "invtlb 0x6, $zero, {va}",
            va = in(reg) va,
            options(nostack)
        );
    }
}

/// Flush a virtual address for a specific page-table token.
///
/// 远程 TLB 刷新只发给正在使用同一页表的核，避免无谓的 SBI IPI 广播。
#[inline]
pub fn flush_vaddr_for(token: usize, vaddr: VirtAddr) {
    #[cfg(target_arch = "riscv64")]
    unsafe {
        riscv::asm::sfence_vma(0, vaddr.0);
        let remote_harts = crate::cpu::harts_with_active_token(token)
            & crate::cpu::online_hart_mask()
            & !(1usize << crate::cpu::current_hart_id());
        if remote_harts != 0 {
            crate::sbi::remote_sfence_vma(
                remote_harts,
                vaddr.0 & !(crate::config::PAGE_SIZE - 1),
                crate::config::PAGE_SIZE,
            ).unwrap_or_else(|error| panic!("remote SFENCE.VMA failed: {}", error));
        }
    }
    #[cfg(target_arch = "loongarch64")]
    unsafe {
        let _ = token;
        let va = vaddr.0 & !(crate::config::PAGE_SIZE - 1);
        core::arch::asm!(
            "invtlb 0x6, $zero, {va}",
            va = in(reg) va,
            options(nostack)
        );
    }
}

/// Flush all local TLB entries.
#[inline]
pub fn flush_all() {
    flush_all_for(crate::cpu::active_token(crate::cpu::current_hart_id()));
}

/// Flush all TLB entries for a specific page-table token.
///
/// 远程 TLB 刷新只发给正在使用同一页表的核。
/// token=0（内核页表）时因 `harts_with_active_token(0)` 返回所有在线核，
/// 仍然会全刷新以保持内核映射一致性。
#[inline]
pub fn flush_all_for(token: usize) {
    #[cfg(target_arch = "riscv64")]
    unsafe {
        riscv::asm::sfence_vma_all();
        let remote_harts = crate::cpu::harts_with_active_token(token)
            & crate::cpu::online_hart_mask()
            & !(1usize << crate::cpu::current_hart_id());
        if remote_harts != 0 {
            crate::sbi::remote_sfence_vma(remote_harts, 0, 0)
                .unwrap_or_else(|error| panic!("remote SFENCE.VMA failed: {}", error));
        }
    }
    #[cfg(target_arch = "loongarch64")]
    unsafe {
        let _ = token;
        core::arch::asm!(
            "invtlb 0x0, $zero, $zero",
            options(nostack)
        );
    }
}

/// initiate heap allocator, frame allocator and kernel space
#[cfg(target_arch = "riscv64")]
pub fn init(dtb_pa: usize) {
    #[cfg(feature = "board-nexys")]
    crate::board::init_from_fdt(dtb_pa);
    init_runtime_memory_layout(dtb_pa);
    heap_allocator::init_heap();
    let (heap_start, heap_size) = runtime_heap_range();
    info!(
        "RAM end: {:#x}, kernel heap: [{:#x}, {:#x}) ({} MiB)",
        runtime_memory_end(),
        heap_start,
        heap_start + heap_size,
        heap_size / 1024 / 1024
    );
    frame_allocator::init_frame_allocator();
    info!("activating kernel page table");
    KERNEL_SPACE.lock().activate();
    info!("kernel page table activated");
}

/// initiate heap allocator, frame allocator and kernel space
#[cfg(target_arch = "loongarch64")]
pub fn init() {
    #[cfg(board = "qemu")]
    init_runtime_memory_layout();
    heap_allocator::init_heap();
    frame_allocator::init_frame_allocator();
    tlb::init();
    KERNEL_SPACE.lock().activate();
}

/// Initialize per-hart MMU/TLB state after the global memory subsystem is ready.
#[cfg(target_arch = "loongarch64")]
pub fn init_local() {
    tlb::init();
}

/// Activate the kernel address space on the current hart.
pub fn activate_kernel_space() {
    KERNEL_SPACE.lock().activate();
}
