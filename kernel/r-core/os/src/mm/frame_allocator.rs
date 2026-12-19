//! Physical page frame allocator

use super::{PhysAddr, PhysPageNum};
use crate::sync::SpinLock;
#[cfg(target_arch = "riscv64")]
#[allow(unused)]
use crate::config::DEFAULT_MEMORY_END;
#[cfg(target_arch = "loongarch64")]
use crate::config::{
    dmw_to_phys, phys_to_cached_va, DEFAULT_MEMORY_LOW_END,
    MEMORY_LOW_START,
};

use alloc::vec::Vec;
use core::alloc::Layout;
use core::fmt::{self, Debug, Formatter};
use lazy_static::*;

/// Bits per word in the bitmap.
const BITS: usize = core::mem::size_of::<usize>() * 8;

#[cfg(target_arch = "riscv64")]
use crate::mm::runtime_memory_end;
#[cfg(all(target_arch = "riscv64", any(feature = "board-vf2", feature = "board-nexys")))]
use crate::mm::runtime_heap_range;
#[cfg(target_arch = "loongarch64")]
use crate::mm::runtime_high_memory_range;

/// tracker for physical page frame allocation and deallocation
pub struct FrameTracker {
    /// physical page number
    pub ppn: PhysPageNum,
}

impl FrameTracker {
    /// Create a new FrameTracker
    pub fn new(ppn: PhysPageNum) -> Self {
        // page cleaning
        let bytes_array = ppn.get_bytes_array();
        for i in bytes_array {
            *i = 0;
        }
        Self { ppn }
    }
}

impl Debug for FrameTracker {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.write_fmt(format_args!("FrameTracker:PPN={:#x}", self.ppn.0))
    }
}

impl Drop for FrameTracker {
    fn drop(&mut self) {
        frame_dealloc(self.ppn);
    }
}

/// One buddy allocation: taken as a single power-of-two block, returned as one.
pub struct FrameBlock {
    start: PhysPageNum,
    /// Pages requested from the crate (already rounded to a power of two).
    page_count: usize,
}

impl FrameBlock {
    fn new(start: PhysPageNum, page_count: usize) -> Self {
        Self { start, page_count }
    }

    /// First physical page of the block.
    pub fn start_ppn(&self) -> PhysPageNum {
        self.start
    }

    /// Allocated page count (power of two).
    pub fn page_count(&self) -> usize {
        self.page_count
    }

    fn as_bytes(&self, len: usize) -> &[u8] {
        let n = len.min(self.page_count << 12);
        if n == 0 {
            return &[];
        }
        let ptr = self.start.get_bytes_array().as_ptr();
        unsafe { core::slice::from_raw_parts(ptr, n) }
    }

    fn as_bytes_mut(&mut self, len: usize) -> &mut [u8] {
        let n = len.min(self.page_count << 12);
        if n == 0 {
            return &mut [];
        }
        let ptr = self.start.get_bytes_array().as_mut_ptr();
        unsafe { core::slice::from_raw_parts_mut(ptr, n) }
    }
}

impl Debug for FrameBlock {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.write_fmt(format_args!(
            "FrameBlock:PPN={:#x} pages={}",
            self.start.0, self.page_count
        ))
    }
}

impl Drop for FrameBlock {
    fn drop(&mut self) {
        if self.page_count == 0 {
            return;
        }
        BUDDY_FRAME_ALLOCATOR
            .lock()
            .dealloc(self.start, self.page_count);
        self.page_count = 0;
    }
}

/// File image backed by one contiguous buddy block.
pub struct ElfImage {
    /// Whole buddy allocation; `None` for an empty file.
    pub block: Option<FrameBlock>,
    /// Valid file length in bytes (last page may be partial).
    pub len: usize,
}

impl ElfImage {
    /// Contiguous kernel view of the file bytes. Valid while `self` lives.
    pub fn as_bytes(&self) -> &[u8] {
        match self.block.as_ref() {
            Some(block) => block.as_bytes(self.len),
            None => &[],
        }
    }

    pub(crate) fn as_bytes_mut(&mut self) -> &mut [u8] {
        let len = self.len;
        match self.block.as_mut() {
            Some(block) => block.as_bytes_mut(len),
            None => &mut [],
        }
    }
}

