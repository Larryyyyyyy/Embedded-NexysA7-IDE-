//! 未完整实现 / stub 类文件系统相关系统调用

use crate::fs::dcache::{ROOT_DENTRY, get_dentry_full_path};
use crate::fs::{DummyFile, EventFd, MOUNT_TABLE, MemFile, MountPoint, OSFile};
use crate::syscall::{analyse_path, errno::*};
use crate::task::{current_process, CAP_SYS_ADMIN, O_PATH_FD_FLAG};
use alloc::string::String;

/// fallocate 系统调用：为文件预分配磁盘空间
pub fn sys_fallocate(fd: usize, mode: usize, offset: isize, len: isize) -> isize {
    trace!("sys_fallocate: fd {}, mode {}, offset {}, len {}", fd, mode, offset, len);
    const FALLOC_FL_KEEP_SIZE: usize = 0x01;
    const FALLOC_FL_PUNCH_HOLE: usize = 0x02;
    const FALLOC_FL_COLLAPSE_RANGE: usize = 0x08;
    const FALLOC_FL_ZERO_RANGE: usize = 0x10;
    const FALLOC_FL_INSERT_RANGE: usize = 0x20;
    // 校验 mode：未知标志返回 EOPNOTSUPP(-95)
    const VALID_MODES: usize = FALLOC_FL_KEEP_SIZE | FALLOC_FL_PUNCH_HOLE
        | FALLOC_FL_COLLAPSE_RANGE | FALLOC_FL_ZERO_RANGE | FALLOC_FL_INSERT_RANGE;
    if mode & !VALID_MODES != 0 {
        return -EINVAL;
    }
    // PUNCH_HOLE 必须配合 KEEP_SIZE
    if (mode & FALLOC_FL_PUNCH_HOLE) != 0 && (mode & FALLOC_FL_KEEP_SIZE) == 0 {
        return -EINVAL;
    }
    // COLLAPSE/ZERO/INSERT 不支持
    if mode & (FALLOC_FL_COLLAPSE_RANGE | FALLOC_FL_ZERO_RANGE | FALLOC_FL_INSERT_RANGE) != 0 {
        return -EOPNOTSUPP;
    }
    // PUNCH_HOLE 不支持
    if mode & FALLOC_FL_PUNCH_HOLE != 0 {
        return -EOPNOTSUPP;
    }

    // 参数范围校验
    if offset < 0 || len <= 0 {
        return -EINVAL;
    }
    // 检查溢出
    if offset.checked_add(len).is_none() {
        return -EFBIG;
    }

    // 校验 fd
    let process = current_process();
    let inner = process.inner_exclusive_access();
    if fd >= inner.fd_table.len() || inner.fd_table[fd].is_none() {
        return -EBADF;
    }
    let file = inner.fd_table[fd].clone().unwrap();
    drop(inner);
    if !file.writable() {
        return -EBADF;
    }
    let inode = match file.as_any().downcast_ref::<OSFile>() {
        Some(inode) => inode,
        None => return -EINVAL,
    };
    if mode & FALLOC_FL_KEEP_SIZE != 0 {
        // KEEP_SIZE：预分配空间但不改变文件大小，不做实际分配
        0
    } else {
        // mode 0：使用 fd 已有的文件句柄扩展文件，确保 fstat/lseek 可见新大小
        let new_size = offset as u64 + len as u64;
        let rc = inode.truncate(new_size);
        if rc != 0 {
            return -ENOSPC;
        }
        0
    }
}
/// fadvise64: 文件访问建议（NOP）
pub fn sys_fadvise64(_fd: usize, _offset: isize, _len: isize, _advice: usize) -> isize {
    trace!("sys_fadvise64: fd={} offset={} len={} advice={}", _fd, _offset, _len, _advice);
    0
}
/// umask 系统调用：设置文件创建权限掩码
pub fn sys_umask(mask: u32) -> isize {
    trace!("sys_umask: Process {} mask 0o{:o}", current_process().getpid(), mask);
    let process = current_process();
    let mut inner = process.inner_exclusive_access();
    let old = inner.cred.umask;
    inner.cred.umask = mask & 0o777;
    old as isize
}
/// eventfd2 系统调用
pub fn sys_eventfd2(initval: usize, flags: usize) -> isize {
    info!("sys_eventfd2: initval {}, flags {:#x}", initval, flags);
    let process = current_process();
    let mut inner = process.inner_exclusive_access();
    let new_fd =  match inner.alloc_fd() {
        Some(fd) => fd,
        None => return -EMFILE,
    };
    const EFD_CLOEXEC: usize = 0x80000;
    const EFD_NONBLOCK: usize = 0x800;
    if flags & EFD_CLOEXEC != 0 {
        inner.fd_flags[new_fd] |= 1; // FD_CLOEXEC
    }
    if flags & EFD_NONBLOCK != 0 {
        inner.fd_flags[new_fd] |= 0x800; // O_NONBLOCK
    }
    inner.fd_table[new_fd] = Some(alloc::sync::Arc::new(EventFd::new(initval as u64)));
    new_fd as isize
}
/// vmsplice 系统调用（stub）
pub fn sys_vmsplice() -> isize {
    trace!("sys_vmsplice: Process {}", current_process().getpid());
    0
}
/// splice 系统调用（stub）
pub fn sys_splice() -> isize {
    trace!("sys_splice: Process {}", current_process().getpid());
    0
}
/// tee 系统调用（stub）
pub fn sys_tee() -> isize {
    trace!("sys_tee: Process {}", current_process().getpid());
    -EINVAL
}
/// memfd_create 系统调用：创建匿名内存文件
pub fn sys_memfd_create(name: *const u8, flags: u32) -> isize {
    trace!("sys_memfd_create: Process {} create memfd", current_process().getpid());
    let process = current_process();
    let mut inner = process.inner_exclusive_access();
    let new_fd =  match inner.alloc_fd() {
        Some(fd) => fd,
        None => return -EMFILE,
    };
    const MFD_CLOEXEC: u32 = 0x0001;
    if flags & MFD_CLOEXEC != 0 {
        inner.fd_flags[new_fd] |= 1; // FD_CLOEXEC
    }
    inner.fd_table[new_fd] = Some(alloc::sync::Arc::new(MemFile::new()));
    // 忽略 name，仅用于调试
    let _ = name;
    new_fd as isize
}
/// ioprio_set 系统调用
pub fn sys_ioprio_set(which: i32, who: i32, ioprio: i32) -> isize {
    trace!("sys_ioprio_set: Process {} which {} who {} ioprio {}", current_process().getpid(), which, who, ioprio);
    const IOPRIO_WHO_PROCESS: i32 = 1;
    const IOPRIO_CLASS_NONE: u16 = 0;
    const IOPRIO_CLASS_RT: u16 = 1;
    const IOPRIO_CLASS_BE: u16 = 2;
    const IOPRIO_CLASS_IDLE: u16 = 3;
    let class = ((ioprio >> 13) & 7) as u16;
    let level = (ioprio & 0x1fff) as u16;
    if level > 7 || class > 3 {
        return -EINVAL;
    }
    if which != IOPRIO_WHO_PROCESS {
        return -EINVAL; // 不支持 PGRP/USER
    }
    let process = current_process();
    // who=0 表示当前进程自身
    if who != 0 && who as usize != process.getpid() {
        return -ESRCH;
    }
    match class {
        IOPRIO_CLASS_NONE => {
            if level != 0 {
                return -EINVAL;
            }
            current_process().inner_exclusive_access().ioprio = IOPRIO_CLASS_NONE;
            0
        }
        IOPRIO_CLASS_RT | IOPRIO_CLASS_BE => {
            if level > 7 {
                return -EINVAL;
            }
            current_process().inner_exclusive_access().ioprio = ioprio as u16;
            0
        }
        IOPRIO_CLASS_IDLE => {
            current_process().inner_exclusive_access().ioprio = IOPRIO_CLASS_IDLE;
            0
        }
        _ => {
            -EINVAL
        }
    }
}
/// ioprio_get 系统调用
pub fn sys_ioprio_get(which: i32, who: i32) -> isize {
    trace!("sys_ioprio_get: Process {} which {} who {}", current_process().getpid(), which, who);
    const IOPRIO_WHO_PROCESS: i32 = 1;
    if which != IOPRIO_WHO_PROCESS {
        return -EINVAL;
    }
    let process = current_process();
    if who != 0 && who as usize != process.getpid() {
        return -ESRCH;
    }
    let inner = process.inner_exclusive_access();
    let val = inner.ioprio as isize;
    trace!("sys_ioprio_get: who={} ioprio={}", who, val);
    val
}
/// perf_event_open 系统调用
pub fn sys_perf_event_open() -> isize {
    trace!("sys_perf_event_open: Process {}", current_process().getpid());
    let process = current_process();
    let mut inner = process.inner_exclusive_access();
    let new_fd =  match inner.alloc_fd() {
        Some(fd) => fd,
        None => return -EMFILE,
    };
    inner.fd_table[new_fd] = Some(alloc::sync::Arc::new(DummyFile::new_readonly()));
    new_fd as isize
}
/// io_uring_setup 系统调用
pub fn sys_io_uring_setup() -> isize {
    trace!("sys_io_uring_setup: Process {}", current_process().getpid());
    let process = current_process();
    let mut inner = process.inner_exclusive_access();
    let new_fd =  match inner.alloc_fd() {
        Some(fd) => fd,
        None => return -EMFILE,
    };
    inner.fd_table[new_fd] = Some(alloc::sync::Arc::new(DummyFile::new_readwrite()));
    new_fd as isize
}
/// open_tree 系统调用
pub fn sys_open_tree() -> isize {
    trace!("sys_open_tree: Process {}", current_process().getpid());
    let process = current_process();
    let mut inner = process.inner_exclusive_access();
    let new_fd =  match inner.alloc_fd() {
        Some(fd) => fd,
        None => return -EMFILE,
    };
    inner.fd_flags[new_fd] |= O_PATH_FD_FLAG;
    inner.fd_table[new_fd] = Some(alloc::sync::Arc::new(DummyFile::new_readonly()));
    new_fd as isize
}
/// fsopen 系统调用（返回普通 fd，非 O_PATH）
pub fn sys_fsopen() -> isize {
    trace!("sys_fsopen: Process {}", current_process().getpid());
    // let process = current_process();
    // let mut inner = process.inner_exclusive_access();
    // let new_fd =  match inner.alloc_fd() {
    //     Some(fd) => fd,
    //     None => return -EMFILE,
    // };
    // inner.fd_table[new_fd] = Some(alloc::sync::Arc::new(crate::fs::DummyFile::new_readonly()));
    // new_fd as isize
    // /usr/bin/mount 考察了fsopen的真实语义，这里返回-ENOSYS让它退化到其它系统调用
    -ENOSYS
}
/// fspick 系统调用（返回普通 fd，非 O_PATH）
pub fn sys_fspick() -> isize {
    trace!("sys_fspick: Process {}", current_process().getpid());
    let process = current_process();
    let mut inner = process.inner_exclusive_access();
    let new_fd =  match inner.alloc_fd() {
        Some(fd) => fd,
        None => return -EMFILE,
    };
    inner.fd_table[new_fd] = Some(alloc::sync::Arc::new(DummyFile::new_readonly()));
    new_fd as isize
}
pub fn sys_mount(source: *const u8, dir: *const u8, fstype: *const u8, flags: usize, _data: *const u8) -> isize {
    trace!("sys_mount: Process {}", current_process().getpid());
    if !current_process().inner_exclusive_access().cred.capable(CAP_SYS_ADMIN) {
        return -EPERM;
    }
    let process = current_process();
    let cwd = {
        let inner = process.inner_exclusive_access();
        get_dentry_full_path(&inner.cwd, &ROOT_DENTRY)
    };

    // 翻译 fstype
    let fstype_str = match process.inner_exclusive_access().memory_set.translated_str(fstype) {
        Ok(s) => s,
        Err(e) => return e,
    };

    // 翻译 target (dir)
    let mut target = match process.inner_exclusive_access().memory_set.translated_str(dir) {
        Ok(s) => s,
        Err(e) => return e,
    };
    if !target.starts_with('/') {
        target = analyse_path(target, cwd);
    }

    // 翻译 source（可以为空，如 proc/sysfs 不需要源设备）
    let source_str = if source.is_null() {
        String::from("none")
    } else {
        match process.inner_exclusive_access().memory_set.translated_str(source) {
            Ok(s) => s,
            Err(_) => String::from("none"),
        }
    };

    // 检查是否已挂载（busybox 兼容：重复 mount 不报错）
    let mut table = MOUNT_TABLE.lock();
    for mp in table.iter() {
        if mp.target == target {
            info!("[mount] target {} already mounted, skip", target);
            return 0;
        }
    }

    info!("[mount] source={} target={} fstype={} flags={:#x}", source_str, target, fstype_str, flags);
    table.push(MountPoint {
        source: source_str,
        target,
        fstype: fstype_str,
        flags,
    });
    0

}

