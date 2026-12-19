//! Implementation of memory management related syscalls

use crate::config::PAGE_SIZE;
use crate::fs::OSFile;
use crate::mm::{MapPermission, VirtAddr};
use crate::task::{current_process, current_task, O_PATH_FD_FLAG};
use crate::syscall::errno::*;
use lwext4_rust::file::InodeTypes;

/// Brk
pub fn sys_brk(new_brk: usize) -> isize {
    info!("sys_brk: pid={} brk=0x{:x}", current_process().getpid(), new_brk);
    current_task().unwrap().process.upgrade().unwrap().change_brk(new_brk)
}
pub fn sys_mmap(mut start: usize, len: usize, prot: usize, flags: isize, fd: isize, offset: usize) -> isize {
    info!("sys_mmap: pid={} start=0x{:x} len=0x{:x} prot={} flags=0x{:x} fd={} offset=0x{:x}", current_process().getpid(), start, len, prot, flags, fd, offset);
    let is_anon = (flags & 0x20) != 0;
    let is_fixed = (flags & 0x10) != 0;
    if !is_anon {
        debug!("[sys_mmap] file-backed mmap: start=0x{:x} len=0x{:x} offset=0x{:x} prot={} fixed={}",
            start, len, offset, prot, is_fixed);
    }
    if start % PAGE_SIZE != 0 {
        return -EINVAL;
    }
    // 文件偏移必须页对齐（与 Linux 一致）
    if !is_anon && offset % PAGE_SIZE != 0 {
        return -EINVAL;
    }
    // 地址溢出或超出用户空间
    if start.checked_add(len).is_none() {
        return -ENOMEM;
    }
    // PROT_NONE (prot=0) 仅对 MAP_ANONYMOUS 合法，用于创建 guard page
    if prot & !0x7 != 0 {
        return -EPERM;
    }
    let mut permission = MapPermission::U;
    if prot & 0x1 != 0 { permission |= MapPermission::R; }
    if prot & 0x2 != 0 { permission |= MapPermission::W | MapPermission::R; }
    if prot & 0x4 != 0 { permission |= MapPermission::X | MapPermission::R; }
    if len == 0 {
        return -EINVAL;
    }
    let len = match len.checked_add(PAGE_SIZE - 1) {
        Some(value) => value & !(PAGE_SIZE - 1),
        None => return -ENOMEM,
    };
    // 限制单次 mmap 大小：最多 512MB
    if len > 0x20000000 {
        debug!("[sys_mmap] rejecting huge mmap: len=0x{:x} > 512MB", len);
        return -ENOMEM;
    }
    let process = current_process();
    let map_fixed = (flags & 0x10) != 0;
    let map_shared = (flags & 0x01) != 0;
    let is_anonymous = (flags & 0x20) != 0;

    if is_anonymous {
        let (new_start, okay) = process.mmap(start, len, permission, map_fixed, map_shared);
        if okay == -1 {
            return -EPERM;
        }
        return new_start as isize;
    }

    // 文件映射：PRIVATE 懒挂 cache；SHARED 立刻挂同一 cache 页
    // 仅允许普通文件；拒绝 O_PATH / 目录 / 符号链接 / 其它非正规类型
    let inode = {
        let inner = process.inner_exclusive_access();
        if fd < 0 || fd as usize >= inner.fd_table.len() {
            return -EBADF;
        }
        let fd_u = fd as usize;
        if fd_u < inner.fd_flags.len() && (inner.fd_flags[fd_u] & O_PATH_FD_FLAG) != 0 {
            return -EBADF;
        }
        let file = match inner.fd_table[fd_u].clone() {
            Some(file) => file,
            None => return -EBADF,
        };
        let os_file = match file.as_any().downcast_ref::<OSFile>() {
            Some(os_file) => os_file,
            None => return -ENODEV,
        };
        match os_file.inode.get_file_type() {
            Ok(InodeTypes::EXT4_INODE_MODE_FILE) => {}
            Ok(InodeTypes::EXT4_INODE_MODE_DIRECTORY)
            | Ok(InodeTypes::EXT4_INODE_MODE_SOFTLINK)
            | Ok(_) => return -ENODEV,
            Err(_) => return -ENODEV,
        }
        os_file.inode.clone()
    };
    let (new_start, okay) = process.mmap_file(
        start,
        len,
        permission,
        map_fixed,
        map_shared,
        inode,
        offset,
    );
    if okay == -1 {
        return -EPERM;
    }
    start = new_start;
    debug!(
        "[sys_mmap] file-backed done: start=0x{:x} len=0x{:x} offset=0x{:x} shared={}",
        start, len, offset, map_shared
    );
    start as isize
}

/// Implement munmap.
pub fn sys_munmap(start: usize, len: usize) -> isize {
    info!("sys_munmap: Process {} munmap with start {:#x}, len {}", current_process().getpid(), start, len);
    if start % PAGE_SIZE != 0 || len == 0 {
        return -EINVAL;
    }
    let start_va = VirtAddr::from(start);
    let end = match start.checked_add(len) {
        Some(end) => end,
        None => return -EINVAL,
    };
    let end_va = VirtAddr::from(end);
    let process = current_task().unwrap().process.upgrade().unwrap();
    let rc = process.munmap(start_va, end_va, false);
    rc
}
/// mprotect syscall
pub fn sys_mprotect(addr: usize, len: usize, prot: usize) -> isize {
    trace!("sys_mprotect: Process {} mprotect memory region with addr {:#x}, len {:#x}, prot {}", current_process().getpid(), addr, len, prot);
    if addr & (PAGE_SIZE - 1) != 0 {
        return -EINVAL;
    }
    let process = current_process();
    let mut inner = process.inner_exclusive_access();
    inner.memory_set.mprotect(addr, len, prot);
    0
}