impl core::ops::Deref for ElfImage {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        self.as_bytes()
    }
}

trait FrameAllocator {
    fn new() -> Self;
    fn alloc(&mut self) -> Option<PhysPageNum>;
    fn dealloc(&mut self, ppn: PhysPageNum);
    fn free_pages(&self) -> usize;
    fn total_pages(&self) -> usize;
    fn alloc_count(&self) -> usize;
    fn dealloc_count(&self) -> usize;
}

/// buddy system
pub struct BuddyFrameAllocator {
    pub base_ppn: usize,
    pub total_pages: usize,
    pub inner: buddy_system_allocator::Heap,
}

impl BuddyFrameAllocator {
    /// new
    pub fn new() -> Self {
        Self {
            base_ppn: 0,
            total_pages: 0,
            inner: buddy_system_allocator::Heap::empty(),
        }
    }

    /// Heap crate addresses: identity PA on RISC-V, DMW1 cached VA on LoongArch.
    fn heap_addr(ppn: PhysPageNum) -> usize {
        let pa = ppn.0 << 12;
        #[cfg(target_arch = "loongarch64")]
        {
            phys_to_cached_va(pa)
        }
        #[cfg(target_arch = "riscv64")]
        {
            pa
        }
    }

    fn ppn_from_heap_addr(addr: usize) -> PhysPageNum {
        #[cfg(target_arch = "loongarch64")]
        let pa = dmw_to_phys(addr);
        #[cfg(target_arch = "riscv64")]
        let pa = addr;
        PhysPageNum(pa >> 12)
    }

    /// init
    pub fn init(&mut self, start_ppn: PhysPageNum, end_ppn: PhysPageNum) {
        let adjusted_start_ppn = PhysPageNum(start_ppn.0 + 1);
        self.base_ppn = adjusted_start_ppn.0;
        self.total_pages = end_ppn.0 - adjusted_start_ppn.0;
        let start_addr = Self::heap_addr(adjusted_start_ppn);
        let size = self.total_pages << 12;
        unsafe {
            let mut current_start = start_addr;
            let mut remaining_size = size;
            const MAX_CHUNK_SIZE: usize = 1 * 1024 * 1024 * 1024;
            while remaining_size > 0 {
                let chunk_size = core::cmp::min(remaining_size, MAX_CHUNK_SIZE);
                self.inner.add_to_heap(current_start, current_start + chunk_size);
                current_start += chunk_size;
                remaining_size -= chunk_size;
            }
        }
    }

    fn layout(page_count: usize) -> Layout {
        // Page-align only; the crate rounds size up to the next power of two.
        Layout::from_size_align(page_count << 12, 4096).unwrap()
    }

    fn contains(&self, ppn: PhysPageNum) -> bool {
        ppn.0 >= self.base_ppn && ppn.0 < self.base_ppn + self.total_pages
    }

    /// alloc
    pub fn alloc(&mut self, page_count: usize) -> Option<PhysPageNum> {
        if let Ok(ptr) = self.inner.alloc(Self::layout(page_count)) {
            Some(Self::ppn_from_heap_addr(ptr.as_ptr() as usize))
        } else {
            None
        }
    }

    /// Return a block. `page_count` must match the size used in `alloc`.
    pub fn dealloc(&mut self, start_ppn: PhysPageNum, page_count: usize) {
        self.inner.dealloc(
            core::ptr::NonNull::new(Self::heap_addr(start_ppn) as *mut u8).unwrap(),
            Self::layout(page_count),
        );
    }
}

#[cfg(target_arch = "riscv64")]
pub struct StackFrameAllocator {
    current: usize,
    end: usize,
    recycled: Vec<usize>,
    total_alloc: usize,
    total_dealloc: usize,
    /// Bitmap for O(1) duplicate check on dealloc.
    /// Indexed by (ppn - base), covering [base, end).
    base: usize,
    bitmap: Vec<usize>,
}