pub fn sys_umount(dir: *const u8, _flags: usize) -> isize {
    trace!("sys_umount: Process {}", current_process().getpid());
    if !current_process().inner_exclusive_access().cred.capable(CAP_SYS_ADMIN) {
        return -EPERM;
    }
    let process = current_process();
    let cwd = {
        let inner = process.inner_exclusive_access();
        get_dentry_full_path(&inner.cwd, &ROOT_DENTRY)
    };

    let mut target = match process.inner_exclusive_access().memory_set.translated_str(dir) {
        Ok(s) => s,
        Err(e) => return e,
    };
    if !target.starts_with('/') {
        target = analyse_path(target, cwd);
    }

    let mut table = MOUNT_TABLE.lock();
    let before = table.len();
    table.retain(|mp| mp.target != target);
    if table.len() == before {
        info!("[umount] target {} not found in mount table", target);
    } else {
        info!("[umount] target {} removed", target);
    }
    0
}

/// sched_getaffinity syscall
pub fn sys_get_mempolicy(_policy: *mut i32, _nmask: *mut usize, _maxnode: usize, _addr: usize, _flags: usize,) -> isize {
    trace!("sys_get_mempolicy: Process {} get memory policy with policy_ptr {:?}, nmask_ptr {:?}, maxnode {}, addr {:#x}, flags {}", current_process().getpid(), _policy, _nmask, _maxnode, _addr, _flags);
    -38
}
pub fn sys_sync() -> isize {
    info!("sys_sync: Process {} flush all dirty buffers", current_process().getpid());
    // let mut fs = EXT4_FS.lock();
    // fs.0.lwext4_buffers_flush_all();
    0
}