/// mincore: 检查内存页是否在 RAM 中（无 swap，始终为 1）
pub fn sys_mincore(addr: usize, len: usize, vec: *mut u8) -> isize {
    trace!("sys_mincore: addr={:#x} len={}", addr, len);
    if addr > 0x7FFF_FFFF_FFFF || len == 0 || addr.checked_add(len).is_none() || addr + len > 0x8000_0000_0000 {
        return if addr == 0 || len == 0 { -22 } else { -14 };
    }
    let pages = (len + PAGE_SIZE - 1) / PAGE_SIZE;
    let process = current_process();
    let mut inner = process.inner_exclusive_access();
    let bufs = inner.memory_set.translated_byte_buffer(vec, pages, 0);
    for buf in bufs { buf.fill(1); }
    0
}
/// madvise 系统调用：给内核内存使用建议
pub fn sys_madvise(addr: usize, len: usize, advice: usize) -> isize {
    info!("sys_madvise: Process {} addr 0x{:#x} len 0x{:#x} advice {}", current_process().getpid(), addr, len, advice);
    const MADV_DONTNEED: usize = 4;
    // advice 合法范围：0-21（Linux 5.x），最大到 MADV_COLLAPSE=25（Linux 6.x+）
    if advice > 25 {
        return -EINVAL;
    }
    if addr % PAGE_SIZE != 0 || len == 0 {
        return -EINVAL;
    }
    if advice == MADV_DONTNEED {
        let end = match addr.checked_add(len) {
            Some(end) => end,
            None => return -EINVAL,
        };
        let start_va = VirtAddr::from(addr);
        let end_va = VirtAddr::from(end);
        let process = current_task().unwrap().process.upgrade().unwrap();
        let rc = process.munmap(start_va, end_va, true);
        rc
    }
    else {
        0
    }
}
/// msync stub
pub fn sys_msync(_addr: usize, _len: usize, _flags: usize) -> isize {
    trace!("sys_msync: Process {} addr {} len {} flags {}", current_process().getpid(), _addr, _len, _flags);
    0
}
/// mlock: 锁定内存区域（无 swap，基本 NOP）
pub fn sys_mlock(addr: usize, len: usize) -> isize {
    trace!("sys_mlock: addr={:#x} len={}", addr, len);
    if len == 0 {
        return -EINVAL;
    }
    // 检查地址是否在用户空间内（RISC-V: 用户空间 < 0x8000_0000_0000）
    if addr > 0x7FFF_FFFF_FFFF || addr.checked_add(len).is_none() || addr + len > 0x8000_0000_0000 {
        return -EFAULT;
    }
    // 无 swap —— 内存始终在 RAM 中，直接成功
    0
}
/// munlock: 解锁内存区域
pub fn sys_munlock(addr: usize, len: usize) -> isize {
    trace!("sys_munlock: addr={:#x} len={}", addr, len);
    if len == 0 {
        return -EINVAL;
    }
    if addr > 0x7FFF_FFFF_FFFF || addr.checked_add(len).is_none() || addr + len > 0x8000_0000_0000 {
        return -EFAULT;
    }
    0
}
/// mlock2: 带 flags 的锁内存（无 swap，NOP）
pub fn sys_mlock2(addr: usize, len: usize, _flags: usize) -> isize {
    trace!("sys_mlock2: addr={:#x} len={} flags={}", addr, len, _flags);
    if len == 0 { return -EINVAL; }
    if addr > 0x7FFF_FFFF_FFFF || addr.checked_add(len).is_none() || addr + len > 0x8000_0000_0000 {
        return -EFAULT;
    }
    0
}
/// mlockall: 锁定进程所有内存页
pub fn sys_mlockall(_flags: usize) -> isize {
    trace!("sys_mlockall: flags={}", _flags);
    0
}
/// membarrier 系统调用：单核系统无需内存屏障同步
pub fn sys_membarrier(_cmd: usize, _flags: usize, _cpu_id: i32) -> isize {
    trace!("sys_membarrier: Process {}", current_process().getpid());
    0
}
/// userfaultfd 系统调用
pub fn sys_userfaultfd() -> isize {
    trace!("sys_userfaultfd: Process {}", current_process().getpid());
    let process = current_process();
    let mut inner = process.inner_exclusive_access();
    let new_fd =  match inner.alloc_fd() {
        Some(fd) => fd,
        None => return -EMFILE,
    };
    inner.fd_table[new_fd] = Some(alloc::sync::Arc::new(crate::fs::DummyFile::new_readwrite()));
    new_fd as isize
}
/// mremap stub：不支持内存重映射
pub fn sys_mremap(_old_addr: usize, _old_size: usize, _new_size: usize, _flags: usize, _new_addr: usize) -> isize {
    trace!("sys_mermap: Process {}", current_process().getpid());
    -38 // ENOSYS
}