#[cfg(target_arch = "riscv64")]
impl StackFrameAllocator {
    pub fn init(&mut self, l: PhysPageNum, r: PhysPageNum) {
        self.current = l.0;
        self.end = r.0;
        self.base = l.0;
        let pages = r.0 - l.0;
        let words = (pages + BITS - 1) / BITS;
        self.bitmap.resize(words, 0);
    }
    pub fn alloc_contiguous(&mut self, pages: usize) -> Option<Vec<PhysPageNum>> {
        if pages == 0 {
            return Some(Vec::new());
        }
        if self.current + pages <= self.end {
            let start = self.current;
            self.current += pages;
            self.total_alloc += pages;
            Some((0..pages).map(|i| PhysPageNum(start + i)).collect())
        } else {
            None
        }
    }
}

#[cfg(target_arch = "riscv64")]
impl FrameAllocator for StackFrameAllocator {
    fn new() -> Self {
        Self {
            current: 0,
            end: 0,
            recycled: Vec::new(),
            total_alloc: 0,
            total_dealloc: 0,
            base: 0,
            bitmap: Vec::new(),
        }
    }
    fn alloc(&mut self) -> Option<PhysPageNum> {
        let result = if let Some(ppn) = self.recycled.pop() {
            let idx = ppn - self.base;
            // Safety: bitmap bit must be 1 before we clear it

            self.bitmap[idx / BITS] &= !(1 << (idx % BITS));
            Some(ppn.into())
        } else if self.current == self.end {
            None
        } else {
            self.current += 1;
            Some((self.current - 1).into())
        };
        if result.is_some() {
            self.total_alloc += 1;
        }
        result
    }
    fn dealloc(&mut self, ppn: PhysPageNum) {
        let ppn = ppn.0;
        if ppn < self.base || ppn >= self.current {
            panic!("Frame ppn={:#x} has not been allocated!", ppn);
        }
        let idx = ppn - self.base;
        if (self.bitmap[idx / BITS] >> (idx % BITS)) & 1 != 0 {
            panic!("Frame ppn={:#x} has been deallocated!", ppn);
        }
        self.bitmap[idx / BITS] |= 1 << (idx % BITS);
        self.total_dealloc += 1;
        self.recycled.push(ppn);
    }
    fn free_pages(&self) -> usize {
        (self.end - self.current) + self.recycled.len()
    }
    fn total_pages(&self) -> usize {
        let used = self.total_alloc - self.total_dealloc;
        self.free_pages() + used
    }
    fn alloc_count(&self) -> usize {
        self.total_alloc
    }
    fn dealloc_count(&self) -> usize {
        self.total_dealloc
    }
}

/// LoongArch allocator: low RAM then high RAM, skipping the device hole.
#[cfg(target_arch = "loongarch64")]
pub struct LaFrameAllocator {
    low_start: usize,
    low_current: usize,
    low_end: usize,
    high_start: usize,
    high_current: usize,
    high_end: usize,
    /// Fixed pool size set at init: (low_end - low_start) + (high_end - high_start).
    total_pages: usize,
    recycled: Vec<usize>,
    total_alloc: usize,
    total_dealloc: usize,
    /// Bitmap for O(1) duplicate check on dealloc.
    /// Low range at offset [0, low_len), high range at offset [low_len, total_pages).
    bitmap: Vec<usize>,
}

#[cfg(target_arch = "loongarch64")]
impl LaFrameAllocator {
    pub fn init(
        &mut self,
        low_l: PhysPageNum,
        low_r: PhysPageNum,
        high_l: PhysPageNum,
        high_r: PhysPageNum,
    ) {
        self.low_start = low_l.0;
        self.low_current = low_l.0;
        self.low_end = low_r.0;
        self.high_start = high_l.0;
        self.high_current = high_l.0;
        self.high_end = high_r.0;
        self.total_pages = (low_r.0 - low_l.0) + (high_r.0 - high_l.0);
        let words = (self.total_pages + BITS - 1) / BITS;
        self.bitmap.resize(words, 0);
    }