pub fn sys_fsync(fd: isize) -> isize {
    info!("sys_fsync: Process {} flush fd = {} back to disk", current_process().getpid(), fd);
    // let process = current_process();
    // let file = {
    //     let inner = process.inner_exclusive_access();
    //     if fd < 0 || fd >= inner.fd_table.len() as isize {
    //         return -EPERM;
    //     }
    //     inner.fd_table[fd as usize].clone()
    // };
    // let mut ret: isize = 0;
    // if let Some(file) = file {
    //     let os_inode = file.as_any().downcast_ref::<OSFile>().unwrap();
    //     let path = dcache::get_dentry_full_path(&os_inode.dentry, &dcache::ROOT_DENTRY);
    //     let cpath = CString::new(path).unwrap();
    //     unsafe {
    //         let _fs_guard = EXT4_FS.lock();
    //         ret = bindings::ext4_cache_flush(cpath.as_ptr()) as isize;
    //     }
    // }
    // ret as isize
    0
}

/// fdatasync syscall：刷文件数据到磁盘（类似 fsync）
pub fn sys_fdatasync(fd: isize) -> isize {
    info!("sys_fdatasync: Process {} flush fd = {} back to disk", current_process().getpid(), fd);
    // let process = current_process();
    // let file = {
    //     let inner = process.inner_exclusive_access();
    //     if fd < 0 || fd >= inner.fd_table.len() as isize {
    //         return -EBADF;
    //     }
    //     inner.fd_table[fd as usize].clone()
    // };
    // let mut ret: isize = 0;
    // if let Some(file) = file {
    //     if let Some(inode) = file.as_any().downcast_ref::<OSFile>() {
    //         let path = dcache::get_dentry_full_path(&inode.dentry, &dcache::ROOT_DENTRY);
    //         let cpath = CString::new(path).unwrap();
    //         unsafe {
    //             let _fs_guard = EXT4_FS.lock();
    //             ret = bindings::ext4_cache_flush(cpath.as_ptr()) as isize;
    //         }
    //     } else if let Some(_dev) = file.as_any().downcast_ref::<DevNull>() {
    //         return -EINVAL;
    //     }
    // }
    // ret as isize
    0
}

