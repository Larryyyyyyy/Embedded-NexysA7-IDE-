//! Address Space [`MemorySet`] management of Process

use super::{frame_alloc, FrameTracker};
use super::{PTEFlags, PageTable, PageTableEntry};
use super::{PhysAddr, PhysPageNum, VirtAddr, VirtPageNum};
use super::{StepByOne, VPNRange};
use crate::config::{PAGE_SIZE, TRAMPOLINE, USER_HEAP_SIZE, USER_MMAP_BASE, USER_MMAP_END};
use crate::fs::OSInode;
#[cfg(target_arch = "riscv64")]
use crate::config::MMIO;
#[cfg(target_arch = "riscv64")]
use crate::mm::runtime_memory_end;
use crate::sync::SpinLock;
use alloc::collections::BTreeMap;
use alloc::sync::Arc;
use alloc::vec::Vec;
use lazy_static::*;
use super::flush_all;
use crate::syscall::errno::*;
use super::flush_vaddr;
#[cfg(target_arch = "loongarch64")]
use core::arch::asm;

#[cfg(target_arch = "riscv64")]
use riscv::register::satp;

#[cfg(target_arch = "riscv64")]
extern "C" {
    fn stext();
    fn etext();
    fn srodata();
    fn erodata();
    fn sdata();
    fn edata();
    fn sbss_with_stack();
    fn ebss();
    fn ekernel();
}
extern "C" {
    fn strampoline();
}

lazy_static! {
    /// The kernel's initial memory mapping(kernel address space)
    pub static ref KERNEL_SPACE: Arc<SpinLock<MemorySet>> =
        Arc::new(SpinLock::new(MemorySet::new_kernel()));
}

/// Kernel page table root (`satp` on RV, PGDL on LA).
pub fn kernel_token() -> usize {
    KERNEL_SPACE.lock().token()
}

/// PT_TLS segment info for glibc TLS setup
#[derive(Clone)]
pub struct TlsInfo {
    /// virtual address of TLS init image (in loaded ELF)
    pub vaddr: usize,
    /// file offset of TLS init data
    pub offset: usize,
    /// size of TLS init data in file
    pub filesz: usize,
    /// total size of TLS data (includes BSS part)
    pub memsz: usize,
    /// alignment requirement
    pub align: usize,
}

/// address space
pub struct MemorySet {
    /// page table
    pub page_table: PageTable,
    /// areas
    pub areas: Vec<MapArea>,
}