    /// Map a PPN to its bitmap index (panic if out of range).
    fn bitmap_idx(&self, ppn: usize) -> usize {
        if ppn >= self.low_start && ppn < self.low_end {
            ppn - self.low_start
        } else if ppn >= self.high_start && ppn < self.high_end {
            (ppn - self.high_start) + (self.low_end - self.low_start)
        } else {
            panic!("Frame ppn={:#x} is not in any allocatable region", ppn);
        }
    }

    fn is_live_ppn(&self, ppn: usize) -> bool {
        (ppn >= self.low_start && ppn < self.low_current)
            || (ppn >= self.high_start && ppn < self.high_current)
    }
}

#[cfg(target_arch = "loongarch64")]
impl FrameAllocator for LaFrameAllocator {
    fn new() -> Self {
        Self {
            low_start: 0,
            low_current: 0,
            low_end: 0,
            high_start: 0,
            high_current: 0,
            high_end: 0,
            total_pages: 0,
            recycled: Vec::new(),
            bitmap: Vec::new(),
            total_alloc: 0,
            total_dealloc: 0,
        }
    }
    fn alloc(&mut self) -> Option<PhysPageNum> {
        let result = if let Some(ppn) = self.recycled.pop() {
            let idx = self.bitmap_idx(ppn);
            // Safety: bitmap bit must be 1 before we clear it
            self.bitmap[idx / BITS] &= !(1 << (idx % BITS));
            Some(ppn.into())
        } else if self.low_current < self.low_end {
            let ppn = self.low_current;
            self.low_current += 1;
            Some(ppn.into())
        } else if self.high_current < self.high_end {
            let ppn = self.high_current;
            self.high_current += 1;
            Some(ppn.into())
        } else {
            None
        };
        if result.is_some() {
            self.total_alloc += 1;
        }
        result
    }
    fn dealloc(&mut self, ppn: PhysPageNum) {
        let ppn = ppn.0;
        if !self.is_live_ppn(ppn) {
            panic!("Frame ppn={:#x} has not been allocated!", ppn);
        }
        let idx = self.bitmap_idx(ppn);
        if (self.bitmap[idx / BITS] >> (idx % BITS)) & 1 != 0 {
            panic!("Frame ppn={:#x} has been deallocated!", ppn);
        }
        self.bitmap[idx / BITS] |= 1 << (idx % BITS);
        self.total_dealloc += 1;
        self.recycled.push(ppn);
    }
    fn free_pages(&self) -> usize {
        (self.low_end - self.low_current)
            + (self.high_end - self.high_current)
            + self.recycled.len()
    }
    fn total_pages(&self) -> usize {
        self.total_pages
    }
    fn alloc_count(&self) -> usize {
        self.total_alloc
    }
    fn dealloc_count(&self) -> usize {
        self.total_dealloc
    }
}

#[cfg(target_arch = "loongarch64")]
impl LaFrameAllocator {
    /// Allocate a run of contiguous physical pages from the bump allocator (for VirtIO DMA).
    pub fn alloc_contiguous(&mut self, pages: usize) -> Option<Vec<PhysPageNum>> {
        if pages == 0 {
            return Some(Vec::new());
        }
        let start = if self.low_current + pages <= self.low_end {
            let start = self.low_current;
            self.low_current += pages;
            start
        } else if self.high_current + pages <= self.high_end {
            let start = self.high_current;
            self.high_current += pages;
            start
        } else {
            return None;
        };
        self.total_alloc += pages;
        Some((0..pages).map(|i| PhysPageNum(start + i)).collect())
    }
}

#[cfg(target_arch = "riscv64")]
type FrameAllocatorImpl = StackFrameAllocator;
#[cfg(target_arch = "loongarch64")]
type FrameAllocatorImpl = LaFrameAllocator;

lazy_static! {
    pub static ref FRAME_ALLOCATOR: SpinLock<FrameAllocatorImpl> =
        SpinLock::new(FrameAllocatorImpl::new());
    pub static ref BUDDY_FRAME_ALLOCATOR: SpinLock<BuddyFrameAllocator> =
        SpinLock::new(BuddyFrameAllocator::new());
}