/// setxattr syscall：扩展属性不支持，返回 ENOSYS
pub fn sys_setxattr(_path: *const u8, _name: *const u8, _value: *const u8, _size: usize, _flags: usize) -> isize {
    -ENOSYS
}

/// lsetxattr syscall：扩展属性不支持，返回 ENOSYS
pub fn sys_lsetxattr(_path: *const u8, _name: *const u8, _value: *const u8, _size: usize, _flags: usize) -> isize {
    -ENOSYS
}

/// fsetxattr syscall：扩展属性不支持，返回 ENOSYS
pub fn sys_fsetxattr(_fd: isize, _name: *const u8, _value: *const u8, _size: usize, _flags: usize) -> isize {
    -ENOSYS
}
/// flock syscall：文件锁（简单校验，无实际锁支持）
pub fn sys_flock(fd: isize, operation: usize) -> isize {
    info!("sys_flock: Process {} flock with fd {}, operation {}", current_process().getpid(), fd, operation);
    const LOCK_SH: usize = 1;
    const LOCK_EX: usize = 2;
    const LOCK_NB: usize = 4;
    const LOCK_UN: usize = 8;
    let valid_ops = LOCK_SH | LOCK_EX | LOCK_UN | LOCK_NB;
    if operation & !valid_ops != 0 {
        return -EINVAL;
    }
    let process = current_process();
    let inner = process.inner_exclusive_access();
    // EBADF: fd 无效
    if fd < 0 || fd as usize >= inner.fd_table.len() || inner.fd_table[fd as usize].is_none() {
        return -EBADF;
    }
    // 其他情况直接成功（无实际锁实现）
    0
}
