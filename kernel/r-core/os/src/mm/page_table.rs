//! Implementation of [`PageTableEntry`] and [`PageTable`].
use super::{flush_all_for, flush_vaddr_for, flush_vaddr_local, frame_alloc, FrameTracker, PhysAddr, PhysPageNum, VirtAddr, VirtPageNum};
use crate::config::PAGE_SIZE_BITS;
use alloc::vec;
use alloc::vec::Vec;
use bitflags::*;

#[cfg(target_arch = "riscv64")]
bitflags! {
    /// Sv39 page table entry flags (RISC-V).
    pub struct PTEFlags: u8 {
        /// Valid
        const V = 1 << 0;
        /// Readable
        const R = 1 << 1;
        /// Writable
        const W = 1 << 2;
        /// Executable
        const X = 1 << 3;
        /// User-accessible
        const U = 1 << 4;
        /// Global (ignore ASID in TLB match)
        const G = 1 << 5;
        /// Accessed (hardware sets on read/write/fetch)
        const A = 1 << 6;
        /// Dirty (hardware sets on write)
        const D = 1 << 7;
    }
}

#[cfg(target_arch = "loongarch64")]
bitflags! {
    /// LoongArch64 page table entry flags.
    pub struct PTEFlags: usize {
        /// Valid
        const V = 1 << 0;
        /// Dirty / hardware write-enable; kept in lockstep with W
        const D = 1 << 1;
        /// PLV low bit (user-mode access when PLV=3)
        const PLVL = 1 << 2;
        /// PLV high bit (user-mode access when PLV=3)
        const PLVH = 1 << 3;
        /// MAT low bit (memory access type, e.g. coherent cached)
        const MATL = 1 << 4;
        /// MAT high bit (memory access type)
        const MATH = 1 << 5;
        /// Global (ignore ASID in TLB match)
        const G = 1 << 6;
        /// Physical (entry valid for hardware walk)
        const P = 1 << 7;
        /// Writable (software bit; kept in lockstep with D)
        const W = 1 << 8;
        /// Not Readable (reading triggers load page fault)
        const NR = 1 << 61;
        /// No Execute (execution triggers fetch page fault)
        const NX = 1 << 62;
        /// RPLV (privilege-level restriction, high bit)
        const RPLV = 1 << 63;
    }
}

#[cfg(target_arch = "loongarch64")]
/// Coherent Cached MAT encoding = 1 at bits [5:4] (`_CACHE_CC` = `1 << 4` = MATL).
const LA_PTE_MAT_CC: PTEFlags = PTEFlags::MATL;

#[cfg(target_arch = "loongarch64")]
/// Directory (non-leaf) PTE flags for hardware `lddir` / TLB refill.
///
/// Includes coherent cached MAT and user PLV (`PLVL|PLVH`) so hardware walk
/// accepts directory entries (Linux `_PAGE_TABLE` ≈ `P | V | _CACHE_CC | _PAGE_PLV`).
const LA_DIR_PTE_FLAGS: PTEFlags = PTEFlags::P
    .union(PTEFlags::V)
    .union(LA_PTE_MAT_CC);

#[derive(Copy, Clone)]
#[repr(C)]
/// page table entry structure
pub struct PageTableEntry {
    /// bits of page table entry
    pub bits: usize,
}