pub fn init_frame_allocator() {
    // 注释根据动态分配堆范围决定物理页帧分配的逻辑
    // #[cfg(target_arch = "riscv64")]
    // {
    //     let (heap_start, heap_size) = runtime_heap_range();
    //     let heap_end = heap_start + heap_size;
    //     let start_ppn = PhysAddr::from(heap_end).ceil();
    //     let end_ppn = PhysAddr::from(runtime_memory_end()).floor();
    //     assert!(end_ppn.0 > start_ppn.0);
    //     let total_pages = end_ppn.0 - start_ppn.0;
    //     // 50% 划给传统 FrameAllocator, 50% 划给 BuddyAllocator
    //     let normal_pages = total_pages / 2;
    //     let mid_ppn = PhysPageNum(start_ppn.0 + normal_pages);
    //     FRAME_ALLOCATOR.lock().init(start_ppn, mid_ppn);
    //     BUDDY_FRAME_ALLOCATOR.lock().init(mid_ppn, end_ppn);
    // }
    // #[cfg(target_arch = "loongarch64")]
    // {
    //     let (low_start, low_end) = runtime_low_memory_range();
    //     let (_high_start, high_end) = runtime_high_memory_range();
    //     let (heap_phys_start, heap_size) = runtime_heap_phys_range();
    //     let high_alloc_start = heap_phys_start + heap_size;
    //     FRAME_ALLOCATOR.lock().init(
    //         PhysAddr::from(low_start).ceil(),
    //         PhysAddr::from(low_end).floor(),
    //         PhysAddr::from(high_alloc_start).ceil(),
    //         PhysAddr::from(high_end).floor(),
    //     );
    // }
    extern "C" {
        #[cfg(not(all(target_arch = "riscv64", any(feature = "board-vf2", feature = "board-nexys"))))]
        fn ekernel();
    }
    /// Split [start, end) into FRAME_ALLOCATOR [start, mid) and buddy [mid, end).
    /// Midpoint is rounded up to 2 MiB so buddy can form large blocks; the
    /// alignment gap stays in the stack/frame pool.
    ///
    /// Below the 初赛 RAM threshold, buddy is capped at 96 MiB so user frames
    /// keep most of the small machine.
    fn split_stack_buddy(start: PhysPageNum, end: PhysPageNum) -> PhysPageNum {
        assert!(end.0 > start.0);
        const ALIGN_PAGES: usize = 0x200_000 / crate::config::PAGE_SIZE;
        const PRELIMINARY_BUDDY_PAGES: usize = 96 * 1024 * 1024 / crate::config::PAGE_SIZE;
        let total = end.0 - start.0;
        let buddy_pages = if super::use_preliminary_initproc() {
            PRELIMINARY_BUDDY_PAGES.min(total / 2)
        } else {
            total / 2
        };
        let mid = end.0 - buddy_pages;
        let aligned = (mid + ALIGN_PAGES - 1) & !(ALIGN_PAGES - 1);
        PhysPageNum(if aligned < end.0 { aligned } else { mid })
    }
    #[cfg(target_arch = "riscv64")]
    {
        #[cfg(any(feature = "board-vf2", feature = "board-nexys"))]
        let start_ppn = {
            let (heap_start, heap_size) = runtime_heap_range();
            PhysAddr::from(heap_start + heap_size).ceil()
        };
        #[cfg(not(any(feature = "board-vf2", feature = "board-nexys")))]
        let start_ppn = PhysAddr::from(ekernel as usize).ceil();
        let end_ppn = PhysAddr::from(runtime_memory_end()).floor();
        let mid_ppn = split_stack_buddy(start_ppn, end_ppn);
        FRAME_ALLOCATOR.lock().init(start_ppn, mid_ppn);
        BUDDY_FRAME_ALLOCATOR.lock().init(mid_ppn, end_ppn);
    }
    #[cfg(target_arch = "loongarch64")]
    {
        let ekernel_phys = dmw_to_phys(ekernel as usize);
        let (_high_start, high_end) = runtime_high_memory_range();
        let high_l = PhysAddr::from(ekernel_phys).ceil();
        let high_r = PhysAddr::from(high_end).floor();
        let mid_ppn = split_stack_buddy(high_l, high_r);
        FRAME_ALLOCATOR.lock().init(
            PhysAddr::from(MEMORY_LOW_START).ceil(),
            PhysAddr::from(DEFAULT_MEMORY_LOW_END).floor(),
            high_l,
            mid_ppn,
        );
        BUDDY_FRAME_ALLOCATOR.lock().init(mid_ppn, high_r);
    }
}