impl MemorySet {
    /// Create a new empty `MemorySet`.
    pub fn new_bare() -> Self {
        Self {
            page_table: PageTable::new(),
            areas: Vec::new(),
        }
    }
    /// Page table root (`satp` on RV, PGDL on LA).
    pub fn token(&self) -> usize {
        self.page_table.token()
    }
    /// Translate a user-space byte buffer into kernel-mutable slices.
    /// If a page is not mapped (lazy allocation), it will be allocated on demand.
    /// `mode`: 0=read, 1=write.
    pub fn translated_byte_buffer(&mut self, ptr: *const u8, len: usize, mode: usize) -> Vec<&'static mut [u8]> {
        let mut start = ptr as usize;
        let end = start + len;
        let mut v = Vec::new();
        if ptr.is_null() {
            return Vec::new();
        }
        while start < end {
            let start_va = VirtAddr::from(start);
            let mut vpn = start_va.floor();
            let ppn = loop {
                match self.page_table.translate(vpn) {
                    Some(pte) => {
                        if !pte.is_valid() || !pte.user_accessible() {
                            // 尝试懒分配
                            let is_write = mode == 1;
                            if self.handle_page_fault(start_va, is_write, false).is_ok() {
                                continue; // 重试翻译
                            }
                            return Vec::new();
                        }
                        if mode == 0 && !pte.readable() {
                            return Vec::new();
                        }
                        if mode == 1 && !pte.writable() {
                            // COW: kernel writing to fork-shared page
                            if self.handle_cow_fault(start_va).is_ok() {
                                continue; // retry translation after COW resolved
                            }
                            return Vec::new();
                        }
                        break pte.ppn();
                    }
                    None => {
                        // 尝试懒分配
                        let is_write = mode == 1;
                        if self.handle_page_fault(start_va, is_write, false).is_ok() {
                            continue; // 重试翻译
                        }
                        return Vec::new();
                    }
                }
            };
            vpn.step();
            let mut end_va: VirtAddr = vpn.into();
            end_va = end_va.min(VirtAddr::from(end));
            if end_va.page_offset() == 0 {
                v.push(&mut ppn.get_bytes_array()[start_va.page_offset()..]);
            } else {
                v.push(&mut ppn.get_bytes_array()[start_va.page_offset()..end_va.page_offset()]);
            }
            start = end_va.into();
        }
        v
    }
    /// Translate a user-space null-terminated string into a Rust String.
    /// Returns None if any byte is unmapped or inaccessible.
    pub fn translated_str(&mut self, ptr: *const u8) -> Result<alloc::string::String, isize> {
        if ptr.is_null() {
            return Err(-EFAULT);
        }
        let mut string = alloc::string::String::new();
        let mut pos = ptr as usize;
        let start = pos;
        loop {
            if pos - start >= 4096 {
                return Err(-ENAMETOOLONG);
            }
            let page_offset = pos & (PAGE_SIZE - 1);
            let max_read = (PAGE_SIZE - page_offset).min(4096 - (pos - start));
            let slices = self.translated_byte_buffer(pos as *const u8, max_read, 0);
            if slices.is_empty() {
                return Err(-EFAULT);
            }
            for slice in &slices {
                for &byte in slice.iter() {
                    if byte == 0 {
                        return Ok(string);
                    }
                    string.push(byte as char);
                }
            }
            pos += max_read;
        }
    }
    /// Check if the address range is mapped in any map area
    pub fn is_mapped(&self, start_va: VirtAddr, end_va: VirtAddr) -> bool {
        let start_vpn: VirtPageNum = start_va.floor();
        let end_vpn: VirtPageNum = end_va.ceil();
        self.areas.iter().any(|area| {
            area.vpn_range.get_start() < end_vpn && area.vpn_range.get_end() > start_vpn
        })
    }
    /// Find an area without mapped
    pub fn find_free_area(&self, len: usize) -> usize {
        let page_aligned_len = (len + PAGE_SIZE - 1) & !(PAGE_SIZE - 1);
        let mut candidate = USER_MMAP_BASE;
        let limit = USER_MMAP_END;
        let mut sorted_areas: Vec<_> = self.areas.iter().collect();
        sorted_areas.sort_by_key(|area| area.vpn_range.get_start());
        for area in sorted_areas {
            let area_start_va: usize = VirtAddr::from(area.vpn_range.get_start()).into();
            let area_end_va: usize = VirtAddr::from(area.vpn_range.get_end()).into();
            if area_end_va <= candidate {
                continue;
            }
            if candidate + page_aligned_len <= area_start_va {
                if candidate + page_aligned_len <= limit {
                    return candidate;
                } else {
                    return 0;
                }
            }
            candidate = candidate.max(area_end_va);
        }
        if candidate + page_aligned_len <= limit {
            candidate
        } else {
            0
        }
    }
    /// Insert
    pub fn insert_framed_area(&mut self, start_va: VirtAddr, end_va: VirtAddr, permission: MapPermission) {
        self.push(
            MapArea::new(start_va, end_va, MapType::Framed, permission),
            None,
            0,
        );
    }
    /// Insert shared area (MAP_SHARED)
    pub fn insert_shared_area(&mut self, start_va: VirtAddr, end_va: VirtAddr, permission: MapPermission) {
        self.push(
            MapArea::new(start_va, end_va, MapType::Shared, permission),
            None,
            0,
        );
    }
    /// 将已有的物理帧映射到地址空间（用于 shmat 共享内存）
    /// 通过预填充 data_frames，map_one 会复用已有帧而不是分配新帧
    pub fn map_existing_frames(
        &mut self,
        start_va: VirtAddr,
        end_va: VirtAddr,
        permission: MapPermission,
        frames: Vec<Arc<FrameTracker>>,
    ) {
        let start_vpn: VirtPageNum = start_va.floor();
        let end_vpn: VirtPageNum = end_va.ceil();
        let mut area = MapArea::new(start_va, end_va, MapType::Shared, permission);
        for (i, vpn) in (start_vpn.0..end_vpn.0).enumerate() {
            area.data_frames.insert(VirtPageNum(vpn), frames[i].clone());
        }
        area.map(&mut self.page_table);
        self.areas.push(area);
    }
    /// Remove + Unmap
    /// 加一个参数, 用于决定是否只 unmap 而不 remove
    pub fn remove_framed_area(&mut self, start_va: VirtAddr, end_va: VirtAddr, unmap_only: bool) -> isize {
        let start_vpn: VirtPageNum = start_va.floor();
        let end_vpn: VirtPageNum = end_va.ceil();
        let mut removed = false;
        self.areas.sort_by_key(|area| area.vpn_range.get_start());
        let mut updated_areas = Vec::new();
        for mut area in self.areas.drain(..) {
            let area_start = area.vpn_range.get_start();
            let area_end = area.vpn_range.get_end();
            if area_start >= end_vpn || area_end <= start_vpn {
                updated_areas.push(area);
                continue;
            }
            removed = true;
            let mut right_part = None;
            if area_end > end_vpn {
                right_part = Some(area.split(end_vpn));
            }
            if area_start < start_vpn {
                let mut middle = area.split(start_vpn);
                updated_areas.push(area);
                middle.unmap(&mut self.page_table);
                if unmap_only { updated_areas.push(middle); }
            } else {
                area.unmap(&mut self.page_table);
                if unmap_only { updated_areas.push(area); }
            }
            if let Some(right) = right_part {
                updated_areas.push(right);
            }
        }
        self.areas = updated_areas;
        self.areas.sort_by_key(|area| area.vpn_range.get_start());
        if removed { 0 } else { -1 }
    }
    /// Add a new MapArea into this MemorySet.
    /// Assuming that there are no conflicts in the virtual address
    /// space.
    fn push(&mut self, mut map_area: MapArea, data: Option<&[u8]>, offset: usize) {
        // 检测重叠：在 map 之前检查新 area 是否与已有 area 冲突
        let new_start = map_area.vpn_range.get_start();
        let new_end = map_area.vpn_range.get_end();
        for (i, area) in self.areas.iter().enumerate() {
            let area_start = area.vpn_range.get_start();
            let area_end = area.vpn_range.get_end();
            if area_start < new_end && area_end > new_start {
                info!(
                    "[push] OVERLAP: new area vpn=[0x{:x},0x{:x}) perm=0x{:x} overlaps with existing area[{}] vpn=[0x{:x},0x{:x}) perm=0x{:x}",
                    new_start.0, new_end.0, map_area.map_perm.bits(),
                    i, area_start.0, area_end.0, area.map_perm.bits(),
                );
                // 打印所有已有 areas
                for (j, a) in self.areas.iter().enumerate() {
                    info!(
                        "[push] existing area[{}]: vpn=[0x{:x},0x{:x}) perm=0x{:x} type={:?}",
                        j, a.vpn_range.get_start().0, a.vpn_range.get_end().0, a.map_perm.bits(), a.map_type,
                    );
                }
            }
        }
        if !map_area.is_lazy || data.is_some() {
            map_area.map(&mut self.page_table);
        }
        if let Some(data) = data {
            map_area.copy_data(&mut self.page_table, data, offset);
        }
        self.areas.push(map_area);
    }
    /// 只有 mmap 会调用这个允许懒分配
    pub fn insert_lazy_framed_area(&mut self, start_va: VirtAddr, end_va: VirtAddr, permission: MapPermission) {
        let mut area = MapArea::new(start_va, end_va, MapType::Framed, permission);
        area.is_lazy = true;
        self.push(area, None, 0);
    }
    /// MAP_PRIVATE 文件映射：懒挂 page cache，写时 COW
    pub fn insert_file_private_area(
        &mut self,
        start_va: VirtAddr,
        end_va: VirtAddr,
        permission: MapPermission,
        inode: Arc<OSInode>,
        file_offset: usize,
        len: usize,
    ) {
        let mut area = MapArea::new(
            start_va,
            end_va,
            MapType::FilePrivate {
                inode,
                file_offset,
                len,
            },
            permission,
        );
        area.is_lazy = true;
        self.push(area, None, 0);
    }
    /// 文件 MAP_SHARED：立刻挂 page cache，类型就是 Shared（与匿名共享相同）
    pub fn insert_file_shared_area(
        &mut self,
        start_va: VirtAddr,
        end_va: VirtAddr,
        permission: MapPermission,
        inode: Arc<OSInode>,
        file_offset: usize,
        _len: usize,
    ) -> Result<(), ()> {
        let mut area = MapArea::new(start_va, end_va, MapType::Shared, permission);
        let vpn_start = area.vpn_range.get_start();
        let vpn_end = area.vpn_range.get_end();
        let area_start: VirtAddr = vpn_start.into();
        let file_size = match inode.get_size() {
            Ok(sz) => sz as usize,
            Err(_) => return Err(()),
        };
        let pte_flags = map_permission_to_pte_flags(permission);
        for vpn_idx in vpn_start.0..vpn_end.0 {
            let vpn = VirtPageNum(vpn_idx);
            let page_va: VirtAddr = vpn.into();
            let off_in_map = page_va.0 - area_start.0;
            let file_off = file_offset + off_in_map;
            let frame = if file_off >= file_size {
                Arc::new(frame_alloc().unwrap())
            } else {
                match inode.ensure_cached_page(file_off / PAGE_SIZE) {
                    Some(page) => page.frame.clone(),
                    None => {
                        area.unmap(&mut self.page_table);
                        return Err(());
                    }
                }
            };
            let ppn = frame.ppn;
            area.data_frames.insert(vpn, frame);
            self.page_table.map(vpn, ppn, pte_flags);
        }
        self.areas.push(area);
        Ok(())
    }
    /// 缺页异常统一入口：懒分配 / 文件页挂 cache / COW
    /// `is_write` / `is_execute`：写缺页 / 取指缺页（二者不应同时为 true）
    pub fn handle_page_fault(
        &mut self,
        va: VirtAddr,
        is_write: bool,
        is_execute: bool,
    ) -> Result<(), ()> {
        let vpn = va.floor();
        // 一次性定位 area (不可变引用)，做完权限检查和 COW 判断
        let area_idx = self.areas.iter()
            .position(|a| vpn >= a.vpn_range.get_start() && vpn < a.vpn_range.get_end())
            .ok_or(())?;
        let (need_cow, is_file_private) = {
            let area = &self.areas[area_idx];
            if !area.map_perm.contains(MapPermission::U) {
                return Err(());
            }
            if is_write && !area.map_perm.contains(MapPermission::W) {
                return Err(());
            }
            if is_execute && !area.map_perm.contains(MapPermission::X) {
                return Err(());
            }
            // 普通读缺页需要 R；取指/写各自查 X/W，不再用 else 串起来
            if !is_write && !is_execute && !area.map_perm.contains(MapPermission::R) {
                return Err(());
            }
            let is_file_private = matches!(area.map_type, MapType::FilePrivate { .. });
            // Shared 应已 eager 映射且保留 W，不走 COW；Framed / FilePrivate 已映射且写 → COW
            let need_cow = area.data_frames.contains_key(&vpn)
                && is_write
                && area.map_type != MapType::Shared;
            (need_cow, is_file_private)
        }; // 不可变 borrow 在此结束
        if need_cow {
            return self.handle_cow_fault(va);
        }
        let area = &mut self.areas[area_idx];
        if area.data_frames.contains_key(&vpn) {
            return Err(()); // 已映射但非 COW（例如只读段），不应走到这里
        }
        if is_file_private {
            // 写缺页一次挂好私有可写页，避免先挂 cache 无 W 再二次写 fault
            area.map_file_private_one(&mut self.page_table, vpn, is_write)?;
        } else if matches!(area.map_type, MapType::Shared) {
            return Err(());
        } else {
            area.map_one(&mut self.page_table, vpn);
        }
        flush_vaddr(va);
        Ok(())
    }
    /// Handle COW (Copy-on-Write) page fault.
    ///
    /// Called when a page is valid, user-accessible, in a writable area,
    /// but the PTE has W stripped (COW-shared from fork). Returns Ok(())
    /// if the fault was resolved by allocating+copying or restoring W.
    pub fn handle_cow_fault(&mut self, va: VirtAddr) -> Result<(), ()> {
        let vpn = va.floor();
        let pte = self.page_table.translate(vpn).ok_or(())?;
        if pte.writable() {
            return Err(()); // already writable, not COW
        }
        let ppn = pte.ppn();
        // Check if multiple processes share this frame via Arc
        let is_shared = {
            let area = self.areas.iter().find(|area| {
                vpn >= area.vpn_range.get_start() && vpn < area.vpn_range.get_end()
            }).ok_or(())?;
            if !area.map_perm.contains(MapPermission::W) {
                return Err(()); // area not writable, shouldn't be COW
            }
            // Shared 映射不应进入此处（PTE 始终带 W）
            if area.map_type == MapType::Shared {
                return Err(());
            }
            area.data_frames.get(&vpn)
                .map(|arc| Arc::strong_count(arc) > 1)
                .unwrap_or(false)
        }; // immutable borrow ends here
        if !is_shared {
            // Only this process holds the frame: just restore write bits
            #[cfg(target_arch = "loongarch64")]
            let flags = pte.flags() | PTEFlags::W | PTEFlags::D;
            #[cfg(target_arch = "riscv64")]
            let flags = pte.flags() | PTEFlags::W;
            let pte_mut = self.page_table.find_pte(vpn).ok_or(())?;
            *pte_mut = PageTableEntry::new(ppn, flags);
            flush_vaddr(va);
            return Ok(());
        }
        // Multiple holders (fork COW / file-private → cache): allocate new frame + copy
        let new_frame = frame_alloc().unwrap();
        let new_ppn = new_frame.ppn;
        new_ppn.get_bytes_array().copy_from_slice(ppn.get_bytes_array());
        // Build new PTE with write bits restored
        #[cfg(target_arch = "loongarch64")]
        let flags = pte.flags() | PTEFlags::W | PTEFlags::D;
        #[cfg(target_arch = "riscv64")]
        let flags = pte.flags() | PTEFlags::W;
        let pte_mut = self.page_table.find_pte(vpn).ok_or(())?;
        *pte_mut = PageTableEntry::new(new_ppn, flags);
        // Replace data_frames entry with the new frame; old Arc drop handles dec-ref
        if let Some(area) = self.areas.iter_mut().find(|a| {
            vpn >= a.vpn_range.get_start() && vpn < a.vpn_range.get_end()
        }) {
            if area.data_frames.contains_key(&vpn) {
                area.data_frames.insert(vpn, Arc::new(new_frame));
            }
        }
        flush_vaddr(va);
        Ok(())
    }
    /// Mention that trampoline is not collected by areas.
    pub(crate) fn map_trampoline(&mut self) {
        #[cfg(target_arch = "riscv64")]
        self.page_table.map(
            VirtAddr::from(TRAMPOLINE).into(),
            PhysAddr::from(strampoline as usize).into(),
            PTEFlags::R | PTEFlags::X | PTEFlags::A,
        );
        #[cfg(target_arch = "loongarch64")]
        self.page_table.map(
            VirtAddr::from(TRAMPOLINE).into(),
            PhysAddr::from(strampoline as usize).into(),
            map_permission_to_pte_flags(MapPermission::R | MapPermission::X ),
        );
    }
    /// Without kernel stacks.
    pub fn new_kernel() -> Self {
        #[cfg(target_arch = "loongarch64")]
        {
            // Kernel linear map is provided by DMW; no kernel section mappings in page table.
            return Self::new_bare();
        }
        #[cfg(target_arch = "riscv64")]
        {
        let mut memory_set = Self::new_bare();
        // map trampoline
        memory_set.map_trampoline();
        // map kernel sections
        info!(".text [{:#x}, {:#x})", stext as usize, etext as usize);
        info!(".rodata [{:#x}, {:#x})", srodata as usize, erodata as usize);
        info!(".data [{:#x}, {:#x})", sdata as usize, edata as usize);
        info!(
            ".bss [{:#x}, {:#x})",
            sbss_with_stack as usize, ebss as usize
        );
        info!("mapping .text section");
        memory_set.push(
            MapArea::new(
                (stext as usize).into(),
                (etext as usize).into(),
                MapType::Identical,
                MapPermission::R | MapPermission::X,
            ),
            None,
            0,
        );
        info!("mapping .rodata section");
        memory_set.push(
            MapArea::new(
                (srodata as usize).into(),
                (erodata as usize).into(),
                MapType::Identical,
                MapPermission::R,
            ),
            None,
            0,
        );
        info!("mapping .data section");
        memory_set.push(
            MapArea::new(
                (sdata as usize).into(),
                (edata as usize).into(),
                MapType::Identical,
                MapPermission::R | MapPermission::W,
            ),
            None,
            0,
        );
        info!("mapping .bss section");
        memory_set.push(
            MapArea::new(
                (sbss_with_stack as usize).into(),
                (ebss as usize).into(),
                MapType::Identical,
                MapPermission::R | MapPermission::W,
            ),
            None,
            0,
        );
        info!("mapping physical memory");
        memory_set.push(
            MapArea::new(
                (ekernel as usize).into(),
                runtime_memory_end().into(),
                MapType::Identical,
                MapPermission::R | MapPermission::W,
            ),
            None,
            0,
        );
        info!("mapping memory-mapped registers");
        for pair in MMIO {
            memory_set.push(
                MapArea::new(
                    (*pair).0.into(),
                    ((*pair).0 + (*pair).1).into(),
                    MapType::Identical,
                    MapPermission::R | MapPermission::W,
                ),
                None,
                0,
            );
        }
        info!("mapping finished");
        memory_set
        }
    }

    /// 仅加载 ELF 的 LOAD 段（不设置 trampoline），返回 (max_end_vpn, entry_point, first_load_vaddr, tls_info)
    pub fn load_elf_segments(&mut self, elf_data: &[u8]) -> (VirtPageNum, usize, usize, Option<TlsInfo>) {
        self.load_elf_segments_bias(elf_data, 0)
    }

    /// 同上，但允许指定加载偏移
    pub fn load_elf_segments_bias(&mut self, elf_data: &[u8], load_bias: usize) -> (VirtPageNum, usize, usize, Option<TlsInfo>) {
        info!(
            "[load_elf] begin input_size={} input_align={}",
            elf_data.len(),
            (elf_data.as_ptr() as usize) & 7
        );
        // 零拷贝解析 ELF 要求 buffer 地址满足 ELF 结构体的对齐（8 字节）。
        // include_bytes! 嵌入的数据在 .rodata 中可能未对齐，需要拷贝到堆上。
        let aligned: Vec<u8>;
        let elf_ref = if (elf_data.as_ptr() as usize) & 7 != 0 {
            aligned = elf_data.to_vec();
            aligned.as_slice()
        } else {
            elf_data
        };
        let elf = xmas_elf::ElfFile::new(elf_ref).unwrap();
        info!("[load_elf] ELF header parsed");
        let elf_header = elf.header;
        assert_eq!(elf_header.pt1.magic, [0x7f, 0x45, 0x4c, 0x46], "invalid elf!");
        let ph_count = elf_header.pt2.ph_count();
        let entry_point = elf_header.pt2.entry_point() as usize + load_bias;
        trace!("[load_elf] loading ELF: entry=0x{:x} load_bias=0x{:x} ph_count={} existing_areas={}",
            entry_point, load_bias, ph_count, self.areas.len());
        for (i, area) in self.areas.iter().enumerate() {
            trace!("[load_elf] existing_area[{}]: vpn=[0x{:x},0x{:x}) perm=0x{:x}",
                i, area.vpn_range.get_start().0, area.vpn_range.get_end().0, area.map_perm.bits());
        }
        let mut max_end_vpn = VirtPageNum(0);
        let mut first_load_vaddr: Option<usize> = None;
        let mut tls_info: Option<TlsInfo> = None;
        for i in 0..ph_count {
            let ph = elf.program_header(i).unwrap();
            let ph_type = ph.get_type().unwrap();
            if ph_type == xmas_elf::program::Type::Load {
                let start_va: VirtAddr = ((ph.virtual_addr() as usize) + load_bias).into();
                if first_load_vaddr.is_none() {
                    first_load_vaddr = Some(start_va.0);
                }
                let end_va: VirtAddr = ((ph.virtual_addr() + ph.mem_size()) as usize + load_bias).into();
                let mut map_perm = MapPermission::U;
                let ph_flags = ph.flags();
                if ph_flags.is_read() { map_perm |= MapPermission::R; }
                if ph_flags.is_write() { map_perm |= MapPermission::W; }
                if ph_flags.is_execute() { map_perm |= MapPermission::X; }
                debug!("[load_elf] LOAD va=[0x{:x}, 0x{:x}) raw_flags=0x{:x} r={} w={} x={} map_perm=0x{:x} load_bias=0x{:x}",
                    start_va.0, end_va.0, ph_flags.0, ph_flags.is_read(), ph_flags.is_write(), ph_flags.is_execute(),
                    map_perm.bits(), load_bias);
                let map_area = MapArea::new(start_va, end_va, MapType::Framed, map_perm);
                info!(
                    "[load_elf] LOAD[{}] map begin va=[0x{:x},0x{:x}) file_off=0x{:x} file_size={} mem_size={}",
                    i,
                    start_va.0,
                    end_va.0,
                    ph.offset(),
                    ph.file_size(),
                    ph.mem_size()
                );
                max_end_vpn =  map_area.vpn_range.get_end();
                let aligned_start_va = ((ph.virtual_addr() as usize) + load_bias) & !(PAGE_SIZE - 1);
                let offset = ((ph.virtual_addr() as usize) + load_bias) - aligned_start_va;
                self.push(
                    map_area,
                    Some(&elf.input[ph.offset() as usize..(ph.offset() + ph.file_size()) as usize]),
                    offset,
                );
                info!("[load_elf] LOAD[{}] map complete", i);
            } else if ph_type == xmas_elf::program::Type::Tls {
                tls_info = Some(TlsInfo {
                    vaddr: (ph.virtual_addr() as usize) + load_bias,
                    offset: ph.offset() as usize,
                    filesz: ph.file_size() as usize,
                    memsz: ph.mem_size() as usize,
                    align: ph.align() as usize,
                });
            }
        }
        let entry = elf_header.pt2.entry_point() as usize + load_bias;
        (max_end_vpn, entry, first_load_vaddr.unwrap_or(0), tls_info)
    }

    /// Include sections in elf and trampoline and TrapContext and user stack,
    /// also returns user_sp_base and entry point.
    pub fn from_elf(elf_data: &[u8]) -> (Self, usize, usize, usize, Option<TlsInfo>) {
        let mut memory_set = Self::new_bare();
        memory_set.map_trampoline();
        let (max_end_vpn, entry_point, _, tls_info) = memory_set.load_elf_segments(elf_data);
        let max_end_va: VirtAddr = max_end_vpn.into();
        let mut user_stack_base: usize = max_end_va.into();
        user_stack_base += USER_HEAP_SIZE + PAGE_SIZE;
        (memory_set, user_stack_base, entry_point, max_end_va.0, tls_info)
    }
    /// Create a new address space by copy code&data from a exited process's address space.
    pub fn from_existed_user(user_space: &Self) -> Self {
        let mut memory_set = Self::new_bare();
        // map trampoline
        memory_set.map_trampoline();
        // copy data sections/trap_context/user_stack
        for area in user_space.areas.iter() {
            let mut new_area = MapArea::from_another(area);
            if area.map_type == MapType::Shared {
                // 共享映射：克隆 data_frames 引用，子进程直接指向相同的物理帧
                new_area.data_frames = area.data_frames.clone();
                for vpn in area.vpn_range {
                    if let Some(pte) = user_space.translate(vpn) {
                        let src_ppn = pte.ppn();
                        let pte_flags = map_permission_to_pte_flags(new_area.map_perm);
                        memory_set.page_table.map(vpn, src_ppn, pte_flags);
                    }
                    // 父进程尚未触及的页，子进程也不映射（lazy allocation）
                }
                memory_set.areas.push(new_area);
            } else {
                let writable = area.map_perm.contains(MapPermission::W);
                let has_u = area.map_perm.contains(MapPermission::U);
                for vpn in area.vpn_range {
                    if let Some(src_pte_mut) = user_space.page_table.translate_mut(vpn) {
                        if src_pte_mut.is_valid() {
                            let src_ppn = src_pte_mut.ppn();
                            let src_flags = src_pte_mut.flags();
                            let mut pte_flags = map_permission_to_pte_flags(new_area.map_perm);
                            if writable && !has_u {
                                // Non-U writable (e.g. trap context): deep copy, not COW
                                let new_frame = frame_alloc().unwrap();
                                let new_ppn = new_frame.ppn;
                                new_ppn.get_bytes_array().copy_from_slice(src_ppn.get_bytes_array());
                                memory_set.page_table.map(vpn, new_ppn, pte_flags);
                                new_area.data_frames.insert(vpn, Arc::new(new_frame));
                            } else {
                                if writable {
                                    // COW: strip write bits from child PTE
                                    pte_flags &= !PTEFlags::W;
                                    #[cfg(target_arch = "loongarch64")]
                                    {
                                        pte_flags &= !PTEFlags::D;
                                    }
                                    // Strip write bits from parent PTE (same walk, no separate find_pte)
                                    #[cfg(target_arch = "loongarch64")]
                                    let p_flags = src_flags & !PTEFlags::W & !PTEFlags::D;
                                    #[cfg(target_arch = "riscv64")]
                                    let p_flags = src_flags & !PTEFlags::W;
                                    *src_pte_mut = PageTableEntry::new(src_ppn, p_flags);
                                }
                                memory_set.page_table.map(vpn, src_ppn, pte_flags);
                                if let Some(parent_frame) = area.data_frames.get(&vpn) {
                                    new_area.data_frames.insert(vpn, parent_frame.clone());
                                }
                            }
                        }
                    }
                }
                memory_set.areas.push(new_area);
            }
        }
        flush_all(); // flush parent PTEs whose W bits were just stripped
        memory_set
    }
    /// Append cached interpreter areas to this memory set via COW, applying load_bias.
    ///
    /// Each cached area has its VPN range at bias=0. This method shifts every VPN
    /// by `load_bias / PAGE_SIZE`, shares the physical frames via `Arc` clone (COW),
    /// and strips the W bit for writable user pages so a later write triggers COW fault.
    ///
    /// Returns (max_end_vpn, entry_adjusted, base_adjusted).
    pub fn append_cow_from_cache(
        &mut self,
        cached_ms: &MemorySet,
        load_bias: usize,
        cached_max_end_vpn: VirtPageNum,
        cached_entry: usize,
        cached_base: usize,
    ) -> (VirtPageNum, usize, usize) {
        let bias_pages = VirtPageNum(load_bias / PAGE_SIZE);
        for area in cached_ms.areas.iter() {
            //这里可能会出现一个小问题，就是如果elf损坏，可能会导致解析错误，但是原来也没考虑过
            let shifted_start = area.vpn_range.get_start().0 + bias_pages.0;
            let shifted_end = area.vpn_range.get_end().0 + bias_pages.0;
            let shifted_range = VPNRange::new(
                VirtPageNum::from(shifted_start),
                VirtPageNum::from(shifted_end),
            );
            let mut new_area = MapArea {
                vpn_range: shifted_range,
                data_frames: BTreeMap::new(),
                map_type: area.map_type.clone(),
                map_perm: area.map_perm,
                is_lazy: false,
            };
            for (cached_vpn, frame) in area.data_frames.iter() {
                let target_vpn = VirtPageNum::from(cached_vpn.0 + bias_pages.0);
                let frame_ppn = frame.ppn;
                let mut pte_flags = map_permission_to_pte_flags(area.map_perm);
                let writable = area.map_perm.contains(MapPermission::W);
                //这里是防一手
                let has_u = area.map_perm.contains(MapPermission::U);
                if writable && has_u {
                    pte_flags &= !PTEFlags::W;
                    #[cfg(target_arch = "loongarch64")]
                    {
                        pte_flags &= !PTEFlags::D;
                    }
                }
                self.page_table.map(target_vpn, frame_ppn, pte_flags);
                new_area.data_frames.insert(target_vpn, frame.clone());
            }
            self.areas.push(new_area);
        }
        let max_end_vpn = VirtPageNum::from(cached_max_end_vpn.0 + bias_pages.0);
        let entry_adj = cached_entry + load_bias;
        let base_adj = cached_base + load_bias;
        info!("[append_cow] cached_entry=0x{:x} cached_base=0x{:x} load_bias=0x{:x} -> entry_adj=0x{:x} base_adj=0x{:x}",
            cached_entry, cached_base, load_bias, entry_adj, base_adj);
        (max_end_vpn, entry_adj, base_adj)
    }
    /// Switch to this address space (satp on RV, PGDL/PGDH on LA).
    pub fn activate(&self) {
        let token = self.page_table.token();
        #[cfg(target_arch = "riscv64")]
        satp::write(token);
        #[cfg(target_arch = "loongarch64")]
        unsafe {
            let pgdl = token << crate::config::PAGE_SIZE_BITS;
            asm!(
                "csrwr {pgdl}, 0x19",
                "csrwr {pgdl}, 0x1a",
                pgdl = in(reg) pgdl,
                options(nostack)
            );
        }
        flush_all();
    }
    /// Translate a virtual page number to a page table entry
    pub fn translate(&self, vpn: VirtPageNum) -> Option<PageTableEntry> {
        self.page_table.translate(vpn)
    }

    ///Remove all `MapArea`
    pub fn recycle_data_pages(&mut self) {
        self.areas.clear();
    }

    /// shrink the area to new_end
    pub fn shrink_to(&mut self, start: VirtAddr, new_end: VirtAddr) {
        let start_vpn = start.floor();
        let new_end_vpn = new_end.ceil();
        let mut chain_end_vpn = start_vpn;
        loop {
            let found = self.areas.iter().find(|area| {
                let area_start = area.vpn_range.get_start();
                let area_end = area.vpn_range.get_end();
                area_start <= chain_end_vpn && chain_end_vpn < area_end
            });
            if let Some(area) = found {
                chain_end_vpn = area.vpn_range.get_end();
            } else {
                break;
            }
        }
        if new_end_vpn >= chain_end_vpn {
            return;
        }
        self.areas.retain_mut(|area| {
            let area_start = area.vpn_range.get_start();
            let area_end = area.vpn_range.get_end();
            if area_start >= start_vpn && area_end <= chain_end_vpn {
                if area_start >= new_end_vpn {
                    area.unmap(&mut self.page_table);
                    false 
                } else if area_start < new_end_vpn && area_end > new_end_vpn {
                    area.shrink_to(&mut self.page_table, new_end_vpn);
                    true 
                } else {
                    true 
                }
            } else {
                true 
            }
        });
    }

    /// Grow the heap-like contiguous area starting at `start` up to `new_end`.
    ///
    /// Checks that the newly added VPN range does not overlap any existing
    /// mapping (TLS / mmap / stack, etc.) before allocating pages. Returns
    /// `Err(())` on conflict and leaves the address space unchanged.
    pub fn append_to(&mut self, start: VirtAddr, new_end: VirtAddr) -> Result<(), ()> {
        let mut current_vpn = start.floor();
        let end_vpn = new_end.ceil();
        if current_vpn >= end_vpn {
            return Ok(());
        }
        let mut last_area_idx = None;
        loop {
            let found_idx = self.areas.iter().position(|area| {
                let area_start = area.vpn_range.get_start();
                let area_end = area.vpn_range.get_end();
                area_start <= current_vpn && current_vpn < area_end
            });
            if let Some(idx) = found_idx {
                current_vpn = self.areas[idx].vpn_range.get_end();
                last_area_idx = Some(idx);
            } else {
                break;
            }
        }
        let extend_start = current_vpn;
        if extend_start >= end_vpn {
            return Ok(());
        }
        // 先检查 [extend_start, end_vpn) 是否撞上其它映射，再真正 append
        for (i, area) in self.areas.iter().enumerate() {
            if Some(i) == last_area_idx {
                continue;
            }
            let area_start = area.vpn_range.get_start();
            let area_end = area.vpn_range.get_end();
            if area_start < end_vpn && area_end > extend_start {
                error!(
                    "[brk/append_to] OVERLAP: extend vpn=[0x{:x},0x{:x}) hits area[{}] vpn=[0x{:x},0x{:x}) perm=0x{:x} type={:?}",
                    extend_start.0,
                    end_vpn.0,
                    i,
                    area_start.0,
                    area_end.0,
                    area.map_perm.bits(),
                    area.map_type,
                );
                return Err(());
            }
        }
        if let Some(idx) = last_area_idx {
            self.areas[idx].append_to(&mut self.page_table, end_vpn);
        } else {
            // 意味着还没建堆
            self.push(
                MapArea::new(
                    extend_start.into(),
                    end_vpn.into(),
                    MapType::Framed,
                    MapPermission::R | MapPermission::W | MapPermission::U,
                ),
                None,
                0,
            );
        }
        Ok(())
    }

    /// change perm of selected maparea
    pub fn mprotect(&mut self, addr: usize, len: usize, prot: usize) {
        let mut map_perm = MapPermission::U;
        if prot & 1 == 1 {
            map_perm |= MapPermission::R;
        }
        if prot & 2 == 2 {
            map_perm |= MapPermission::W | MapPermission::R;
        }
        if prot & 4 == 4 {
            map_perm |= MapPermission::X | MapPermission::R;
        }
        let start = VirtAddr(addr);
        let start_page = start.floor();
        let end = VirtAddr(addr + len);
        let end_page = end.ceil();
        let new_pte_flags = map_permission_to_pte_flags(map_perm);
        self.areas.sort_by_key(|area| area.vpn_range.get_start());
        let mut updated_areas = Vec::new();
        for mut area in self.areas.drain(..) {
            let area_start = area.vpn_range.get_start();
            let area_end = area.vpn_range.get_end();
            if area_start >= end_page || area_end <= start_page {
                updated_areas.push(area);
                continue;
            }
            let mut right_part = None;
            if area_end > end_page {
                right_part = Some(area.split(end_page));
            }
            if area_start < start_page {
                let middle = area.split(start_page);
                updated_areas.push(area);
                area = middle;
            }
            if area.map_type == MapType::Framed
                || matches!(area.map_type, MapType::FilePrivate { .. })
            {
                self.page_table.update_flags_range(area.vpn_range.get_start(), area.vpn_range.get_end(), new_pte_flags, map_perm.contains(MapPermission::W) );
            } else if area.map_type == MapType::Shared {
                self.page_table.update_flags_range(area.vpn_range.get_start(), area.vpn_range.get_end(), new_pte_flags, false);
            }
            
            area.map_perm = map_perm;
            updated_areas.push(area);
            if let Some(right) = right_part {
                updated_areas.push(right);
            }
        }
        updated_areas.sort_by_key(|area| area.vpn_range.get_start());
        for area in updated_areas {
            if let Some(last) = self.areas.last_mut() {
                // FilePrivate 不合并（PartialEq 恒 false）；其它类型按标签合并
                let can_merge = last.vpn_range.get_end() == area.vpn_range.get_start()
                    && last.map_perm == area.map_perm
                    && last.map_type == area.map_type;
                if can_merge {
                    last.vpn_range = VPNRange::new(last.vpn_range.get_start(), area.vpn_range.get_end());
                    for (vpn, frame) in area.data_frames {
                        last.data_frames.insert(vpn, frame);
                    }
                } else {
                    self.areas.push(area);
                }
            } else {
                self.areas.push(area);
            }
        }
        flush_all();
    }
}