impl PageTableEntry {
    /// Create a new page table entry
    pub fn new(ppn: PhysPageNum, flags: PTEFlags) -> Self {
        PageTableEntry {
            #[cfg(target_arch = "riscv64")]
            bits: ppn.0 << 10 | flags.bits as usize,
            #[cfg(target_arch = "loongarch64")]
            bits: ppn.0 << 12 | flags.bits,
        }
    }
    /// Create an empty page table entry
    pub fn empty() -> Self {
        PageTableEntry { bits: 0 }
    }
    /// Get the physical page number from the page table entry
    pub fn ppn(&self) -> PhysPageNum {
        #[cfg(target_arch = "riscv64")]
        {
            (self.bits >> 10 & ((1usize << 44) - 1)).into()
        }
        #[cfg(target_arch = "loongarch64")]
        {
            (self.bits >> 12 & ((1usize << 48) - 1)).into()
        }
    }
    /// Get the flags from the page table entry
    pub fn flags(&self) -> PTEFlags {
        #[cfg(target_arch = "riscv64")]
        {
            PTEFlags::from_bits(self.bits as u8).unwrap()
        }
        #[cfg(target_arch = "loongarch64")]
        {
            PTEFlags::from_bits_truncate(self.bits)
        }
    }
    /// Whether this page table entry is valid.
    pub fn is_valid(&self) -> bool {
        (self.flags() & PTEFlags::V) != PTEFlags::empty()
    }
    /// The page pointered by page table entry is readable?
    pub fn readable(&self) -> bool {
        #[cfg(target_arch = "riscv64")]
        {
            (self.flags() & PTEFlags::R) != PTEFlags::empty()
        }
        #[cfg(target_arch = "loongarch64")]
        {
            self.is_valid() && !self.flags().contains(PTEFlags::NR)
        }
    }
    /// The page pointered by page table entry is writable?
    pub fn writable(&self) -> bool {
        #[cfg(target_arch = "riscv64")]
        {
            (self.flags() & PTEFlags::W) != PTEFlags::empty()
        }
        #[cfg(target_arch = "loongarch64")]
        {
            self.flags().contains(PTEFlags::W | PTEFlags::D)
        }
    }
    /// The page is accessible from user mode (U bit on RISC-V, PLV≠0 on LoongArch).
    pub fn user_accessible(&self) -> bool {
        #[cfg(target_arch = "riscv64")]
        {
            (self.flags() & PTEFlags::U) != PTEFlags::empty()
        }
        #[cfg(target_arch = "loongarch64")]
        {
            (self.flags() & (PTEFlags::PLVL | PTEFlags::PLVH)) != PTEFlags::empty()
        }
    }
    /// Mark this page as dirty (LoongArch lazy-write).
    #[cfg(target_arch = "loongarch64")]
    pub fn set_dirty(&mut self) {
        self.bits |= PTEFlags::D.bits();
    }
    /// The page pointered by page table entry is executable?
    pub fn executable(&self) -> bool {
        #[cfg(target_arch = "riscv64")]
        {
            (self.flags() & PTEFlags::X) != PTEFlags::empty()
        }
        #[cfg(target_arch = "loongarch64")]
        {
            self.is_valid() && !self.flags().contains(PTEFlags::NX)
        }
    }
}

/// page table structure
pub struct PageTable {
    root_ppn: PhysPageNum,
    frames: Vec<FrameTracker>,
}