/// Allocate contiguous physical pages (LoongArch VirtIO DMA).
pub fn frame_alloc_contiguous(pages: usize) -> Option<Vec<FrameTracker>> {
    FRAME_ALLOCATOR
        .lock()
        .alloc_contiguous(pages)
        .map(|ppns| ppns.into_iter().map(FrameTracker::new).collect())
}

/// Allocate a physical page frame in FrameTracker style
pub fn frame_alloc() -> Option<FrameTracker> {
    let mut allocator = FRAME_ALLOCATOR.lock();
    let result = allocator.alloc();
    drop(allocator);

    result.map(FrameTracker::new)
}

/// Deallocate a physical page frame with a given ppn.
/// Buddy-range pages go back one page at a time and the crate coalesces.
pub fn frame_dealloc(ppn: PhysPageNum) {
    let mut buddy = BUDDY_FRAME_ALLOCATOR.lock();
    if buddy.contains(ppn) {
        buddy.dealloc(ppn, 1);
        return;
    }
    drop(buddy);
    FRAME_ALLOCATOR.lock().dealloc(ppn);
}

/// 获取剩余可用帧数（调试用）
pub fn frame_available() -> usize {
    FRAME_ALLOCATOR.lock().free_pages()
}

/// Allocate a contiguous buddy block covering at least `page_count` pages.
/// The crate only hands out powers of two; the whole block is returned on drop.
pub fn buddy_frame_alloc(page_count: usize) -> Option<FrameBlock> {
    if page_count == 0 {
        return None;
    }
    let taken = page_count.next_power_of_two();
    let start = BUDDY_FRAME_ALLOCATOR.lock().alloc(taken)?;
    Some(FrameBlock::new(start, taken))
}

/// 内存统计信息，用于 /proc/meminfo
pub struct MemInfo {
    /// 物理内存总页数
    pub total_pages: usize,
    /// 可用物理内存页数
    pub free_pages: usize,
    /// 累计 alloc 次数
    pub alloc_count: usize,
    /// 累计 dealloc 次数
    pub dealloc_count: usize,
}

/// 获取物理内存统计信息
pub fn frame_stats() -> MemInfo {
    let allocator = FRAME_ALLOCATOR.lock();
    let free_pages = allocator.free_pages();
    let total_pages = allocator.total_pages();
    MemInfo {
        total_pages,
        free_pages,
        alloc_count: allocator.alloc_count(),
        dealloc_count: allocator.dealloc_count(),
    }
}
#[allow(unused)]
/// Smoke-test stack and buddy frame allocators (contiguous + per-page free).
pub fn frame_allocator_test() {
    println!("[frame_test] begin");

    let mut v: Vec<FrameTracker> = Vec::new();
    for _ in 0..5 {
        let frame = frame_alloc().expect("frame_alloc");
        println!("[frame_test] stack {:?}", frame);
        v.push(frame);
    }
    v.clear();
    for _ in 0..5 {
        let frame = frame_alloc().expect("frame_alloc reuse");
        println!("[frame_test] stack reuse {:?}", frame);
        v.push(frame);
    }
    drop(v);

    let block8 = buddy_frame_alloc(8).expect("buddy_frame_alloc(8)");
    assert_eq!(block8.page_count(), 8);
    println!(
        "[frame_test] buddy8 {:?}",
        block8
    );
    drop(block8);

    let block5 = buddy_frame_alloc(5).expect("buddy_frame_alloc(5)");
    assert_eq!(block5.page_count(), 8, "5 pages rounds up to an 8-page block");
    println!("[frame_test] buddy5 {:?}", block5);
    drop(block5);

    let again = buddy_frame_alloc(8).expect("buddy_frame_alloc(8) reuse");
    assert_eq!(again.page_count(), 8);
    println!("[frame_test] buddy8 reuse {:?}", again);
    drop(again);

    println!("[frame_test] passed");
}