pub struct MapArea {
    pub vpn_range: VPNRange,
    pub data_frames: BTreeMap<VirtPageNum, Arc<FrameTracker>>,
    pub map_type: MapType,
    pub map_perm: MapPermission,
    pub is_lazy: bool,
}

impl MapArea {
    pub fn new(
        start_va: VirtAddr,
        end_va: VirtAddr,
        map_type: MapType,
        map_perm: MapPermission,
    ) -> Self {
        let start_vpn: VirtPageNum = start_va.floor();
        let end_vpn: VirtPageNum = end_va.ceil();
        Self {
            vpn_range: VPNRange::new(start_vpn, end_vpn),
            data_frames: BTreeMap::new(),
            map_type,
            map_perm,
            is_lazy: false,
        }
    }
    pub fn from_another(another: &Self) -> Self {
        Self {
            vpn_range: VPNRange::new(another.vpn_range.get_start(), another.vpn_range.get_end()),
            data_frames: BTreeMap::new(),
            map_type: another.map_type.clone(),
            map_perm: another.map_perm,
            is_lazy: another.is_lazy,
        }
    }
    pub fn map_one(&mut self, page_table: &mut PageTable, vpn: VirtPageNum) {
        let ppn: PhysPageNum;
        match &self.map_type {
            MapType::Identical => {
                ppn = PhysPageNum(vpn.0);
            }
            MapType::Framed => {
                let frame = frame_alloc().unwrap();
                ppn = frame.ppn;
                self.data_frames.insert(vpn, Arc::new(frame));
            }
            MapType::Shared => {
                if let Some(frame) = self.data_frames.get(&vpn) {
                    ppn = frame.ppn;
                } else {
                    let frame = frame_alloc().unwrap();
                    ppn = frame.ppn;
                    self.data_frames.insert(vpn, Arc::new(frame));
                }
            }
            MapType::FilePrivate { .. } => {
                let _ = self.map_file_private_one(page_table, vpn, false);
                return;
            }
        }
        let pte_flags = map_permission_to_pte_flags(self.map_perm);
        page_table.map(vpn, ppn, pte_flags);
        // 调试：立即验证 PTE 是否正确（排查 data segment W bit 丢失问题）
        #[cfg(target_arch = "riscv64")]
        if let Some(actual_pte) = page_table.translate(vpn) {
            let expected_flags = (pte_flags | PTEFlags::V).bits();
            let actual_flags = (actual_pte.bits & 0xFF) as u8;
            if actual_flags != expected_flags && actual_flags != (expected_flags | PTEFlags::A.bits()) {
                error!("[map_one BUG] vpn=0x{:x} map_perm=0x{:x} pte_flags=0x{:x} expected=0x{:x} actual_pte=0x{:x} actual_flags=0x{:x}",
                    vpn.0, self.map_perm.bits(), pte_flags.bits(), expected_flags, actual_pte.bits, actual_flags);
            }
        }
    }
    /// FilePrivate 缺页：读挂 cache（无 W）；写则一次复制到私有可写页，避免二次 fault
    pub fn map_file_private_one(
        &mut self,
        page_table: &mut PageTable,
        vpn: VirtPageNum,
        is_write: bool,
    ) -> Result<(), ()> {
        let (inode, file_offset, map_len) = match &self.map_type {
            MapType::FilePrivate {
                inode,
                file_offset,
                len,
            } => (inode.clone(), *file_offset, *len),
            _ => return Err(()),
        };
        if self.data_frames.contains_key(&vpn) {
            return Err(());
        }
        let area_start: VirtAddr = self.vpn_range.get_start().into();
        let page_va: VirtAddr = vpn.into();
        let off_in_map = page_va.0.checked_sub(area_start.0).ok_or(())?;
        if off_in_map >= map_len {
            return Err(());
        }
        let file_off = file_offset + off_in_map;
        let file_size = inode.get_size().map_err(|_| ())? as usize;

        let mut pte_flags = map_permission_to_pte_flags(self.map_perm);
        let frame = if file_off >= file_size {
            // EOF 外：零页；写则直接带 W
            let f = Arc::new(frame_alloc().unwrap());
            if !is_write {
                pte_flags &= !PTEFlags::W;
                #[cfg(target_arch = "loongarch64")]
                {
                    pte_flags &= !PTEFlags::D;
                }
            }
            f
        } else {
            let cached = inode
                .ensure_cached_page(file_off / PAGE_SIZE)
                .ok_or(())?
                .frame
                .clone();
            if is_write {
                // 写：立刻 COW，不把 cache 页挂成可写
                let new_frame = frame_alloc().unwrap();
                new_frame
                    .ppn
                    .get_bytes_array()
                    .copy_from_slice(cached.ppn.get_bytes_array());
                Arc::new(new_frame)
            } else {
                pte_flags &= !PTEFlags::W;
                #[cfg(target_arch = "loongarch64")]
                {
                    pte_flags &= !PTEFlags::D;
                }
                cached
            }
        };

        let ppn = frame.ppn;
        self.data_frames.insert(vpn, frame);
        page_table.map(vpn, ppn, pte_flags);
        Ok(())
    }
    pub fn unmap_one(&mut self, page_table: &mut PageTable, vpn: VirtPageNum) -> VirtPageNum {
        self.data_frames.remove(&vpn);
        page_table.unmap_with_skip(vpn)
    }
    pub fn map(&mut self, page_table: &mut PageTable) {
        let total_pages = self.vpn_range.get_end().0 - self.vpn_range.get_start().0;
        for (index, vpn) in self.vpn_range.into_iter().enumerate() {
            self.map_one(page_table, vpn);
            if self.map_type == MapType::Framed
                && total_pages > 2048
                && (index + 1) % 2048 == 0
            {
                info!(
                    "[map] framed progress pages={}/{}",
                    index + 1,
                    total_pages
                );
            }
        }
    }
    pub fn unmap(&mut self, page_table: &mut PageTable) {
        let mut current_vpn = self.vpn_range.get_start();
        let end_vpn = self.vpn_range.get_end();
        while current_vpn < end_vpn {
            current_vpn = self.unmap_one(page_table, current_vpn);
        }
    }
    pub fn shrink_to(&mut self, page_table: &mut PageTable, new_end: VirtPageNum) {
        for vpn in VPNRange::new(new_end, self.vpn_range.get_end()) {
            self.unmap_one(page_table, vpn);
        }
        self.vpn_range = VPNRange::new(self.vpn_range.get_start(), new_end);
    }
    pub fn append_to(&mut self, page_table: &mut PageTable, new_end: VirtPageNum) {
        for vpn in VPNRange::new(self.vpn_range.get_end(), new_end) {
            self.map_one(page_table, vpn)
        }
        self.vpn_range = VPNRange::new(self.vpn_range.get_start(), new_end);
    }
    /// data: start-aligned but maybe with shorter length
    /// assume that all frames were cleared before
    pub fn copy_data(&mut self, page_table: &mut PageTable, data: &[u8], offset: usize) {
        assert!(matches!(self.map_type, MapType::Framed | MapType::Shared));
        let mut start: usize = 0;
        let mut current_vpn = self.vpn_range.get_start();
        let first_page_len = (PAGE_SIZE - offset).min(data.len());
        let dst = &mut page_table.translate(current_vpn).unwrap().ppn().get_bytes_array()
            [offset..offset + first_page_len];
        dst.copy_from_slice(&data[0..first_page_len]);
        start += first_page_len;
        current_vpn.step();
        let len = data.len();
        loop {
            let src = &data[start..len.min(start + PAGE_SIZE)];
            let dst = &mut page_table
                .translate(current_vpn)
                .unwrap()
                .ppn()
                .get_bytes_array()[..src.len()];
            dst.copy_from_slice(src);
            start += PAGE_SIZE;
            if start >= len {
                break;
            }
            current_vpn.step();
        }
    }
    pub fn split(&mut self, split_vpn: VirtPageNum) -> Self {
        let old_start = self.vpn_range.get_start();
        let old_end = self.vpn_range.get_end();
        let left_bytes = (split_vpn.0 - old_start.0) * PAGE_SIZE;
        let new_range = VPNRange::new(split_vpn, old_end);
        self.vpn_range = VPNRange::new(old_start, split_vpn);
        let new_data_frames = self.data_frames.split_off(&split_vpn);

        let mut right_map_type = self.map_type.clone();
        if let MapType::FilePrivate { ref mut len, .. } = self.map_type {
            *len = left_bytes.min(*len);
        }
        if let MapType::FilePrivate {
            ref mut file_offset,
            ref mut len,
            ..
        } = right_map_type
        {
            let advance = left_bytes.min(*len);
            *file_offset += advance;
            *len -= advance;
        }

        Self {
            vpn_range: new_range,
            data_frames: new_data_frames,
            map_type: right_map_type,
            map_perm: self.map_perm,
            is_lazy: self.is_lazy,
        }
    }
}