/// Assume that it won't oom when creating/mapping.
impl PageTable {
    /// Create a new page table
    pub fn new() -> Self {
        let frame = frame_alloc().unwrap();
        PageTable {
            root_ppn: frame.ppn,
            frames: vec![frame],
        }
    }
    /// Reconstruct a page table from its root token.
    ///
    /// - RISC-V: `satp` packs Sv39 mode (`8 << 60`) + root PPN; only PPN is used here.
    /// - LoongArch: `token` is PGDL root PPN only; paging is enabled via `CRMD.PG`.
    pub fn from_token(token: usize) -> Self {
        Self {
            #[cfg(target_arch = "riscv64")]
            root_ppn: PhysPageNum::from(token & ((1usize << 44) - 1)),
            #[cfg(target_arch = "loongarch64")]
            root_ppn: PhysPageNum::from(token & ((1usize << 48) - 1)),
            frames: Vec::new(),
        }
    }
    /// Find PageTableEntry by VirtPageNum, create a frame for a 4KB page table if not exist
    fn find_pte_create(&mut self, vpn: VirtPageNum) -> Option<&mut PageTableEntry> {
        let idxs = vpn.indexes();
        let mut ppn = self.root_ppn;
        let mut result: Option<&mut PageTableEntry> = None;
        for (i, idx) in idxs.iter().enumerate() {
            let pte = &mut ppn.get_pte_array()[*idx];
            if i == 2 {
                result = Some(pte);
                break;
            }
            if !pte.is_valid() {
                let frame = frame_alloc().unwrap();
                #[cfg(target_arch = "riscv64")]
                let dir_flags = PTEFlags::V;
                #[cfg(target_arch = "loongarch64")]
                let dir_flags = LA_DIR_PTE_FLAGS;
                *pte = PageTableEntry::new(frame.ppn, dir_flags);
                self.frames.push(frame);
            }
            ppn = pte.ppn();
        }
        result
    }
    /// With skip
    pub(crate) fn find_pte_with_skip(&self, vpn: VirtPageNum) -> Result<&mut PageTableEntry, VirtPageNum> {
        let idxs = vpn.indexes();
        let mut ppn = self.root_ppn;
        for (i, idx) in idxs.iter().enumerate() {
            let pte = &mut ppn.get_pte_array()[*idx];
            if !pte.is_valid() {
                let shift = 18 - i * 9;
                let next_vpn = ((vpn.0 >> shift) + 1) << shift;
                return Err(VirtPageNum(next_vpn));
            }
            if i == 2 {
                return Ok(pte);
            }
            ppn = pte.ppn();
        }
        unreachable!()
    }
    /// Find PageTableEntry by VirtPageNum
    pub(crate) fn find_pte(&self, vpn: VirtPageNum) -> Option<&mut PageTableEntry> {
        let idxs = vpn.indexes();
        let mut ppn = self.root_ppn;
        let mut result: Option<&mut PageTableEntry> = None;
        for (i, idx) in idxs.iter().enumerate() {
            let pte = &mut ppn.get_pte_array()[*idx];
            if i == 2 {
                result = Some(pte);
                break;
            }
            if !pte.is_valid() {
                return None;
            }
            ppn = pte.ppn();
        }
        result
    }
    /// set the map between virtual page number and physical page number
    #[allow(unused)]
    pub fn map(&mut self, vpn: VirtPageNum, ppn: PhysPageNum, flags: PTEFlags) {
        let token = self.token();
        let pte = self.find_pte_create(vpn).unwrap();
        if pte.is_valid() {
            warn!(
                "[page_table] remap vpn=0x{:x} old_ppn=0x{:x} old_flags=0x{:x} -> new_ppn=0x{:x} new_flags=0x{:x}",
                vpn.0,
                pte.ppn().0,
                pte.flags().bits(),
                ppn.0,
                flags.bits(),
            );
            *pte = PageTableEntry::empty();
            flush_vaddr_for(token, VirtAddr::from(vpn.0 << PAGE_SIZE_BITS));
        }
        *pte = PageTableEntry::new(ppn, flags | PTEFlags::V);
        flush_vaddr_local(VirtAddr::from(vpn.0 << PAGE_SIZE_BITS));
    }
    /// remove the map between virtual page number and physical page number
    #[allow(unused)]
    pub fn unmap(&mut self, vpn: VirtPageNum) {
        if let Some(pte) = self.find_pte(vpn) {
            if !pte.is_valid() {
                // warn!("[page_table] unmap vpn=0x{:x} already invalid, skip", vpn.0);
                return;
            }
            *pte = PageTableEntry::empty();
        }
        flush_vaddr_for(self.token(), VirtAddr::from(vpn.0 << PAGE_SIZE_BITS));
    }
    /// With skip
    pub fn unmap_with_skip(&mut self, vpn: VirtPageNum) -> VirtPageNum {
        match self.find_pte_with_skip(vpn) {
            Ok(pte) => {
                *pte = PageTableEntry::empty();
                flush_vaddr_for(self.token(), VirtAddr::from(vpn.0 << PAGE_SIZE_BITS));
                VirtPageNum(vpn.0 + 1)
            }
            Err(next_vpn) => {
                next_vpn
            }
        }
    }
    /// 修改已有映射的 PTE flags（用于 mprotect），保留 V 位和其他位
    pub fn update_flags(&mut self, vpn: VirtPageNum, flags: PTEFlags) {
        let pte = self.find_pte(vpn).unwrap();
        let old_bits = pte.bits;
        assert!(pte.is_valid(), "vpn {:?} is invalid before update_flags", vpn);
        let ppn = pte.ppn();
        *pte = PageTableEntry::new(ppn, flags | PTEFlags::V);
        debug!(
            "[update_flags] vpn=0x{:x} old_pte=0x{:x} new_pte=0x{:x} new_flags={:?}",
            vpn.0, old_bits, pte.bits, flags,
        );
        flush_vaddr_for(self.token(), VirtAddr::from(vpn.0 << PAGE_SIZE_BITS));
    }
    /// 上述的批量修改版本
    /// `preserve_w`: if true, keep each PTE's existing write bits instead of overwriting them.
    pub fn update_flags_range(&mut self, start_vpn: VirtPageNum, end_vpn: VirtPageNum, flags: PTEFlags, preserve_w: bool) {
        for vpn_idx in start_vpn.0..end_vpn.0 {
            let vpn = VirtPageNum(vpn_idx);
            if let Some(pte) = self.find_pte(vpn) {
                if pte.is_valid() &&pte.user_accessible(){
                    let ppn = pte.ppn();
                    let mut final_flags = flags | PTEFlags::V;
                    if preserve_w {
                        #[cfg(target_arch = "riscv64")]
                        {
                            final_flags = (final_flags & !PTEFlags::W) | (pte.flags() & PTEFlags::W);
                        }
                        #[cfg(target_arch = "loongarch64")]
                        {
                            final_flags = (final_flags & !(PTEFlags::W | PTEFlags::D))
                                | (pte.flags() & (PTEFlags::W | PTEFlags::D));
                        }
                    }
                    *pte = PageTableEntry::new(ppn, final_flags);
                }
            }
        }
        flush_all_for(self.token());
    }
    /// get the page table entry from the virtual page number
    pub fn translate(&self, vpn: VirtPageNum) -> Option<PageTableEntry> {
        self.find_pte(vpn).map(|pte| *pte)
    }
    /// get the mutable page table entry from the virtual page number
    pub fn translate_mut(&self, vpn: VirtPageNum) -> Option<&mut PageTableEntry> {
        self.find_pte(vpn)
    }
    /// get the physical address from the virtual address
    pub fn translate_va(&self, va: VirtAddr) -> Option<PhysAddr> {
        self.find_pte(va.clone().floor()).map(|pte| {
            let aligned_pa: PhysAddr = pte.ppn().into();
            let offset = va.page_offset();
            let aligned_pa_usize: usize = aligned_pa.into();
            (aligned_pa_usize + offset).into()
        })
    }
    /// Software page walk for debugging TLB refill / fetch faults (LoongArch only).
    #[allow(unused)]
    #[cfg(target_arch = "loongarch64")]
    pub fn debug_walk(&self, vpn: VirtPageNum) -> alloc::string::String {
        let idxs = vpn.indexes();
        let mut s = alloc::format!(
            "vpn=0x{:x} idx=[{},{},{}]",
            vpn.0, idxs[0], idxs[1], idxs[2],
        );
        let mut ppn = self.root_ppn;
        for (level, &idx) in idxs.iter().enumerate() {
            let pte = ppn.get_pte_array()[idx];
            s.push_str(&alloc::format!(" l{}[{}]={:#x}", level, idx, pte.bits));
            if level == 2 {
                break;
            }
            if !pte.is_valid() {
                s.push_str(" (invalid)");
                break;
            }
            ppn = pte.ppn();
        }
        s
    }