/// 映射类型。FilePrivate 携带文件元数据；文件 MAP_SHARED 建成后就是 Shared。
#[derive(Clone)]
pub enum MapType {
    Identical,
    Framed,
    Shared,
    /// MAP_PRIVATE 文件：懒挂 page cache，写 COW，不回写文件
    FilePrivate {
        inode: Arc<OSInode>,
        file_offset: usize,
        len: usize,
    },
}

impl PartialEq for MapType {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (MapType::Identical, MapType::Identical)
            | (MapType::Framed, MapType::Framed)
            | (MapType::Shared, MapType::Shared) => true,
            // 不合并 FilePrivate（offset/len 语义）
            (MapType::FilePrivate { .. }, MapType::FilePrivate { .. }) => false,
            _ => false,
        }
    }
}

impl core::fmt::Debug for MapType {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            MapType::Identical => write!(f, "Identical"),
            MapType::Framed => write!(f, "Framed"),
            MapType::Shared => write!(f, "Shared"),
            MapType::FilePrivate {
                inode,
                file_offset,
                len,
            } => write!(
                f,
                "FilePrivate {{ ino={}, off=0x{:x}, len=0x{:x} }}",
                inode.get_inode(),
                file_offset,
                len
            ),
        }
    }
}

bitflags! {
    /// map permission corresponding to that in pte: `R W X U`
    pub struct MapPermission: u8 {
        ///Readable
        const R = 1 << 1;
        ///Writable
        const W = 1 << 2;
        ///Excutable
        const X = 1 << 3;
        ///Accessible in U mode
        const U = 1 << 4;
    }
}

/// Map [`MapPermission`] to architecture PTE attribute bits (without `V`).
pub fn map_permission_to_pte_flags(perm: MapPermission) -> PTEFlags {
    #[cfg(target_arch = "riscv64")]
    {
        let mut flags = PTEFlags::from_bits(perm.bits).unwrap() | PTEFlags::A;
        if perm.contains(MapPermission::W) {
            flags |= PTEFlags::D;
        }
        flags
    }
    #[cfg(target_arch = "loongarch64")]
    {
        let mut flags = PTEFlags::P | PTEFlags::MATL; // _CACHE_CC (1 << 4)
        if perm.contains(MapPermission::U) {
            flags |= PTEFlags::PLVL | PTEFlags::PLVH;
        }
        if perm.contains(MapPermission::W) {
            flags |= PTEFlags::W | PTEFlags::D;
        }
        if !perm.contains(MapPermission::R) {
            flags |= PTEFlags::NR;
        }
        if !perm.contains(MapPermission::X) {
            flags |= PTEFlags::NX;
        }
        flags
    }
}

/// test map function in page table
#[cfg(target_arch = "riscv64")]
#[allow(unused)]
pub fn remap_test() {
    let mut kernel_space = KERNEL_SPACE.lock();
    let mid_text: VirtAddr = ((stext as usize + etext as usize) / 2).into();
    let mid_rodata: VirtAddr = ((srodata as usize + erodata as usize) / 2).into();
    let mid_data: VirtAddr = ((sdata as usize + edata as usize) / 2).into();
    assert!(!kernel_space
        .page_table
        .translate(mid_text.floor())
        .unwrap()
        .writable(),);
    assert!(!kernel_space
        .page_table
        .translate(mid_rodata.floor())
        .unwrap()
        .writable(),);
    assert!(!kernel_space
        .page_table
        .translate(mid_data.floor())
        .unwrap()
        .executable(),);
    // println!("remap_test passed!");
}