    /// Page table root token for switching / translating.
    ///
    /// - RISC-V: full `satp` (Sv39 mode in `[63:60]`, root PPN below).
    /// - LoongArch: PGDL root PPN only; address-translation mode lives in `CRMD`.
    pub fn token(&self) -> usize {
        #[cfg(target_arch = "riscv64")]
        {
            8usize << 60 | self.root_ppn.0
        }
        #[cfg(target_arch = "loongarch64")]
        {
            self.root_ppn.0
        }
    }
}

#[allow(unused)]
/// Translate a ptr[u8] array through page table and return a reference of T
pub fn translated_ref<T>(token: usize, ptr: *const T) -> &'static T {
    let page_table = PageTable::from_token(token);
    page_table
        .translate_va(VirtAddr::from(ptr as usize))
        .unwrap()
        .get_ref()
}
/// Translate a ptr[u8] array through page table and return a mutable reference of T
pub fn translated_refmut<T>(token: usize, ptr: *mut T) -> &'static mut T {
    let page_table = PageTable::from_token(token);
    let va = ptr as usize;
    page_table
        .translate_va(VirtAddr::from(va))
        .unwrap()
        .get_mut()
}

/// An abstraction over a buffer passed from user space to kernel space
pub struct UserBuffer {
    /// A list of buffers
    pub buffers: Vec<&'static mut [u8]>,
}

impl UserBuffer {
    /// Constuct UserBuffer
    pub fn new(buffers: Vec<&'static mut [u8]>) -> Self {
        Self { buffers }
    }
    /// Wrap a kernel slice. Valid until the returned `UserBuffer` is dropped.
    pub fn from_kernel(buf: &mut [u8]) -> Self {
        let slice = unsafe { core::slice::from_raw_parts_mut(buf.as_mut_ptr(), buf.len()) };
        Self::new(vec![slice])
    }
    /// Get the length of the buffer
    pub fn len(&self) -> usize {
        let mut total: usize = 0;
        for b in self.buffers.iter() {
            total += b.len();
        }
        total
    }
}

impl IntoIterator for UserBuffer {
    type Item = *mut u8;
    type IntoIter = UserBufferIterator;
    fn into_iter(self) -> Self::IntoIter {
        UserBufferIterator {
            buffers: self.buffers,
            current_buffer: 0,
            current_idx: 0,
        }
    }
}

/// An iterator over a UserBuffer
pub struct UserBufferIterator {
    buffers: Vec<&'static mut [u8]>,
    current_buffer: usize,
    current_idx: usize,
}

impl Iterator for UserBufferIterator {
    type Item = *mut u8;
    fn next(&mut self) -> Option<Self::Item> {
        if self.current_buffer >= self.buffers.len() {
            None
        } else {
            let r = &mut self.buffers[self.current_buffer][self.current_idx] as *mut _;
            if self.current_idx + 1 == self.buffers[self.current_buffer].len() {
                self.current_idx = 0;
                self.current_buffer += 1;
            } else {
                self.current_idx += 1;
            }
            Some(r)
        }
    }
}
