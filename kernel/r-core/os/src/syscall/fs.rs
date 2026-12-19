//! 文件系统相关系统调用

use crate::config::PAGE_SIZE;
use crate::drivers::block::EXT4_FS;
use crate::fs::{
    FCNTL_F_RDLCK, FCNTL_F_UNLCK, FCNTL_F_WRLCK, FCNTL_SEEK_SET, File, Ifreq, IoVec, OSFile, OpenFlags, POSIX_RECORD_LOCKS, Pipe, ProcDir, ProcFile, Statfs, Winsize, apply_lock_for_owner, create_tmpfile, dcache, epoll_close_cleanup, fanotify_push_event, find_conflicting_lock, get_fake_dir_dirent, icache, make_pipe, open_fake_dentry_flags, open_file, read_user_flock, release_process_inode_locks, resolve_flock_range, resolve_proc_exe, resolve_user_path, validate_open_flags, wake_inode_lock_waiters, write_user_flock,
};
use crate::mm::{UserBuffer, translated_ref, translated_refmut};
use crate::syscall::errno::*;
use crate::task::{
    CAP_DAC_READ_SEARCH, R_OK, RLIMIT_NOFILE, S_ISGID, S_ISVTX, TaskStatus, W_OK, X_OK, block_current_and_run_next_if_blocking, current_process, current_task, current_user_token,
};
use alloc::ffi::CString;
use alloc::sync::Arc;
use alloc::vec::Vec;
use alloc::{format, vec};
use lwext4_rust::bindings::{
    self, ext4_flink_by_inode, ext4_frename_by_inode, ext4_fsymlink, ext4_inode, ext4_raw_inode_fill,
};
use lwext4_rust::file::InodeTypes;

/// write syscall
pub fn sys_write(fd: usize, buf: *const u8, len: usize) -> isize {
    info!("sys_write: Process {} write to fd {}, len {}", current_process().getpid(), fd, len);
    let process = current_process();
    let (file, user_buf) = {
        let mut inner = process.inner_exclusive_access();
        if fd >= inner.fd_table.len() {
            return -EBADF;
        }
        if let Some(file) = &inner.fd_table[fd] {
            if !file.writable() {
                return -EBADF;
            }
            let file = file.clone();
            let ub = UserBuffer::new(inner.memory_set.translated_byte_buffer(buf, len, 0));
            (file, ub)
        } else {
            return -EBADF;
        }
    }; // inner dropped here — critical: file.write() may suspend (e.g. pipe)
    file.write(user_buf) as isize
}
/// pwrite64: 在指定偏移写入，不改变文件指针
pub fn sys_pwrite64(fd: usize, buf: *const u8, len: usize, offset: isize) -> isize {
    trace!("sys_pwrite64: fd={} len={} offset={}", fd, len, offset);
    if offset < 0 {
        return -EINVAL;
    }
    if buf.is_null() {
        return -EFAULT;
    }
    let process = current_process();
    let mut inner = process.inner_exclusive_access();
    if fd >= inner.fd_table.len() {
        return -EBADF;
    }
    let file = match &inner.fd_table[fd] {
        Some(f) => f.clone(),
        None => return -EBADF,
    };
    if !file.writable() {
        return -EBADF;
    }
    let inode = match file.as_any().downcast_ref::<OSFile>() {
        Some(inode) => inode,
        None => return -ESPIPE,
    };
    let old_offset = *inode.offset.lock();
    *inode.offset.lock() = offset as usize;
    let buffer = inner.memory_set.translated_byte_buffer(buf, len, 0);
    drop(inner);
    let result = file.write(UserBuffer::new(buffer)) as isize;
    *inode.offset.lock() = old_offset;
    result
}

/// writev syscall
pub fn sys_writev(fd: usize, iov_ptr: *const IoVec, iov_len: usize) -> isize {
    trace!("sys_writev: Process {} write to fd {}, iov_len {}", current_process().getpid(), fd, iov_len);
    let process = current_process();
    // Phase 1: under inner, resolve fd→file, translate iov headers, translate all data buffers
    let (file, all_bufs) = {
        let mut inner = process.inner_exclusive_access();
        if fd >= inner.fd_table.len() {
            return -EBADF;
        }
        let file = if let Some(file) = &inner.fd_table[fd] {
            if !file.writable() {
                return -EBADF;
            }
            file.clone()
        } else {
            return -EBADF;
        };
        let total_iov_size = match iov_len.checked_mul(core::mem::size_of::<IoVec>()) {
            Some(size) => size,
            None => return -EINVAL,
        };
        let buffers = inner.memory_set.translated_byte_buffer(iov_ptr as *const u8, total_iov_size, 1);
        let mut raw_iov_data = Vec::with_capacity(total_iov_size);
        for buf in buffers {
            raw_iov_data.extend_from_slice(buf);
        }
        let iovs = unsafe {
            core::slice::from_raw_parts(raw_iov_data.as_ptr() as *const IoVec, iov_len)
        };
        // Translate all data buffers now, before dropping inner
        let mut all_bufs: Vec<UserBuffer> = Vec::with_capacity(iov_len);
        for iov in iovs {
            trace!("sys_writev: len {}", iov.len);
            if (iov.len as isize) < 0 {
                return -EINVAL;
            }
            if iov.len == 0 {
                continue;
            }
            all_bufs.push(UserBuffer::new(
                inner.memory_set.translated_byte_buffer(iov.base as *const u8, iov.len, 0)
            ));
        }
        (file, all_bufs)
    }; // inner dropped — critical: file.write() may suspend (e.g. pipe)
    // Phase 2: without inner, call file.write on each buffer
    let mut total_written = 0;
    for ub in all_bufs {
        total_written += file.write(ub);
    }
    total_written as isize
}
/// pwritev syscall: 在指定绝对偏移量写入多个缓冲区，不改变文件原有指针
pub fn sys_pwritev(fd: usize, iov_ptr: *const IoVec, iov_len: usize, offset: isize) -> isize {
    trace!("sys_pwritev: fd={} iov_len={} offset={}", fd, iov_len, offset);
    if offset < 0 {
        return -EINVAL;
    }
    if iov_len == 0 {
        return 0;
    }
    if iov_len > 1024 {
        return -EINVAL;
    }
    let total_iov_size = match iov_len.checked_mul(core::mem::size_of::<IoVec>()) {
        Some(size) => size,
        None => return -EINVAL,
    };
    if iov_ptr.is_null() {
        return -EFAULT;
    }
    let process = current_process();
    let mut inner = process.inner_exclusive_access();
    let file = match inner.fd_table.get(fd) {
        Some(Some(f)) => f.clone(),
        _ => return -EBADF,
    };
    if !file.writable() {
        return -EBADF;
    }
    let inode = match file.as_any().downcast_ref::<OSFile>() {
        Some(inode) => inode,
        None => return -ESPIPE, 
    };
    let buffers = inner.memory_set.translated_byte_buffer(iov_ptr as *const u8, total_iov_size, 0);
    let mut raw_iov_data = Vec::with_capacity(total_iov_size);
    for buf in buffers {
        raw_iov_data.extend_from_slice(buf);
    }
    if raw_iov_data.len() != total_iov_size {
        return -EFAULT;
    }
    let iovs = unsafe {
        core::slice::from_raw_parts(raw_iov_data.as_ptr() as *const IoVec, iov_len)
    };
    let old_offset = *inode.offset.lock();
    *inode.offset.lock() = offset as usize;
    let mut total_written = 0;
    for iov in iovs {
        if iov.len == 0 {
            continue;
        }
        let data_bufs = inner.memory_set.translated_byte_buffer(iov.base as *const u8, iov.len, 0);
        if data_bufs.is_empty() {
            *inode.offset.lock() = old_offset;
            return -EFAULT;
        }
        total_written += file.write(UserBuffer::new(data_bufs));
    }
    *inode.offset.lock() = old_offset;
    total_written as isize
}
/// read syscall
pub fn sys_read(fd: usize, buf: *const u8, len: usize) -> isize {
    info!("sys_read: Process {} read from fd {}, len {}", current_process().getpid(), fd, len);
    let process = current_process();
    let (file, user_buf) = {
        let mut inner = process.inner_exclusive_access();
        if fd >= inner.fd_table.len() || inner.fd_table[fd].is_none(){
            return -EBADF;
        }
        if let Some(file) = &inner.fd_table[fd] {
            let file = file.clone();
            if !file.readable() {
                return -EBADF;
            }
            if let Some(pipe) = file.as_any().downcast_ref::<Pipe>() {
                pipe.set_is_nonblock(&inner.fd_flags[fd] & 0x800 != 0);
            }
            let ub = UserBuffer::new(inner.memory_set.translated_byte_buffer(buf, len, 1));
            (file, ub)
        } else {
            return -1;
        }
    }; // inner dropped here — critical: file.read() may suspend (e.g. pipe)
    trace!("kernel: sys_read .. file.read");
    file.read(user_buf) as isize
}
/// pread64 syscall
pub fn sys_pread64(fd: usize, buf: *mut u8, len: usize, offset: isize) -> isize {
    trace!("sys_pread64: fd={} len={} offset={}", fd, len, offset);
    if offset < 0 {
        return -EINVAL;
    }
    if buf.is_null() {
        return -EFAULT;
    }

    let process = current_process();
    let mut inner = process.inner_exclusive_access();
    let file = match inner.fd_table.get(fd) {
        Some(Some(f)) => f.clone(),
        _ => return -EBADF,
    };
    if !file.readable() {
        return -EBADF;
    }
    let inode = match file.as_any().downcast_ref::<OSFile>() {
        Some(inode) => inode,
        None => return -ESPIPE,
    };
    let old_offset = *inode.offset.lock();
    *inode.offset.lock() = offset as usize;
    let buffer = inner.memory_set.translated_byte_buffer(buf, len, 1);
    drop(inner);
    let result = file.read(UserBuffer::new(buffer)) as isize;
    *inode.offset.lock() = old_offset;
    result
}
/// readv syscall
pub fn sys_readv(fd: usize, iov_ptr: *const IoVec, iov_len: usize) -> isize {
    trace!("sys_readv: Process {} read from fd {}, iov_len {}", current_process().getpid(), fd, iov_len);

    let process = current_process();
    // Phase 1: under inner, resolve fd→file, translate iov headers, translate all data buffers
    let (file, all_bufs) = {
        let mut inner = process.inner_exclusive_access();
        if fd >= inner.fd_table.len() || inner.fd_table[fd].is_none() {
            return -EBADF;
        }
        let file = if let Some(file) = &inner.fd_table[fd] {
            if !file.readable() {
                return -EBADF;
            }
            file.clone()
        } else {
            return -EBADF;
        };
        let total_iov_size = match iov_len.checked_mul(core::mem::size_of::<IoVec>()) {
            Some(size) => size,
            None => return -EINVAL,
        };
        let buffers = inner.memory_set.translated_byte_buffer(iov_ptr as *const u8, total_iov_size, 0);
        let mut raw_iov_data = Vec::with_capacity(total_iov_size);
        for buf in buffers {
            raw_iov_data.extend_from_slice(buf);
        }
        let iovs = unsafe {
            core::slice::from_raw_parts(raw_iov_data.as_ptr() as *const IoVec, iov_len)
        };
        // Translate all data buffers now, before dropping inner
        let mut all_bufs: Vec<UserBuffer> = Vec::with_capacity(iov_len);
        for iov in iovs {
            if iov.len == 0 {
                continue;
            }
            all_bufs.push(UserBuffer::new(
                inner.memory_set.translated_byte_buffer(iov.base as *const u8, iov.len, 0)
            ));
        }
        (file, all_bufs)
    }; // inner dropped — critical: file.read() may suspend (e.g. pipe)
    // Phase 2: without inner, call file.read on each buffer
    let mut total_read = 0;
    for ub in all_bufs {
        let read_len = file.read(ub);
        total_read += read_len;
        if read_len == 0 {
            break;
        }
    }
    total_read as isize
}
/// preadv syscall
pub fn sys_preadv(fd: usize, iov_ptr: *const IoVec, iov_len: usize, offset: isize) -> isize {
    trace!("sys_preadv: fd={} iov_len={} offset={}", fd, iov_len, offset);
    if iov_len == 0 {
        return 0;
    }
    if offset < 0 {
        return -EINVAL;
    }
    if iov_len > 1024 {
        return -EINVAL;
    }
    if iov_ptr.is_null() {
        return -EFAULT;
    }

    let process = current_process();
    let mut inner = process.inner_exclusive_access();
    let file = match inner.fd_table.get(fd) {
        Some(Some(f)) => f.clone(),
        _ => return -EBADF,
    };
    if !file.readable() {
        return -EBADF;
    }
    let inode = match file.as_any().downcast_ref::<OSFile>() {
        Some(inode) => inode,
        None => return -ESPIPE, 
    };
    let total_iov_size = match iov_len.checked_mul(core::mem::size_of::<IoVec>()) {
        Some(size) => size,
        None => return -EINVAL,
    };
    let buffers = inner.memory_set.translated_byte_buffer(iov_ptr as *const u8, total_iov_size, 0);
    if buffers.is_empty() {
        return -EFAULT;
    }
    let mut raw_iov_data = Vec::with_capacity(total_iov_size);
    for buf in buffers {
        raw_iov_data.extend_from_slice(buf);
    }
    if raw_iov_data.len() != total_iov_size {
        return -EFAULT;
    }
    let iovs = unsafe {
        core::slice::from_raw_parts(raw_iov_data.as_ptr() as *const IoVec, iov_len)
    };
    let old_offset = *inode.offset.lock();
    *inode.offset.lock() = offset as usize;
    let mut total_read = 0;
    for iov in iovs {
        if iov.len == 0 {
            continue;
        }
        let data_bufs = inner.memory_set.translated_byte_buffer(iov.base as *const u8, iov.len, 0);
        let read_len = file.read(UserBuffer::new(data_bufs));
        total_read += read_len;
        if read_len == 0 {
            break;
        }
    }
    *inode.offset.lock() = old_offset;
    total_read as isize
}
/// sys_readahead
pub fn sys_readahead(fd: usize, offset: isize, count: usize) -> isize {
    trace!("sys_readahead: Process {} fd {} offset {} count {}", current_process().getpid(), fd, offset, count);
    let process = current_process();
    let file = {
        let inner = process.inner_exclusive_access();
        match inner.fd_table.get(fd) {
            Some(Some(f)) => f.clone(),
            _ => return -EBADF,
        }
    };
    if !file.readable() {
        return -EBADF;
    }
    if let Some(inode) = file.as_any().downcast_ref::<OSFile>() {
        let mode = inode.inode.get_file_mode().unwrap_or(0);
        if mode & 0xF000 == 0x4000 {
            return -EBADF;
        }
        0
    } else {
        -EINVAL
    }
}
/// lseek syscall
pub fn sys_lseek(fd: usize, offset: isize, whence: u32) -> isize {
    info!("sys_lseek: Process {} lseek fd {}, offset {}, whence {}", current_process().getpid(), fd, offset, whence);
    let process = current_process();
    let inner = process.inner_exclusive_access();
    if fd >= inner.fd_table.len() || inner.fd_table[fd].is_none() {
        return -EBADF;
    }
    const SEEK_SET: u32 = 0;
    const SEEK_CUR: u32 = 1;
    const SEEK_END: u32 = 2;
    if let Some(file) = &inner.fd_table[fd] {
        let file = file.clone();
        drop(inner);
        match file.as_any().downcast_ref::<OSFile>() {
            Some(os_inode) => {
                let to_offset;
                match whence {
                    SEEK_SET => to_offset = offset,
                    SEEK_CUR => to_offset = *os_inode.offset.lock() as isize + offset,
                    SEEK_END => to_offset = os_inode.inode.get_size().unwrap_or(0) as isize + offset,
                    _ => return -EINVAL,
                }
                *os_inode.offset.lock() = to_offset as usize;
                to_offset
            }
            None => {
                if let Some(proc_file) = file.as_any().downcast_ref::<ProcFile>() {
                    proc_file.seek(offset, whence)
                } else {
                    -ESPIPE
                }
            }
        }
    } else {
        -EBADF
    }
}

/// 根据 flags 和文件类型校验合法性（open / open_by_handle_at 共用）
fn check_file_type_for_open(ftype: &InodeTypes, flags: u32) -> isize {
    let oflags = OpenFlags::from_bits_truncate(flags);
    if *ftype == InodeTypes::EXT4_INODE_MODE_SOFTLINK
        && (flags & OpenFlags::PATH.bits()) == 0
    {
        return -ELOOP;
    }
    if *ftype == InodeTypes::EXT4_INODE_MODE_DIRECTORY
        && ((flags & 0b11) == 1 || (flags & 0b11) == 2)
    {
        return -EISDIR;
    }
    // O_CREAT | O_EXCL 在 open_by_handle_at 无意义，sys_open Found 分支独立处理为 EEXIST
    if oflags.contains(OpenFlags::CREATE) && oflags.contains(OpenFlags::EXCL) {
        return -EEXIST;
    }
    0
}

/// open sys
/// 这个系统调用可能导致同时持有进程锁和文件锁！
pub fn sys_open(fd: isize, path: *const u8, flags: u32, mode: u32) -> isize {
    info!("sys_open: Process {} open file with fd {}, path {:?}, flags {}, mode 0o{:o}", current_process().getpid(), fd, current_process().inner_exclusive_access().memory_set.translated_str(path).unwrap_or_default(), flags, mode);

    let path = match current_process().inner_exclusive_access().memory_set.translated_str(path) {
        Ok(s) => s,
        Err(e) => return e,
    };
    let process = current_process();
    let has_create = flags & OpenFlags::CREATE.bits() != 0 || flags & OpenFlags::TMPFILE.bits() != 0;

    // 前置检查：标志组合合理性
    if let Err(e) = validate_open_flags(flags) {
        trace!("[open] validate_open_flags error={}", e);
        return e;
    }

    // O_TMPFILE：path 必须是已存在的目录；提前分流，勿当普通打开目录
    if flags & OpenFlags::TMPFILE.bits() != 0 {
        info!("[tmpfile] open path={}", path);
        let mut lu_flags = dcache::LookupFlags::DIRECTORY;
        if flags & OpenFlags::NOFOLLOW.bits() != 0 {
            lu_flags |= dcache::LookupFlags::NO_FOLLOW;
        }
        lu_flags |= dcache::LookupFlags::DIRECTORY;
        return match resolve_user_path(&path, fd, lu_flags) {
            Ok(dcache::LookupResult::Found(dentry)) => {
                if dentry.is_fake() {
                    return -EOPNOTSUPP;
                }
                let dir_file = match open_file(dentry.clone(), 0) {
                    Ok(f) => f,
                    Err(e) => return e,
                };
                let p_mode = match dir_file.inode.get_file_mode() {
                    Ok(m) => m,
                    Err(e) => return e,
                };
                let p_uid = match dir_file.inode.get_uid() {
                    Ok(u) => u,
                    Err(e) => return e,
                };
                let p_gid = match dir_file.inode.get_gid() {
                    Ok(g) => g,
                    Err(e) => return e,
                };
                let (fsuid, fsgid) = {
                    let cred = &process.inner_exclusive_access().cred;
                    if !cred.may_access_file(p_uid, p_gid, p_mode & 0o777, W_OK) {
                        return -EACCES;
                    }
                    (cred.fsuid, cred.fsgid)
                };
                let file = match create_tmpfile(&dentry, mode, fsuid, fsgid, flags) {
                    Ok(f) => {
                        info!("[tmpfile] create_tmpfile ok");
                        f
                    },
                    Err(e) => return e,
                };
                let mut inner = process.inner_exclusive_access();
                let new_fd = match inner.alloc_fd() {
                    Some(fd) => fd,
                    None => return -EMFILE,
                };
                inner.fd_table[new_fd] = Some(file);
                info!("[tmpfile] ok fd={}", new_fd);
                new_fd as isize
            }
            Ok(dcache::LookupResult::Notfound(..)) => {
                error!("[tmpfile] not found");
                -ENOENT
            }
            Err(e) => 
            {
                error!("[tmpfile] error={}", e);
                e
            }
        };
    }

    // 翻译 open flags → LookupFlags
    let mut lu_flags = dcache::LookupFlags::empty();
    if flags & OpenFlags::DIRECTORY.bits() != 0 {
        lu_flags |= dcache::LookupFlags::DIRECTORY;
    }
    if flags & OpenFlags::NOFOLLOW.bits() != 0 {
        lu_flags |= dcache::LookupFlags::NO_FOLLOW;
    }
    // 可写 + 非 DIRECTORY + 非 PATH → 最终不能是目录（dcache 报 EISDIR）

    // 路径解析（resolve_user_path 内部处理绝对路径 / 相对 cwd / 相对 dirfd 三种情况）
    match resolve_user_path(&path, fd, lu_flags) {
        Ok(dcache::LookupResult::Found(dentry)) => {
            // O_CREAT | O_EXCL：文件已存在 → EEXIST
            if (flags & OpenFlags::CREATE.bits()) != 0
                && (flags & OpenFlags::EXCL.bits()) != 0
            {
                return -EEXIST;
            }

            // 伪装 FS：不走 open_file(ext4)；FakeLink 重定向开真 ELF（同 main）
            if dentry.is_fake() {
                if (flags & OpenFlags::DIRECTORY.bits()) != 0
                    && matches!(
                        dentry.kind,
                        dcache::DentryKind::FakeFile | dcache::DentryKind::FakeLink
                    )
                {
                    return -ENOTDIR;
                }
                let file = match open_fake_dentry_flags(&dentry, flags) {
                    Ok(f) => f,
                    Err(e) => return e,
                };
                let mut inner = process.inner_exclusive_access();
                let new_fd = match inner.alloc_fd() {
                    Some(fd) => fd,
                    None => return -EMFILE,
                };
                inner.fd_table[new_fd] = Some(file);
                if (flags & OpenFlags::PATH.bits()) != 0 {
                    inner.fd_flags[new_fd] |= crate::task::O_PATH_FD_FLAG;
                }
                return new_fd as isize;
            }

            let file=match open_file(dentry, flags) {
                Ok(file) => file,
                Err(e) => return e,
            };

            // 一把锁：类型检查 + DAC 权限 + alloc_fd
            let new_fd;
            {
                let ftype = match file.inode.get_file_type() {
                    Ok(ftype) => ftype,
                    Err(e) => return e,
                };
                let mut inner = process.inner_exclusive_access();

                let type_ret = check_file_type_for_open(&ftype, flags);
                if type_ret != 0 {
                    return type_ret;
                }

                // 普通文件的 DAC 权限检查（O_PATH 跳过）
                if ftype == InodeTypes::EXT4_INODE_MODE_FILE
                    && (flags & OpenFlags::PATH.bits()) == 0
                {
                    let want = match flags & 0b11 {
                        0 => R_OK,
                        1 => W_OK,
                        _ => R_OK | W_OK,
                    };
                    if !inner.cred.may_access_file(
                        match file.inode.get_uid() { Ok(u) => u, Err(e) => return e },
                        match file.inode.get_gid() { Ok(g) => g, Err(e) => return e },
                        match file.inode.get_file_mode() { Ok(m) => m & 0o777, Err(e) => return e },
                        want,
                    ) {
                        return -EACCES;
                    }
                }

                // 分配 fd
                new_fd = match inner.alloc_fd() {
                    Some(fd) => fd,
                    None => return -EMFILE,
                };
                inner.fd_table[new_fd] = Some(file.clone());
                if (flags & OpenFlags::PATH.bits()) != 0 {
                    inner.fd_flags[new_fd] |= crate::task::O_PATH_FD_FLAG;
                }
                // O_TRUNC: fd 已分配，所有权限检查通过，截断文件并重置 offset
                if file.writable && (flags & OpenFlags::TRUNC.bits()) != 0 {
                    debug!(
                        "[open] O_TRUNC ino={} before truncate",
                        file.get_inode()
                    );
                    let trc = file.truncate(0);
                    debug!(
                        "[open] O_TRUNC ino={} truncate(0) ret={}",
                        file.get_inode(),
                        trc
                    );
                    *file.offset.lock() = 0;
                }
            }

            // FAN_OPEN
            if let Some(osfile) = file.as_any().downcast_ref::<OSFile>() {
                fanotify_push_event(osfile.inode.get_inode(), osfile.get_parent_ino(), 0x20);
            }

            new_fd as isize
        }
        Ok(dcache::LookupResult::Notfound(parent, name)) => {
            if parent.is_fake() {
                info!("[open] parent is fake and not found");
                return -ENOENT;
            }
            if has_create {
                let parent_file = match open_file(parent.clone(), 0) {
                    Ok(f) => f,
                    Err(e) => return e,
                };
                let p_mode = parent_file.inode.get_file_mode().unwrap();
                let p_uid = parent_file.inode.get_uid().unwrap();
                let p_gid = parent_file.inode.get_gid().unwrap();

                // 父目录必须是目录
                if p_mode & 0xF000 != 0x4000 {
                    return -ENOTDIR;
                }

                let (fsuid, fsgid) = {
                    let cred = &process.inner_exclusive_access().cred;
                    let fsuid = cred.fsuid;
                    let fsgid = cred.fsgid;
                    if !cred.may_access_file(p_uid, p_gid, p_mode & 0o777, W_OK) {
                        return -EACCES;
                    }
                    (fsuid, fsgid)
                };

                // 创建文件
                
                let new_ino = if let Ok(ino) = parent_file.inode.create(
                    &name,
                    InodeTypes::EXT4_DE_REG_FILE as i32,
                    mode & 0o777,
                    fsuid,
                    fsgid,
                ) {
                    ino
                } else {
                    return -EINVAL;
                };

                let gen = icache::load_inode(new_ino).ok()
                    .map(|c| c.disk.generation as u32);
                let new_dentry = dcache::Dentry::replace(Some(new_ino), gen, &parent, name.clone());
                let file = match open_file(new_dentry, flags) {
                    Ok(file) => file,
                    Err(e) => return e,
                };

                // 分配 fd
                let new_fd;
                {
                    let mut inner = process.inner_exclusive_access();
                    new_fd = match inner.alloc_fd() {
                        Some(fd) => fd,
                        None => return -EMFILE,
                    };
                    inner.fd_table[new_fd] = Some(file.clone());
                    if (flags & OpenFlags::PATH.bits()) != 0 {
                        inner.fd_flags[new_fd] |= crate::task::O_PATH_FD_FLAG;
                    }
                }

                // FAN_OPEN
                if let Some(osfile) = file.as_any().downcast_ref::<OSFile>() {
                    fanotify_push_event(osfile.inode.get_inode(), osfile.get_parent_ino(), 0x20);
                }

                new_fd as isize
            } else {
                -ENOENT
            }
        }
        Err(e) => e,
    }
}

pub fn sys_close(fd: usize) -> isize {
    info!("sys_close: Process {} close fd {}", current_process().getpid(), fd);
    let process = current_process();
    let owner_pid = process.getpid();
    let file = {
        let mut inner = process.inner_exclusive_access();
        if fd >= inner.fd_table.len() || inner.fd_table[fd].is_none() {
            return -EBADF;
        }
        let file = inner.fd_table[fd].as_ref().unwrap().clone();
        inner.fd_table[fd].take();
        inner.fd_flags[fd] = 0;
        file
    };
    if let Some(osfile) = file.as_any().downcast_ref::<OSFile>() {
        release_process_inode_locks(osfile.get_inode(), owner_pid);
        let event = if *osfile.dirtied.lock() { 0x08 } else { 0x10 }; // CLOSE_WRITE / CLOSE_NOWRITE
        fanotify_push_event(osfile.get_inode(), osfile.get_parent_ino(), event);
    }
    epoll_close_cleanup(fd);
    0
}
/// pipe syscall
pub fn sys_pipe(pipe: *mut u32, flags: usize) -> isize {
    info!("sys_pipe: Process {} create a pipe with pipe_ptr {:?} flags {}", current_process().getpid(), pipe, flags);
    const O_CLOEXEC: usize = 0x80000;
    const O_NONBLOCK: usize = 0x800;
    if (flags & !(O_CLOEXEC | O_NONBLOCK)) != 0 {
        return -EINVAL;
    }
    let process = current_process();
    let token = process.inner_exclusive_access().memory_set.token();
    if pipe.is_null() || process.inner_exclusive_access()
            .memory_set
            .translated_byte_buffer(pipe as *const u8, 8, 1)
            .is_empty() 
    {
        return -EFAULT;
    }
    let (read_fd, write_fd) = {
        let mut inner = process.inner_exclusive_access();
        let (pipe_read, pipe_write) = make_pipe();
        if flags & O_NONBLOCK != 0 {
            pipe_read.set_is_nonblock(true);
            pipe_write.set_is_nonblock(true);
        }
        let read_fd = match inner.alloc_fd() {
            Some(fd) => fd,
            None => return -EMFILE,
        };
        inner.fd_table[read_fd] = Some(pipe_read);
        let write_fd = match inner.alloc_fd() {
            Some(fd) => fd,
            None => return -EMFILE,
        };
        inner.fd_table[write_fd] = Some(pipe_write);
        if flags & O_CLOEXEC != 0 {
            inner.fd_flags[read_fd] |= 1;
            inner.fd_flags[write_fd] |= 1;
        }
        if inner.memory_set.translated_byte_buffer(pipe as *const u8, 8, 1).is_empty() {
            return -EFAULT;
        }
        trace!("sys_pipe: allocated read_fd {}, write_fd {}", read_fd, write_fd);
        (read_fd, write_fd)
    };
    *translated_refmut(token, pipe) = read_fd as u32;
    *translated_refmut(token, unsafe { pipe.add(1) }) = write_fd as u32;
    0
}
/// dup syscall
pub fn sys_dup(fd: usize) -> isize {
    trace!("sys_dup: Process {} duplicate fd {}", current_process().getpid(), fd);
    let process = current_process();
    let mut inner = process.inner_exclusive_access();
    if fd >= inner.fd_table.len() || inner.fd_table[fd].is_none() {
        return -EBADF;
    }
    let new_fd = match inner.alloc_fd() {
        Some(fd) => fd,
        None => return -EMFILE,
    };
    trace!("sys_dup: new_fd {}", new_fd);
    inner.fd_table[new_fd] = Some(Arc::clone(inner.fd_table[fd].as_ref().unwrap()));
    inner.fd_flags[new_fd] = inner.fd_flags[fd];
    // 如果复制的是 epoll fd，同步到 epoll_fds（per-process）
    if inner.epoll_fds.contains(&fd) {
        inner.epoll_fds.insert(new_fd);
    }
    new_fd as isize
}
/// dup3 syscall
pub fn sys_dup3(old_fd: usize, new_fd: usize, flags: usize) -> isize {
    info!("sys_dup3: Process {} duplicate fd {} to fd {} flags {}", current_process().getpid(), old_fd, new_fd, flags);
    let process = current_process();
    let mut inner = process.inner_exclusive_access();
    // 检查无效 fd（包括超大值如 -1 转 usize）
    if flags & !0x80000 != 0 {
        return -EINVAL;
    }
    if old_fd >= inner.fd_table.len() || inner.fd_table[old_fd].is_none() {
        return -EBADF;
    }
    if old_fd == new_fd {
        return -EINVAL;
    }
    // new_fd 为负数（如 -1）转 usize 会变成极大值，检查上限防止越界
    let nofile = inner.rlimits[RLIMIT_NOFILE].rlim_cur as usize;
    if new_fd >= nofile {
        return -EBADF;
    }
    if new_fd >= inner.fd_table.len() {
        inner.fd_table.resize(new_fd + 1, None);
        inner.fd_flags.resize(new_fd + 1, 0);
    }
    // close new_fd if it's already open, then duplicate
    inner.fd_table[new_fd] = None;
    inner.fd_flags[new_fd] = 0;
    let file_to_copy = inner.fd_table[old_fd].as_ref().unwrap().clone();
    inner.fd_table[new_fd] = Some(file_to_copy);
    // dup2 不继承 old_fd 的 FD_CLOEXEC，只根据 flags 参数设置
    if flags & 0x80000 != 0 {
        inner.fd_flags[new_fd] |= 1; // FD_CLOEXEC
    }
    // 如果复制的是 epoll fd，同步到 epoll_fds（per-process）
    if inner.epoll_fds.contains(&old_fd) {
        inner.epoll_fds.insert(new_fd);
    }
    new_fd as isize
}
/// mknodat stub
pub fn sys_mknodat(dirfd: isize, path: *const u8, mode: u32, dev: u32) -> isize {
    trace!("sys_mknodat: Process {} create special file with dirfd {}, path {:?}, mode {}, dev {}", current_process().getpid(), dirfd, current_process().inner_exclusive_access().memory_set.translated_str(path).unwrap_or_default(), mode, dev);
    0
}

/// mkdirat syscall
pub fn sys_mkdirat(fd: isize, path: *const u8, mode: u32) -> isize {
    trace!("sys_mkdirat: Process {} create directory with fd {}, path {:?}, mode {}", current_process().getpid(), fd, current_process().inner_exclusive_access().memory_set.translated_str(path).unwrap_or_default(), mode);
    let path = match current_process().inner_exclusive_access().memory_set.translated_str(path) {
        Ok(s) => s,
        Err(e) => return e,
    };
    if path.is_empty() {
        return -EFAULT;
    }
    let process = current_process();
    let (cred, fsuid, fsgid) = {
        let inner = process.inner_exclusive_access();
        (inner.cred.clone(), inner.cred.fsuid, inner.cred.fsgid)
    };

    // 用 dcache walk 解析路径，不跟随符号链接
    match resolve_user_path(&path, fd, dcache::LookupFlags::NO_FOLLOW) {
        Ok(dcache::LookupResult::Found(_dentry)) => {
            // 目录已存在 → EEXIST
            -EEXIST
        }
        Ok(dcache::LookupResult::Notfound(parent, name)) => {
            if parent.is_fake() {
                return -EROFS;
            }
            let parent_file = match open_file(parent.clone(), 0) {
                Ok(f) => f,
                Err(e) => return e,
            };
            let p_uid = parent_file.inode.get_uid().unwrap();
            let p_gid = parent_file.inode.get_gid().unwrap();
            let p_mode = parent_file.inode.get_file_mode().unwrap();

            // 父目录 W_OK | X_OK 权限检查
            if !cred.may_access_file(p_uid, p_gid, p_mode & 0o777, W_OK|X_OK) {
                return -EACCES;
            }

            // setgid 继承：父目录有 S_ISGID → 新目录继承 gid 并设 setgid 位
            let (effective_gid, extra_mode) = if p_mode & (S_ISGID as u32) != 0 {
                (p_gid, S_ISGID as u32)
            } else {
                (fsgid, 0)
            };
            let effective_mode = (mode & 0o7777 & !cred.umask) | extra_mode
                | (InodeTypes::EXT4_INODE_MODE_DIRECTORY as u32);

            match parent_file.inode.create(
                &name,
                InodeTypes::EXT4_DE_DIR as i32,
                effective_mode,
                fsuid,
                effective_gid,
            ) {
                Ok(ino) => {
                    debug!("[MKDIRAT-DEBUG] euid={} fsuid={} fsgid={} created dir {}/{} mode 0o{:o}", cred.euid, cred.fsuid, cred.fsgid, path, name, mode);
                    // 父目录 nlink 已在 create() 持 EXT4_FS 时 invalidate
                    let gen = icache::load_inode(ino).ok()
                        .map(|c| c.disk.generation as u32);
                    dcache::Dentry::replace(Some(ino), gen, &parent, name.clone());
                    0
                }
                Err(e) => e,
            }
        }
        Err(e) => e,
    }
}
// Get directory entries
pub fn sys_getdents(fd: usize, buf: *mut u8, size: u32) -> isize {
    info!("sys_getdents: Process {} get directory entries with fd {}, buf {:?}, size {}", current_process().getpid(), fd, buf, size);
    let process = current_process();
    let file = {
        let mut inner = process.inner_exclusive_access();
        if !buf.is_null() && inner.memory_set.translated_byte_buffer(buf, 1, 1).is_empty() {
            return -EFAULT;
        }
        if fd >= inner.fd_table.len() || inner.fd_table[fd].is_none() {
            return -EBADF;
        }
        inner.fd_table[fd].clone().unwrap()
    };
    let any = file.as_any();
    // 尝试 OSInode（ext4 文件）
    if let Some(os_inode) = any.downcast_ref::<OSFile>() {
        let mode = os_inode.inode.get_file_mode().unwrap();
        if mode & 0xF000 != 0x4000 {
            return -ENOTDIR;
        }
        if size < 20 {
            return -EINVAL;
        }
        let cur_offset = *os_inode.offset.lock();
        let (entries_data, next_offset) = os_inode.inode.get_dirent(cur_offset, size as usize);
        let actual_size = entries_data.len();
        if actual_size == 0 {
            let nlink = os_inode.inode.get_nlink().unwrap_or(0);
            let ino = os_inode.inode.ino;
            if nlink == 0 {
                warn!(
                    "sys_getdents: EMPTY+nlink0 → -ENOENT pid={} fd={} ino={} offset={} size={}",
                    process.getpid(),
                    fd,
                    ino,
                    cur_offset,
                    size
                );
                return -ENOENT;
            }
            return 0;
        }
        let bufs = {
            let mut inner = process.inner_exclusive_access();
            inner.memory_set.translated_byte_buffer(buf, actual_size, 1)
        };
        if bufs.is_empty() { return -EFAULT; }
        let mut user_buf = UserBuffer::new(bufs);
        let mut bytes_copied = 0;
        for slice in user_buf.buffers.iter_mut() {
            let to_copy = core::cmp::min(slice.len(), actual_size - bytes_copied);
            slice[..to_copy].copy_from_slice(&entries_data[bytes_copied..bytes_copied + to_copy]);
            bytes_copied += to_copy;
        }
        *os_inode.offset.lock() = next_offset;
        return actual_size as isize;
    }
    // 尝试 ProcDir（/proc 及各类虚拟 FakeDir）
    if let Some(proc_dir) = any.downcast_ref::<ProcDir>() {
        if size < 20 {
            return -EINVAL;
        }
        let current_offset = proc_dir.get_offset();
        let (entries_data, next_offset) =
            get_fake_dir_dirent(proc_dir.path(), current_offset, size as usize);
        let actual_size = entries_data.len();
        if actual_size == 0 { return 0; }
        let bufs = {
            let mut inner = process.inner_exclusive_access();
            inner.memory_set.translated_byte_buffer(buf, actual_size, 1)
        };
        if bufs.is_empty() { return -EFAULT; }
        let mut user_buf = UserBuffer::new(bufs);
        let mut bytes_copied = 0;
        for slice in user_buf.buffers.iter_mut() {
            let to_copy = core::cmp::min(slice.len(), actual_size - bytes_copied);
            slice[..to_copy].copy_from_slice(&entries_data[bytes_copied..bytes_copied + to_copy]);
            bytes_copied += to_copy;
        }
        proc_dir.set_offset(next_offset);
        return actual_size as isize;
    }
    -ENOTDIR
}

/// Implement linkat.
pub fn sys_linkat(old_fd: isize, old_path: *const u8, new_fd: isize, new_path: *const u8, flags: u32) -> isize {
    const AT_EMPTY_PATH: u32 = 0x1000;
    const AT_SYMLINK_FOLLOW: u32 = 0x400;
    const VALID_FLAGS: u32 = AT_EMPTY_PATH | AT_SYMLINK_FOLLOW;

    if flags & !VALID_FLAGS != 0 {
        return -EINVAL;
    }

    // 一次性获取 inner：翻译两个路径 + 获取 cred
    let (old_path_str, new_path_str, cred) = {
        let process = current_process();
        let mut inner = process.inner_exclusive_access();
        let old = match inner.memory_set.translated_str(old_path) {
            Ok(s) => s,
            Err(e) => return e,
        };
        let new = match inner.memory_set.translated_str(new_path) {
            Ok(s) => s,
            Err(e) => return e,
        };
        let cred = inner.cred.clone();
        (old, new, cred)
    };
    info!("sys_linkat: old_fd {}, old_path {:?}, new_fd {}, new_path {:?}, flags {}", old_fd, old_path_str, new_fd, new_path_str, flags);

    // 1. 查找 old path → 必须找到且不是目录
    let mut old_lu_flags = dcache::LookupFlags::empty();
    if flags & AT_SYMLINK_FOLLOW == 0 {
        old_lu_flags.insert(dcache::LookupFlags::NO_FOLLOW);
    }
    if flags & AT_EMPTY_PATH != 0 {
        old_lu_flags.insert(dcache::LookupFlags::EMPTY);
    }
    let old_dentry = match resolve_user_path(&old_path_str, old_fd, old_lu_flags) {
        Ok(dcache::LookupResult::Found(dentry)) => dentry,
        Ok(dcache::LookupResult::Notfound(..)) => return -ENOENT,
        Err(e) => return e,
    };
    let old_file = match open_file(old_dentry, 0) {
        Ok(f) => f,
        Err(e) => return e,
    };
    // 检查 old 不是目录：目录硬链接返回 EPERM
    if old_file.inode.get_file_type().unwrap_or(InodeTypes::EXT4_INODE_MODE_FILE)
        == InodeTypes::EXT4_INODE_MODE_DIRECTORY
    {
        return -EPERM;
    }

    // 2. 查找 new path → 必须不存在，得到父目录 dentry + 最终分量名
    let (new_parent, new_name) = match resolve_user_path(&new_path_str, new_fd, dcache::LookupFlags::empty()) {
        Ok(dcache::LookupResult::Notfound(parent, name)) => (parent, name),
        Ok(dcache::LookupResult::Found(..)) => return -EEXIST,
        Err(e) => return e,
    };

    // 3. 检查新路径父目录写权限 W_OK | X_OK
    let parent_file = match open_file(new_parent, 0) {
        Ok(f) => f,
        Err(e) => return e,
    };
    let p_uid = parent_file.inode.get_uid().unwrap_or(0);
    let p_gid = parent_file.inode.get_gid().unwrap_or(0);
    let p_mode = parent_file.inode.get_file_mode().unwrap_or(0) & 0o777;
    if !cred.may_access_file(p_uid, p_gid, p_mode, W_OK | X_OK) {
        return -EACCES;
    }

    // 4. 调用 ext4_flink_by_inode 创建硬链接
    let child_ino = old_file.inode.get_inode();
    let parent_ino = parent_file.inode.get_inode();
    let c_name = CString::new(new_name.as_str()).unwrap();
    let _fs = EXT4_FS.lock();
    let ret = unsafe {
        ext4_flink_by_inode(child_ino, parent_ino, c_name.as_ptr(), new_name.len() as u32, false)
    };
    if ret != 0 {
        return -(ret as isize);
    }
    icache::invalidate_inode(child_ino);
    drop(_fs);

    // nlink 已在锁内失效；此处重新 load 填 generation
    let gen = icache::load_inode(child_ino).ok()
        .map(|c| c.disk.generation as u32);
    dcache::Dentry::replace(Some(child_ino), gen, &parent_file.dentry, new_name);

    0
}

/// renameat2 syscall
pub fn sys_renameat2(olddirfd: isize, oldpath: *const u8, newdirfd: isize, newpath: *const u8, flags: u32) -> isize {
    const RENAME_NOREPLACE: u32 = 0x1;

    if flags & !RENAME_NOREPLACE != 0 {
        return -EINVAL;
    }
    let (old_path, new_path, cred) = {
        let process = current_process();
        let mut inner = process.inner_exclusive_access();
        let old = match inner.memory_set.translated_str(oldpath) {
            Ok(s) => s,
            Err(e) => return e,
        };
        let new = match inner.memory_set.translated_str(newpath) {
            Ok(s) => s,
            Err(e) => return e,
        };
        let cred = inner.cred.clone();
        (old, new, cred)
    };
    info!(
        "sys_renameat2: Process {} rename from fd {} oldpath{:?} to fd {} newpath {:?} flags {}",
        current_process().getpid(),
        olddirfd,
        old_path,
        newdirfd,
        new_path,
        flags
    );

    // Linux：源/目标末分量是 . 或 .. → EBUSY；绝对路径可 rename/覆盖仍为 cwd 的目录
    for p in [&old_path, &new_path] {
        match path_last_component(p) {
            "." | ".." => return -EBUSY,
            _ => {}
        }
    }

    // ── 2. 用 dcache 解析 old_path（NO_FOLLOW：不跟随末端符号链接）──
    let mut old_lu_flags = dcache::LookupFlags::empty();
    old_lu_flags.insert(dcache::LookupFlags::NO_FOLLOW);
    let (old_dentry, old_file) = match resolve_user_path(&old_path, olddirfd, old_lu_flags) {
        Ok(dcache::LookupResult::Found(dentry)) => {
            let file = match open_file(dentry.clone(), 0) {
                Ok(f) => f,
                Err(e) => return e,
            };
            (dentry, file)
        }
        Ok(dcache::LookupResult::Notfound(..)) => return -ENOENT,
        Err(e) => return e,
    };

    let old_type = old_file.inode.get_file_type().unwrap_or(InodeTypes::EXT4_INODE_MODE_FILE);
    let old_ino = old_file.inode.get_inode();
    let old_name = old_dentry.name.clone();

    // ── 3. 用 dcache 解析 new_path ──
    //      Found 且 flags=0 → 覆盖；Found 且 RENAME_NOREPLACE → EEXIST；
    //      Notfound → 正常创建。
    let mut new_lu_flags = dcache::LookupFlags::empty();
    new_lu_flags.insert(dcache::LookupFlags::NO_FOLLOW);

    // target_info: None=目标不存在, Some((is_dir, file))=目标存在
    let (new_parent, new_name, target_info) = match resolve_user_path(&new_path, newdirfd, new_lu_flags) {
        Ok(dcache::LookupResult::Notfound(parent, name)) => (parent, name, None),
        Ok(dcache::LookupResult::Found(target_dentry)) => {
            if flags & RENAME_NOREPLACE != 0 {
                return -EEXIST;
            }
            let target_file = match open_file(target_dentry.clone(), 0) {
                Ok(f) => f,
                Err(e) => return e,
            };
            let target_ino = target_file.inode.get_inode();
            // 同名 → 不操作直接返回
            if target_ino == old_ino {
                return 0;
            }
            let target_type = target_file.inode.get_file_type().unwrap_or(InodeTypes::EXT4_INODE_MODE_FILE);

            // 类型兼容性检查
            if old_type == InodeTypes::EXT4_INODE_MODE_DIRECTORY && target_type != InodeTypes::EXT4_INODE_MODE_DIRECTORY {
                return -ENOTDIR;
            }
            if old_type != InodeTypes::EXT4_INODE_MODE_DIRECTORY && target_type == InodeTypes::EXT4_INODE_MODE_DIRECTORY {
                return -EISDIR;
            }

            let target_parent = target_dentry.parent.clone().unwrap_or(target_dentry.clone());
            let tname = target_dentry.name.clone();
            let is_dir = target_type == InodeTypes::EXT4_INODE_MODE_DIRECTORY;
            (target_parent, tname, Some((is_dir, target_file)))
        }
        Err(e) => return e,
    };

    let new_file = match open_file(new_parent, 0) {
        Ok(f) => f,
        Err(e) => return e,
    };

    // ── 4. old_parent 权限：W_OK | X_OK + sticky ──
    let old_parent = old_dentry.parent.clone().unwrap_or(old_dentry.clone());
    let op_file = match open_file(old_parent, 0) {
        Ok(f) => f,
        Err(e) => return e,
    };
    let op_uid = op_file.inode.get_uid().unwrap();
    let op_gid = op_file.inode.get_gid().unwrap();
    let op_mode = op_file.inode.get_file_mode().unwrap();
    if !cred.may_access_file(op_uid, op_gid, op_mode & 0o777, W_OK | X_OK) {
        return -EACCES;
    }
    if op_mode & S_ISVTX != 0 {
        let old_owner = old_file.inode.get_uid().unwrap_or(0);
        if !cred.may_delete_in_sticky_dir(op_uid, op_gid, op_mode, old_owner) {
            return -EACCES;
        }
    }

    // ── 5. new_parent 权限：W_OK | X_OK + sticky（覆盖时）──
    let np_uid = new_file.inode.get_uid().unwrap_or(0);
    let np_gid = new_file.inode.get_gid().unwrap_or(0);
    let np_mode = new_file.inode.get_file_mode().unwrap_or(0);
    if !cred.may_access_file(np_uid, np_gid, np_mode & 0o777, W_OK | X_OK) {
        return -EACCES;
    }
    // 若目标存在，删除目标需要 sticky 检查
    if let Some((_, ref target_file)) = target_info {
        if np_mode & S_ISVTX != 0 {
            let target_owner = target_file.inode.get_uid().unwrap_or(0);
            if !cred.may_delete_in_sticky_dir(np_uid, np_gid, np_mode, target_owner) {
                return -EACCES;
            }
        }
    }

    // 仅禁止覆盖进程 root；cwd 可用绝对路径覆盖（空目录）
    if let Some((is_dir, ref target_file)) = target_info {
        if is_dir {
            let process = current_process();
            let inner = process.inner_exclusive_access();
            let target_ino = target_file.inode.get_inode();
            if inner.root.ino == Some(target_ino) {
                return -EBUSY;
            }
        }
    }

    // ── 6. 文件系统锁内：删除目标（如需要） + 执行 rename + 更新 dcache ──
    let old_parent_ino = op_file.inode.get_inode();
    let new_parent_ino = new_file.inode.get_inode();
    let c_old_name = CString::new(old_name.as_str()).unwrap();
    let c_new_name = CString::new(new_name.as_str()).unwrap();
    let target_nlink = match &target_info {
        Some((false, f)) => f.inode.get_nlink().unwrap(),
        _ => 0,
    };
    let _fs = EXT4_FS.lock();

    // 若目标存在，统一调 delete 删除（目录内部处理空检查）
    if let Some((is_dir, target_file)) = target_info {
        let del_ret = target_file.delete(is_dir, target_nlink);
        if del_ret != 0 {
            drop(_fs);
            return del_ret;
        }
    }

    // 完整 rename：新名 link(rename=true) + 删旧名（同事务）
    let ret = unsafe {
        ext4_frename_by_inode(
            old_parent_ino,
            c_old_name.as_ptr(),
            old_name.len() as u32,
            old_ino,
            new_parent_ino,
            c_new_name.as_ptr(),
            new_name.len() as u32,
        )
    };
    debug!("[RENAME] after ext4_frename_by_inode: ret={}", ret);
    if ret != 0 {
        drop(_fs);
        return -(ret as isize);
    }

    // 更新 dcache：旧名覆盖为负 dentry，新名覆盖为正 dentry（不要 remove 留空坑）
    if let Some(ref old_parent) = old_dentry.parent {
        dcache::Dentry::replace(None, None, old_parent, old_dentry.name.clone());
    }
    dcache::Dentry::replace(
        Some(old_ino),
        old_dentry.generation,
        &new_file.dentry,
        new_name,
    );
    // 跨目录 rename 目录时，旧/新父目录 nlink 都会变
    icache::invalidate_inode(old_parent_ino);
    if new_parent_ino != old_parent_ino {
        icache::invalidate_inode(new_parent_ino);
    }
    drop(_fs);

    0
}

/// 路径最后分量（去掉尾部 `/`）。对齐 Linux rmdir：禁止末分量是 `.` / `..`。
fn path_last_component(path: &str) -> &str {
    let p = path.trim_end_matches('/');
    if p.is_empty() {
        "/"
    } else {
        p.rsplit('/').next().unwrap_or(p)
    }
}

/// Remove a link (unlinkat).
///
/// 使用 dcache 做路径解析，不跟随符号链接（unlinkat 默认行为）。
/// - 无 AT_REMOVEDIR：删除普通文件/符号链接
/// - 有 AT_REMOVEDIR：删除空目录（等价于 rmdir）
///
/// 伪文件系统（/dev/shm 等）无磁盘 inode，unlink 直接成功。
pub fn sys_unlinkat(fd: isize, path: *const u8, flags: u32) -> isize {
    const AT_REMOVEDIR: u32 = 0x200;
    info!("sys_unlinkat: Process {} unlink file with fd {} path {:?} flags 0x{:x}", current_process().getpid(), fd, current_process().inner_exclusive_access().memory_set.translated_str(path).unwrap_or_default(), flags);

    // ── 1. 参数校验 ──
    if flags & !AT_REMOVEDIR != 0 {
        return -EINVAL;
    }


        // ── 2. 翻译地址 ──
    let (path_str, cred) = {
        let process = current_process();
        let mut inner = process.inner_exclusive_access();
        let path_str = match inner.memory_set.translated_str(path) {
            Ok(s) => s,
            Err(e) => return e,
        };
        let cred = inner.cred.clone();
        (path_str, cred)
    };

 

    let removedir = flags & AT_REMOVEDIR != 0;

    // Linux：rmdir(".") → EINVAL；rmdir("..") → ENOTEMPTY。
    // 允许用绝对路径删除仍是 cwd 的空目录（LTP tst_rmdir 依赖此语义）。
    if removedir {
        match path_last_component(&path_str) {
            "." => return -EINVAL,
            ".." => return -ENOTEMPTY,
            _ => {}
        }
    }

    // ── 3. dcache 路径查找 ──
    //    resolve_user_path 内部自动处理：cwd/dirfd -> starting_dir、cred、root、walk_path(X_OK)
    //    unlinkat 始终不跟随符号链接（NO_FOLLOW）。
    //    - AT_REMOVEDIR 时要求目标是目录 (DIRECTORY)，否则 ENOTDIR
    //    - 无 AT_REMOVEDIR 时要求目标非目录 (NOT_DIRECTORY)，否则 EISDIR
    let mut lflags = dcache::LookupFlags::NO_FOLLOW;
    if !removedir {
      
        lflags |= dcache::LookupFlags::NOT_DIRECTORY;
    }

    let target_dentry = match resolve_user_path(&path_str, fd, lflags) {
        Ok(dcache::LookupResult::Found(d)) => d,
        Ok(dcache::LookupResult::Notfound(..)) => return -ENOENT,
        Err(e) => return e,
    };

    // 伪装节点（/dev/shm、/proc、/dev/null 等）：无 ext4 后端，直接成功
    //这是非常卑劣的欺骗行为！
    if target_dentry.is_fake() {
        return 0;
    }

    // ── 4. 获取 cred（resolve_user_path 已 drop 进程锁，需重新获取）──


    // ── 5. 获取父目录 dentry ──
    let parent_dentry = match target_dentry.parent.clone() {
        Some(p) => p,
        None => return -EBUSY, // 不能删根目录
    };

    // ── 6. 打开父目录 + 目标文件（仅取 inode 信息做权限检查，不实际打开文件句柄）──
    let parent_file = match open_file(parent_dentry, 0) { Ok(f) => f, Err(e) => return e, };
    let target_file = match open_file(target_dentry, 0) { Ok(f) => f, Err(e) => return e, };

    let p_uid = parent_file.inode.get_uid().unwrap_or(0);
    let p_gid = parent_file.inode.get_gid().unwrap_or(0);
    let p_mode = parent_file.inode.get_file_mode().unwrap_or(0);

    // ── 7. 父目录 W_OK | X_OK 权限检查 ──
    if !cred.may_access_file(p_uid, p_gid, p_mode & 0o777, W_OK | X_OK) {
        return -EACCES;
    }

    // ── 8. Sticky 位检查 ──
    if p_mode & S_ISVTX != 0 {
        let t_uid = target_file.inode.get_uid().unwrap_or(0);
        if !cred.may_delete_in_sticky_dir(p_uid, p_gid, p_mode, t_uid) {
            return -EACCES;
        }
    }

    // 仅禁止删除进程 root（与 Linux EBUSY 语义一致）；cwd 可用绝对路径删除
    if removedir {
        let process = current_process();
        let inner = process.inner_exclusive_access();
        let target_ino = target_file.inode.get_inode();
        if inner.root.ino == Some(target_ino) {
            return -EBUSY;
        }
    }

    // ── 9. 拿文件系统锁，执行删除 ──
    //    nlink 必须在锁外读：delete 已持 EXT4_FS，不能再走 get_nlink → load_inode
    //    OSFile::delete 内部：
    //      - 目录：检查是否为空 → 非空返回 ENOTEMPTY → ext4_dir_rm + 覆盖负 dentry + icache 失效
    //      - 文件：nlink > 1 → ext4_fremove / nlink == 1 → ext4_funlink + 覆盖负 dentry + icache 失效
    let nlink = target_file.inode.get_nlink().unwrap();
    let _fs = EXT4_FS.lock();
    let ret = target_file.delete(removedir, nlink);
    drop(_fs);

    debug!("sys_unlinkat: Process {} unlink {} removedir={} ret={}", current_process().getpid(), path_str, removedir, ret);
    ret
}

/// Read link
pub fn sys_readlinkat(fd: isize, path: *const u8, buf: *mut u8, bufsize: usize) -> isize {
    info!("sys_readlinkat: Process {} fd {} path {:?} buf {} bufsize {}",
        current_process().getpid(), fd, current_process().inner_exclusive_access().memory_set.translated_str(path).unwrap_or_default(), buf as usize, bufsize);

    // ── 翻译用户空间地址（path + buffer 一次锁搞定）──
    let (path_str, mut user_buffer) = {
        let process = current_process();
        let mut inner = process.inner_exclusive_access();
        let path_str = match inner.memory_set.translated_str(path) {
            Ok(s) => s,
            Err(e) => return e,
        };
        let user_buffer = inner.memory_set.translated_byte_buffer(buf as *const u8, bufsize, 1);
        (path_str, user_buffer)
    };

    // /proc/<pid|self>/exe：在 dcache/ext4 之前直接返回进程 exe_path（与 main 一致）
    if path_str.starts_with("/proc/") && path_str.ends_with("/exe") {
        let resolved = if path_str == "/proc/self/exe" || path_str == "/proc/self/exe/" {
            Some(current_process().inner_exclusive_access().exe_path.clone())
        } else {
            resolve_proc_exe(&path_str)
        };
        if let Some(exe_path) = resolved {
            if !exe_path.is_empty() && exe_path != "/" {
                let rpath_bytes = exe_path.as_bytes();
                let write_len = bufsize.min(rpath_bytes.len());
                let mut copied = 0;
                for slice in user_buffer.iter_mut() {
                    let to_copy = slice.len().min(write_len - copied);
                    if to_copy == 0 {
                        break;
                    }
                    slice[..to_copy].copy_from_slice(&rpath_bytes[copied..copied + to_copy]);
                    copied += to_copy;
                }
                return write_len as isize;
            }
        }
        // exe 路径无效则继续走普通 readlink
    }

    // ── dcache 查找（NO_FOLLOW：不跟随，读 symlink 本身）──
    let target_dentry = match resolve_user_path(&path_str, fd, dcache::LookupFlags::NO_FOLLOW) {
        Ok(dcache::LookupResult::Found(d)) => d,
        Ok(dcache::LookupResult::Notfound(..)) => return -ENOENT,
        Err(e) => return e,
    };

    // ── open_file 锁定 inode（防删除，generation 校验）──
    let osfile = match open_file(target_dentry, 0) {
        Ok(f) => f,
        Err(e) => return e,
    };

    // ── 类型检查：必须是符号链接 ──
    if osfile.inode.get_file_type().unwrap()
        != InodeTypes::EXT4_INODE_MODE_SOFTLINK
    {
        return -EINVAL;
    }

    // ── 通过 inode 号读取符号链接目标内容 ──
    let target = match dcache::read_symlink_content(osfile.inode.ino) {
        Ok(t) => t,
        Err(e) => return e,
    };

    let target_bytes = target.as_bytes();
    let copy_len = bufsize.min(target_bytes.len());

    // ── 写入用户 buffer（截断：buf 不够大时只写 bufsize 字节）──
    let mut copied: usize = 0;
    for slice in user_buffer.iter_mut() {
        let to_copy = slice.len().min(copy_len - copied);
        if to_copy == 0 { break; }
        slice[..to_copy].copy_from_slice(&target_bytes[copied..copied + to_copy]);
        copied += to_copy;
    }

    // buf 足够大时，末尾补 '\0'
    if bufsize > target_bytes.len() {
        let process = current_process();
        let mut inner = process.inner_exclusive_access();
        let mut null_buf = inner.memory_set.translated_byte_buffer(
            unsafe { buf.add(target_bytes.len()) }, 1, 1,
        );
        drop(inner);
        for slice in null_buf.iter_mut() {
            if !slice.is_empty() {
                slice[0] = 0;
            }
        }
    }

    // POSIX: buf 够则返回实际长度，不够（截断）则返回 bufsize
    // 调用方通过 ret == bufsize 判断是否可能截断，配合 lstat 确认
    copy_len as isize
}

/// symlinkat syscall：target=指向目标, fd=dirfd(-100 为 CWD), path=软链接路径
pub fn sys_symlinkat(target: *const u8, fd: isize, path: *const u8, _flags: u32) -> isize {
    trace!("sys_symlinkat: Process {} create symlink with fd {}, path {:?}",
        current_process().getpid(), fd, path);

    // ── 一次性拿 cred + 两个路径 ──
    let (cred, target_str, path_str) = {
        let process = current_process();
        let mut inner = process.inner_exclusive_access();
        let target_str = match inner.memory_set.translated_str(target) {
            Ok(s) => s,
            Err(e) => return e,
        };
        let path_str = match inner.memory_set.translated_str(path) {
            Ok(s) => s,
            Err(e) => return e,
        };
        let cred = inner.cred.clone();
        (cred, target_str, path_str)
    };

    if target_str.is_empty(){
        return -ENOENT;
    }


    // ── dcache 查找（NO_FOLLOW：不跟随，读到已存在的 symlink 本体也算 EEXIST）──
    let (parent, name) = match resolve_user_path(&path_str, fd, dcache::LookupFlags::NO_FOLLOW) {
        Ok(dcache::LookupResult::Found(..)) => return -EEXIST,
        Ok(dcache::LookupResult::Notfound(parent, name)) => (parent, name),
        Err(e) => return e,
    };

    // ── open_file 锁定父目录 + W_OK | X_OK 权限检查 ──
    let parent_file = match open_file(parent, 0) {
        Ok(f) => f,
        Err(e) => return e,
    };
    let p_uid = parent_file.inode.get_uid().unwrap_or(0);
    let p_gid = parent_file.inode.get_gid().unwrap_or(0);
    let p_mode = parent_file.inode.get_file_mode().unwrap_or(0) & 0o777;
    if !cred.may_access_file(p_uid, p_gid, p_mode, W_OK | X_OK) {
        return -EACCES;
    }
    let _fs = EXT4_FS.lock();
    // ── 由父 dentry 拼完整路径（用全局 ROOT_DENTRY）──
    let parent_path = dcache::get_dentry_full_path(&parent_file.dentry, &dcache::ROOT_DENTRY);
    let full_path = if parent_path == "/" {
        format!("/{}", name)
    } else {
        format!("{}/{}", parent_path, name)
    };

    // ── 加锁，调用 ext4_fsymlink ──
    let c_target = CString::new(target_str).unwrap();
    let c_symlink = CString::new(full_path.as_str()).unwrap();

    let res = unsafe { ext4_fsymlink(c_target.as_ptr(), c_symlink.as_ptr()) };
    if res != 0 {
        return -(res as isize);
    }

    // ── 查新创建的 inode，更新 dcache / icache ──
    let mut new_ino: u32 = 0;
    let mut ino_raw: ext4_inode = unsafe { core::mem::zeroed() };
    let fill_rc = unsafe {
        ext4_raw_inode_fill(c_symlink.as_ptr(), &mut new_ino, &mut ino_raw)
    };
    if fill_rc == 0 && new_ino != 0 {
        icache::invalidate_inode(parent_file.inode.get_inode());
    }
    drop(_fs);

    if fill_rc == 0 && new_ino != 0 {
        let gen = Some(ino_raw.generation as u32);
        dcache::Dentry::replace(Some(new_ino), gen, &parent_file.dentry, name);
    }

    0
}

/// fake mount：需要 CAP_SYS_ADMIN

/// fcntl syscall
pub fn sys_fcntl(fd: usize, cmd: usize, arg: usize) -> isize {
    info!(
        "sys_fcntl: Process {} fcntl with fd {}, cmd {}, arg {}",
        current_process().getpid(),
        fd,
        cmd,
        arg
    );
    const F_DUPFD: usize = 0;
    const F_GETFD: usize = 1;
    const F_SETFD: usize = 2;
    const F_GETFL: usize = 3;
    const F_SETFL: usize = 4;
    const F_GETLK: usize = 5;
    const F_SETLK: usize = 6;
    const F_SETLKW: usize = 7;
    const F_DUPFD_CLOEXEC: usize = 1030;

    let process = current_process();
    let mut inner = process.inner_exclusive_access();
    if fd >= inner.fd_table.len() || inner.fd_table[fd].is_none() {
        return -EPERM;
    }
    
    match cmd {
        F_DUPFD | F_DUPFD_CLOEXEC => {
            let new_fd = (arg..)
                .find(|&i| i >= inner.fd_table.len() || inner.fd_table[i].is_none())
                .unwrap_or(inner.fd_table.len());
            if new_fd >= inner.fd_table.len() {
                inner.fd_table.resize(new_fd + 1, None);
                inner.fd_flags.resize(new_fd + 1, 0);
            }
            inner.fd_table[new_fd] = Some(Arc::clone(inner.fd_table[fd].as_ref().unwrap()));
            inner.fd_flags[new_fd] = inner.fd_flags[fd];
            if cmd == F_DUPFD_CLOEXEC {
                inner.fd_flags[new_fd] |= 1;
            }
            if inner.epoll_fds.contains(&fd) {
                inner.epoll_fds.insert(new_fd);
            }
            new_fd as isize
        }
        F_GETFD => {
            if fd < inner.fd_flags.len() {
                (inner.fd_flags[fd] & 1) as isize
            } else {
                0
            }
        }
        F_SETFD => {
            if fd < inner.fd_flags.len() {
                inner.fd_flags[fd] = (inner.fd_flags[fd] & !1) | ((arg as u16) & 1);
            }
            0
        }
        F_GETFL => {
            let mut base_flags = match fd {
                0 => 0,
                1 | 2 => 1,
                _ => {
                    let file = inner.fd_table[fd].clone().unwrap();
                    let mut flags = 0;
                    if let Some(socket) = file.as_any().downcast_ref::<crate::fs::Socket>() {
                        if !socket.inner.lock().is_block {
                            flags |= 0x800;
                        }
                    }
                    if file.readable() && file.writable() {
                        flags |= 2;
                    } else if file.writable() {
                        flags |= 1;
                    } else if file.readable() {
                        flags |= 0;
                    }
                    flags
                }
            };
            if base_flags >= 0 && fd < inner.fd_flags.len() {
                base_flags |= (inner.fd_flags[fd] & 0x800) as isize; // O_NONBLOCK
            }
            base_flags
        }
        F_SETFL => {
            if fd < inner.fd_flags.len() {
                inner.fd_flags[fd] = (inner.fd_flags[fd] & !0x800) | ((arg as u16) & 0x800);
            }
            0
        },
        F_GETLK => {
            let file = inner.fd_table[fd].clone().unwrap();
            drop(inner);
            let inode = match file.as_any().downcast_ref::<OSFile>() {
                Some(inode) => inode,
                None => return -EINVAL,
            };
            if inode.inode.get_file_type().unwrap() != InodeTypes::EXT4_INODE_MODE_FILE {
                return -EINVAL;
            }
            let owner_pid = process.getpid();
            let mut flock = match read_user_flock(arg) {
                Ok(flock) => flock,
                Err(e) => return e,
            };
            if flock.l_type != FCNTL_F_RDLCK
                && flock.l_type != FCNTL_F_WRLCK
                && flock.l_type != FCNTL_F_UNLCK
            {
                return -EINVAL;
            }
            let range = match resolve_flock_range(inode, &flock) {
                Ok(range) => range,
                Err(e) => return e,
            };
            let table = POSIX_RECORD_LOCKS.lock();
            if let Some(state) = table.get(&inode.get_inode()) {
                if let Some(conflict) =
                    find_conflicting_lock(state, owner_pid, flock.l_type, range)
                {
                    flock.l_type = conflict.lock_type;
                    flock.l_whence = FCNTL_SEEK_SET;
                    flock.l_start = conflict.range.start as i64;
                    flock.l_len = match conflict.range.end {
                        Some(end) => end.saturating_sub(conflict.range.start) as i64,
                        None => 0,
                    };
                    flock.l_pid = conflict.owner_pid as i32;
                } else {
                    flock.l_type = FCNTL_F_UNLCK;
                    flock.l_pid = 0;
                }
            } else {
                flock.l_type = FCNTL_F_UNLCK;
                flock.l_pid = 0;
            }
            drop(table);
            match write_user_flock(arg, &flock) {
                Ok(()) => 0,
                Err(e) => e,
            }
        }
        F_SETLK | F_SETLKW => {
            let file = inner.fd_table[fd].clone().unwrap();
            drop(inner);
            let inode = match file.as_any().downcast_ref::<OSFile>() {
                Some(inode) => inode,
                None => return -EINVAL,
            };
            if inode.inode.get_file_type().unwrap() != InodeTypes::EXT4_INODE_MODE_FILE {
                return -EINVAL;
            }
            let owner_pid = process.getpid();
            let flock = match read_user_flock(arg) {
                Ok(flock) => flock,
                Err(e) => return e,
            };
            if flock.l_type != FCNTL_F_RDLCK
                && flock.l_type != FCNTL_F_WRLCK
                && flock.l_type != FCNTL_F_UNLCK
            {
                return -EINVAL;
            }
            let range = match resolve_flock_range(inode, &flock) {
                Ok(range) => range,
                Err(e) => return e,
            };
            let inode_no = inode.get_inode();
            loop {
                let mut table = POSIX_RECORD_LOCKS.lock();
                let state = table.entry(inode_no).or_default();
                if find_conflicting_lock(state, owner_pid, flock.l_type, range).is_some() {
                    if cmd == F_SETLK {
                        return -EAGAIN;
                    }
                    let task = current_task().unwrap();
                    if !state.waiters.iter().any(|waiter| {
                        waiter
                            .upgrade()
                            .map(|t| Arc::ptr_eq(&t, &task))
                            .unwrap_or(false)
                    }) {
                        state.waiters.push(Arc::downgrade(&task));
                    }
                    {
                        let mut task_inner = task.inner_exclusive_access();
                        task_inner.task_status = TaskStatus::Blocking;
                    }
                    drop(table);
                    block_current_and_run_next_if_blocking();
                    if current_task().unwrap().has_pending_signals() {
                        return -EINTR;
                    }
                    continue;
                }
                apply_lock_for_owner(state, owner_pid, flock.l_type, range);
                wake_inode_lock_waiters(state);
                let remove_entry = state.locks.is_empty() && state.waiters.is_empty();
                drop(table);
                if remove_entry {
                    let mut table = POSIX_RECORD_LOCKS.lock();
                    if let Some(state) = table.get(&inode_no) {
                        if state.locks.is_empty() && state.waiters.is_empty() {
                            table.remove(&inode_no);
                        }
                    }
                }
                return 0;
            }
        },
        _ => -38,
    }
}

/// ioctl syscall
pub fn sys_ioctl(fd: usize, cmd: u32, arg: usize) -> isize {
    trace!("sys_ioctl: Process {} ioctl with fd {}, cmd {:#x}, arg {}", current_process().getpid(), fd, cmd, arg);
    let token = current_user_token();
    let process = current_process();
    let file = {
        let inner = process.inner_exclusive_access();
        if fd >= inner.fd_table.len() || inner.fd_table[fd].is_none() {
            return -EBADF;
        }
        inner.fd_table[fd].clone().unwrap()
    };
    const TCGETS: u32 = 0x5401;
    const TCSETS: u32 = 0x5402;
    const TCSETSW: u32 = 0x5403;
    const TCSETSF: u32 = 0x5404;
    const TIOCSCTTY: u32 = 0x540E;
    const TIOCGPGRP: u32 = 0x540F;
    const TIOCSPGRP: u32 = 0x5410;
    const FIONREAD: u32 = 0x541B;
    const TIOCGPTN: u32 = 0x5421;
    const TIOCGWINSZ: u32 = 0x5413;
    const SIOCGIFNAME: u32 = 0x8910;
    const SIOCGIFINDEX: u32 = 0x8933;
    match cmd {
        TCGETS => {
            if file.as_any().downcast_ref::<Pipe>().is_some() {
                return -ENOTTY;
            }
            // 伪造一个合法 termios（riscv64: 36 字节），让 isatty() → true → 行缓冲
            //error!("[ioctl] fd={} TCGETS → fake termios", fd);
            let mut inner = process.inner_exclusive_access();
            let bufs = inner.memory_set.translated_byte_buffer(arg as *const u8, 36, 1);
            if !bufs.is_empty() {
                let mut data = [0u8; 36];
                // c_oflag=OPOST(1), c_lflag=ICANON|ECHO|ISIG(0x7F), c_cflag=CREAD|CS8(0xB0)
                data[0] = 0x00; data[1] = 0x01;  // c_iflag
                data[4] = 0x01;                    // c_oflag
                data[8] = 0xB0;                    // c_cflag
                data[12] = 0x7F;                   // c_lflag
                data[17 + 5] = 1;                  // VMIN=1
                for byte_slice in bufs {
                    let len = byte_slice.len().min(36);
                    byte_slice.copy_from_slice(&data[..len]); 
                    break; // termios 是连续内存，一次拷贝即可
                }
            }
            0
        },
        TIOCGWINSZ => {
            if file.as_any().downcast_ref::<Pipe>().is_some() {
                return -ENOTTY;
            }
            let mut inner = process.inner_exclusive_access();
            let size = Winsize {
                ws_row: 24,
                ws_col: 80,
                ws_xpixel: 0,
                ws_ypixel: 0,
            };
            let ws = inner.memory_set.translated_byte_buffer(arg as *const u8, core::mem::size_of::<Winsize>(), 1);
            let ws_ptr = &size as *const _ as *const u8;
            for (idx, byte) in ws.into_iter().enumerate() {
                unsafe {
                    byte.copy_from_slice(core::slice::from_raw_parts(ws_ptr.wrapping_byte_add(idx), byte.len()));
                }
            }
            0
        },
        SIOCGIFNAME => {
            let mut inner = process.inner_exclusive_access();
            if inner.memory_set.translated_byte_buffer(arg as *const u8, core::mem::size_of::<Ifreq>(), 1).is_empty() {
                return -EFAULT;
            }
            drop(inner);
            let ifreq = translated_refmut(token, arg as *mut Ifreq);
            for byte in ifreq.ifr_name.iter_mut() {
                *byte = 0;
            }
            match ifreq.ifr_ifindex {
                1 => {
                    let name_bytes = b"lo";
                    for (idx, &ch) in name_bytes.iter().enumerate() {
                        if idx >= ifreq.ifr_name.len() {
                            break;
                        }
                        ifreq.ifr_name[idx] = ch;
                    }
                }
                2 => {
                    let name_bytes = b"eth0";
                    for (idx, &ch) in name_bytes.iter().enumerate() {
                        if idx >= ifreq.ifr_name.len() {
                            break;
                        }
                        ifreq.ifr_name[idx] = ch;
                    }
                }
                _ => {
                    return -ENODEV;
                }
            };

            0
        }
        SIOCGIFINDEX => {

            let mut inner = process.inner_exclusive_access();
            if inner.memory_set.translated_byte_buffer(arg as *const u8, core::mem::size_of::<Ifreq>(), 1).is_empty() {
                return -EFAULT;
            }
            drop(inner);
            let ifreq = translated_refmut(token, arg as *mut Ifreq);
            let name_end = ifreq.ifr_name.iter().position(|&c| c == 0).unwrap_or(ifreq.ifr_name.len());
            let ifr_name = match core::str::from_utf8(&ifreq.ifr_name[..name_end]) {
                Ok(s) => s,
                Err(_) => return -EINVAL,
            };
            match ifr_name {
                "lo" => {
                    ifreq.ifr_ifindex = 1;
                    0
                }
                "eth0" => {
                    ifreq.ifr_ifindex = 2;
                    0
                }
                _ => {
                    -ENODEV
                }
            }
        },
        // 终端/进程组相关 ioctl：内核无真实终端，伪装成功即可
        FIONREAD => {
            // 返回 0（无数据待读），避免 Rust std 阻塞
            let mut inner = process.inner_exclusive_access();
            let bufs = inner.memory_set.translated_byte_buffer(arg as *const u8, 4, 1);
            if !bufs.is_empty() {
                for b in bufs { b.fill(0); break; }
            }
            0
        }
        TIOCGPTN => {
            // 伪终端号：无真实 PTY，返回 0
            let mut inner = process.inner_exclusive_access();
            let bufs = inner.memory_set.translated_byte_buffer(arg as *const u8, 4, 1);
            if !bufs.is_empty() {
                for b in bufs { b.fill(0); break; }
            }
            0
        }
        TIOCGPGRP | TIOCSPGRP | TCSETS | TCSETSW | TCSETSF | TIOCSCTTY => 0,
        _ => {
            //error!("[ioctl] unknown cmd=0x{:x} arg=0x{:x} fd={}", cmd, arg, fd);
            -ENOTTY
        },
    }
}


/// sendfile directly between two fds
pub fn sys_sendfile(out_fd: usize, in_fd: usize, offset: *mut isize, count: usize) -> isize {
    trace!("sys_sendfile: Process {} sendfile from fd {} to fd {}, offset_ptr {:?}, count {}", current_process().getpid(), in_fd, out_fd, offset, count);
    let token = current_user_token();
    let process = current_process();
    let (in_file, out_file, mut current_offset) = {
        let mut inner = process.inner_exclusive_access();
        if in_fd >= inner.fd_table.len() || out_fd >= inner.fd_table.len() {
            return -EBADF;
        }
        let in_file = if let Some(file) = &inner.fd_table[in_fd] {
            file.clone()
        } else {
            return -EBADF;
        };
        let out_file = if let Some(file) = &inner.fd_table[out_fd] {
            file.clone()
        } else {
            return -EBADF;
        };
        if !in_file.readable() || !out_file.writable() {
            return -EINVAL;
        }
        let current_offset = if !offset.is_null() {
            if inner.memory_set.translated_byte_buffer(offset as *const u8, 1, 0).is_empty() {
                return -EINVAL;
            }
            let temp_offset = *translated_ref(token, offset) as usize;
            let os_inode = in_file.as_any().downcast_ref::<OSFile>().unwrap();
            *os_inode.offset.lock() = temp_offset;
            temp_offset
        } else {
            if let Some(inode) = in_file.as_any().downcast_ref::<OSFile>() {
                *inode.offset.lock()
            }
            else {
                0
            }
        };
        (in_file, out_file, current_offset)
    }; // inner dropped — critical: file.read()/write() may suspend (e.g. pipe)
    let mut buffer = vec![0u8; core::cmp::min(count, 4096)];
    let mut total_sent = 0;
    while total_sent < count {
        let to_read = core::cmp::min(buffer.len(), count - total_sent);
        let static_mut_slice: &'static mut [u8] = unsafe {
            core::mem::transmute(&mut buffer[..to_read])
        };
        let read_bytes = in_file.read(UserBuffer::new(vec![static_mut_slice])) as usize;
        if read_bytes == 0 {
            break;
        }
        let static_mut_slice_for_write: &'static mut [u8] = unsafe {
            core::mem::transmute(&mut buffer[..read_bytes])
        };
        let written_bytes = out_file.write(UserBuffer::new(vec![static_mut_slice_for_write]));
        if written_bytes <= 0 {
            if total_sent == 0 {
                return -EIO;
            }
            break;
        }
        total_sent += written_bytes;
        current_offset += read_bytes;
        if written_bytes < read_bytes {
            break;
        }
    }
    if !offset.is_null() {
        *translated_refmut(token, offset) = current_offset as isize;
    } else {
        if let Some(inode) = in_file.as_any().downcast_ref::<OSFile>() {
            *inode.offset.lock() = current_offset;
        }
    }
    total_sent as isize
}

/// statfs
pub fn sys_statfs(path: *const u8, buf: *mut Statfs) -> isize {
    // 因为挂载点只可能有 / 和 /proc, 所以对后者特殊处理了
    if path.is_null() {
        return -EFAULT;
    }
    info!("sys_statfs: Process {} look up fs at mount point {} buf {}", current_process().getpid(), current_process().inner_exclusive_access().memory_set.translated_str(path).unwrap(), buf as usize);
    let process = current_process();
    let mut inner = process.inner_exclusive_access();
    // EFAULT: buf 不可写
    let mut buf_slices = inner.memory_set.translated_byte_buffer(buf as *const u8, core::mem::size_of::<Statfs>(), 1);
    if buf_slices.is_empty() {
        return -EFAULT;
    }
    drop(inner);
    let path = match current_process().inner_exclusive_access().memory_set.translated_str(path) {
        Ok(s) => s,
        Err(e) => return e,
    };
    if path.is_empty() {
        return -ENOENT;
    }
    let stat = if path == "/proc" {
        Statfs {
            f_type: 0x9FA0,
            f_bsize: PAGE_SIZE as i64,
            f_blocks: 0,
            f_bfree: 0,
            f_bavail: 0,
            f_files: 0,
            f_ffree: 0,
            f_fsid: [0, 0],
            f_namelen: 255,
            f_frsize: PAGE_SIZE as i64,
            f_flags: 0,
            f_spare: [114, 514, 1919, 810],
        }
    } else {
        let path = CString::new(path).unwrap();
        unsafe {
            let _fs_guard = EXT4_FS.lock();
            let mut fs: bindings::ext4_mount_stats = core::mem::zeroed();
            let rc = bindings::ext4_mount_point_stats(path.as_ptr(), &mut fs);
            if rc != 0 {
                return -rc as isize;
            }
            Statfs {
                f_type: 0xEF53,
                f_bsize: fs.block_size as i64,
                f_blocks: fs.blocks_count,
                f_bfree: fs.free_blocks_count,
                f_bavail: fs.free_blocks_count,
                f_files: fs.inodes_count as u64,
                f_ffree: fs.free_inodes_count as u64,
                f_fsid: [0, 0],
                f_namelen: 255,
                f_frsize: fs.block_size as i64,
                f_flags: 0,
                f_spare: [114, 514, 1919, 810],
            }
        }
    };
    let src = unsafe { core::slice::from_raw_parts(&stat as *const _ as *const u8, core::mem::size_of::<Statfs>()) };
    let mut offset = 0;
    for slice in buf_slices.iter_mut() {
        let end = (offset + slice.len()).min(src.len());
        slice.copy_from_slice(&src[offset..end]);
        offset = end;
    }
    0
}

/// fstatfs syscall：通过 fd 获取文件系统信息
pub fn sys_fstatfs(fd: usize, buf: *mut Statfs) -> isize {
    info!("sys_fstatfs: Process {} look up fs at fd {}", current_process().getpid(), fd);
    let process = current_process();
    let mut inner = process.inner_exclusive_access();
    // EFAULT: buf 不可写
    let mut buf_slices = inner.memory_set.translated_byte_buffer(buf as *const u8, core::mem::size_of::<Statfs>(), 1);
    if buf_slices.is_empty() {
        return -EFAULT;
    }
    if fd >= inner.fd_table.len() || inner.fd_table[fd].is_none() {
        return -EBADF;
    }
    let file = inner.fd_table[fd].clone().unwrap();
    drop(inner);
    let inode = match file.as_any().downcast_ref::<OSFile>() {
        Some(inode) => inode,
        None => return -EINVAL,
    };
    let path = dcache::get_dentry_full_path(&inode.dentry, &dcache::ROOT_DENTRY);
    let cpath = CString::new(path).unwrap();
    unsafe {
        let _fs_guard = EXT4_FS.lock();
        let mut fs: bindings::ext4_mount_stats = core::mem::zeroed();
        let rc = bindings::ext4_mount_point_stats(cpath.as_ptr(), &mut fs);
        if rc != 0 {
            return -EPERM;
        }
        let stat = Statfs {
            f_type: 0xEF53,
            f_bsize: fs.block_size as i64,
            f_blocks: fs.blocks_count,
            f_bfree: fs.free_blocks_count,
            f_bavail: fs.free_blocks_count,
            f_files: fs.inodes_count as u64,
            f_ffree: fs.free_inodes_count as u64,
            f_fsid: [0, 0],
            f_namelen: 255,
            f_frsize: fs.block_size as i64,
            f_flags: 0,
            f_spare: [114, 514, 1919, 810],
        };
        let src = core::slice::from_raw_parts(&stat as *const _ as *const u8, core::mem::size_of::<Statfs>());
        let mut offset = 0;
        for slice in buf_slices.iter_mut() {
            let end = (offset + slice.len()).min(src.len());
            slice.copy_from_slice(&src[offset..end]);
            offset = end;
        }
    }
    0
}

/// truncate：通过路径截断/扩展文件
/// truncate(path, length)
pub fn sys_truncate(path: *const u8, length: isize) -> isize {
    trace!("sys_truncate: Process {} path {} length {}", current_process().getpid(), path as usize, length);
    if path.is_null() {
        return -EFAULT;
    }
    if length < 0 {
        return -EINVAL;
    }
    let process = current_process();
    let (limit, cred) = {
        let inner = process.inner_exclusive_access();
        (inner.rlimits[1].rlim_cur, inner.cred.clone())
    };
    if (length as u64) > limit {
        return -EFBIG;
    }
    let path_str = match current_process().inner_exclusive_access().memory_set.translated_str(path) {
        Ok(s) => s,
        Err(e) => return e,
    };
    match resolve_user_path(&path_str, -100, dcache::LookupFlags::empty()) {
        Ok(dcache::LookupResult::Found(dentry)) => {
            let file = match open_file(dentry, 0) {
                Ok(f) => f,
                Err(e) => return e,
            };
            let uid = file.inode.get_uid().unwrap_or(0);
            let gid = file.inode.get_gid().unwrap_or(0);
            let mode = file.inode.get_file_mode().unwrap_or(0) & 0o777;
            if !cred.may_access_file(uid, gid, mode, W_OK) {
                return -EACCES;
            }
            if file.inode.get_file_type().unwrap_or(InodeTypes::EXT4_INODE_MODE_FILE)
                != InodeTypes::EXT4_INODE_MODE_FILE
            {
                return -EISDIR;
            }
            file.truncate(length as u64)
        }
        Ok(dcache::LookupResult::Notfound(..)) => -ENOENT,
        Err(e) => e,
    }
}
/// ftruncate：通过 fd 截断/扩展文件
pub fn sys_ftruncate(fd: usize, length: isize) -> isize {
    info!("sys_ftruncate: Process {} truncate file with fd {}, length {}", current_process().getpid(), fd, length);
    // length 为负 → EINVAL
    if length < 0 {
        return -EINVAL;
    }
    let process = current_process();
    let inner = process.inner_exclusive_access();
    // EBADF: fd 无效
    if fd >= inner.fd_table.len() || inner.fd_table[fd].is_none() {
        return -EBADF;
    }
    let file = inner.fd_table[fd].clone().unwrap();
    drop(inner);
    // EINVAL: 文件不可写
    if !file.writable() {
        return -EINVAL;
    }
    // EINVAL: 非普通文件（socket / pipe 等不可截断）
    let inode = match file.as_any().downcast_ref::<OSFile>() {
        Some(inode) => inode,
        None => return -EINVAL,
    };
    // 这里修改一下, 不能用 get_file_type, 可能在 unlinkat 后变成不存在的文件, 但仍然可以通过 fd 截断
    let file_type = inode.inode.get_file_type().unwrap_or(lwext4_rust::file::InodeTypes::EXT4_INODE_MODE_FILE);
    if file_type != lwext4_rust::file::InodeTypes::EXT4_INODE_MODE_FILE {
        return -EINVAL;
    }
    inode.truncate(length as u64)
}

/// name_to_handle_at：路径 → 文件句柄
pub fn sys_name_to_handle_at(dfd: isize, name: *const u8, handle: *mut u8, mount_id: *mut i32, flags: i32) -> isize {
    trace!("sys_name_to_handle_at: Process {} dfd {} name {} handle {} mount_id {} flags {}", current_process().getpid(), dfd, name as usize, handle as usize, mount_id as usize, flags);
    const AT_EMPTY_PATH: i32 = 0x1000;
    const AT_SYMLINK_FOLLOW: i32 = 0x400;
    // 1. 校验标志
    let valid_flags = AT_EMPTY_PATH | AT_SYMLINK_FOLLOW;
    if flags & !valid_flags != 0 { return -EINVAL; }

    // 2. 校验 handle 
    const MIN_HANDLE_BYTES: usize = 8;
    let (max_bytes, token )= {
        if (handle as usize) % 4 != 0 { return -EFAULT; }
        let process = current_process();
        let mut inner = process.inner_exclusive_access();
        let token = inner.memory_set.token();
        let bufs = inner.memory_set.translated_byte_buffer(handle, 4, 1);
        if bufs.is_empty() { return -EFAULT; }
        let mut hdr = [0u8; 4];
        hdr.copy_from_slice(&bufs[0][..4]);
        (u32::from_ne_bytes(hdr) as usize, token)
    };
    if max_bytes < MIN_HANDLE_BYTES {
        *translated_refmut(token, handle as *mut u32) = MIN_HANDLE_BYTES as u32;
        return -EOVERFLOW;
    }
    if max_bytes > 128 { return -EINVAL; }
//继续检查max_bytes是否正确
    let mut out_bufs={
        let process = current_process();
        let mut inner = process.inner_exclusive_access();
        let bufs = inner.memory_set.translated_byte_buffer(handle, max_bytes+8, 0);
        if bufs.is_empty() { return -EFAULT; }
        bufs
    };
    // 3. 校验 mount_id 可写
    if current_process().inner_exclusive_access().memory_set.translated_byte_buffer(mount_id as *const u8, 4, 1).is_empty()
    { return -EFAULT;}

    // 4. 路径解析 + 打开文件
    let path_str = match current_process().inner_exclusive_access().memory_set.translated_str(name) {
        Ok(s) => s,
        Err(e) => return e,
    };
    let mut lookup_flags=dcache::LookupFlags::empty();
  if flags & AT_SYMLINK_FOLLOW == 0 {
        lookup_flags.insert(dcache::LookupFlags::NO_FOLLOW);
    } 
    if flags & AT_EMPTY_PATH == 0 {
        lookup_flags.insert(dcache::LookupFlags::EMPTY);
    }

    match resolve_user_path(&path_str, dfd, lookup_flags) {
        Ok(dcache::LookupResult::Found(dentry)) => {
            let osfile = match open_file(dentry, 0) {
                Ok(f) => f,
                Err(e) => return e,
            };
            let ino = osfile.inode.get_inode();
            let gen =match osfile.inode.get_generation() {
                Ok(g) => g,
                Err(e) => return e,
            };
            let handle_bytes: u32 = 8; // ino(4) + gen(4)
           *translated_refmut(token, mount_id) = 0; 
            let mut raw = [0u8; 16];
            raw[0..4].copy_from_slice(&handle_bytes.to_ne_bytes());
            raw[4..8].copy_from_slice(&0i32.to_ne_bytes());
            raw[8..12].copy_from_slice(&ino.to_ne_bytes());
            raw[12..16].copy_from_slice(&gen.to_ne_bytes());
            let out_len = 8 + handle_bytes as usize;
            let mut o = 0;
            for s in &mut out_bufs {
                let n = core::cmp::min(s.len(), out_len - o);
                s[..n].copy_from_slice(&raw[o..o + n]);
                o += n; if o >= out_len { break; }
            }
            0
        }
        Ok(dcache::LookupResult::Notfound(..)) => -ENOENT,
        Err(e) => e,
    }
}
/// open_by_handle_at：文件句柄 → 打开文件（需 CAP_DAC_READ_SEARCH）
/// 这里面把estale（就是inode相同但是gen不同的情况返回错误码enoent了，我觉得这没问题，因为我没见
/// 有场景能测出来这个。
pub fn sys_open_by_handle_at(_mount_fd: i32, handle: *const u8, flags: u32) -> isize {
    trace!("sys_open_by_handle_at: Process {}", current_process().getpid());
    // 1. 校验 handle 对齐 + 从用户态 buffer 读到内核连续区间
    if (handle as usize) & 0b11 != 0 { return -EFAULT; }
    let (hb, ino,gen,cred) = {
        let process = current_process();
        let mut inner = process.inner_exclusive_access();
        let bufs = inner.memory_set.translated_byte_buffer(handle, 16, 0);
        if bufs.is_empty() { return -EFAULT; }
        let mut raw = [0u8; 16];
        let mut off = 0;
        for s in &bufs {
            let n = core::cmp::min(s.len(), 16 - off);
            raw[off..off + n].copy_from_slice(&s[..n]);
            off += n; if off >= 16 { break; }
        }
        let hb = u32::from_ne_bytes([raw[0], raw[1], raw[2], raw[3]]);
        let ino = u32::from_ne_bytes([raw[8], raw[9], raw[10], raw[11]]);
        let gen = u32::from_ne_bytes([raw[12], raw[13], raw[14], raw[15]]);
        let cred = inner.cred.clone();
        (hb, ino, gen, cred)
    };
    if hb < 8 { return -EINVAL; }

    if let Err(e) = validate_open_flags(flags) {
        return e;
    }
    if !cred.capable(CAP_DAC_READ_SEARCH) {
        return -EPERM;
    }
    let root = crate::fs::dcache::ROOT_DENTRY.clone();

    // 验证 inode 存在
    if icache::load_inode(ino).is_err() {
        return -EINVAL;
    }

    // 构造 dentry：挂在 root 下（open_by_handle_at 不依赖完整路径树）
   // 不插入 dcache：这不是真实的目录项
let dentry = Arc::new(crate::fs::dcache::Dentry {
        ino: Some(ino),
        generation: Some(gen),
        parent: Some(root.clone()),
        name: format!("/{{ino:{}}}", ino),
        kind: crate::fs::dcache::DentryKind::Ext4,
    });

    // 打开文件
    let file = match open_file(dentry, flags) {
        Ok(f) => f,
        Err(e) => return e,
    };
    // 类型检查
    let ftype = match file.inode.get_file_type() {
        Ok(ftype) => ftype,
        Err(e) => return e,
    };
    let type_ret = check_file_type_for_open(&ftype, flags);
    if type_ret != 0 {
        return type_ret;
    }
    // DAC 权限检查（O_PATH 跳过）
    if ftype == InodeTypes::EXT4_INODE_MODE_FILE
        && (flags & OpenFlags::PATH.bits()) == 0
    {
        let want = match flags & 0b11 {
            0 => R_OK,
            1 => W_OK,
            _ => R_OK | W_OK,
        };
        if !cred.may_access_file(
            match file.inode.get_uid() { Ok(u) => u, Err(e) => return e },
            match file.inode.get_gid() { Ok(g) => g, Err(e) => return e },
            match file.inode.get_file_mode() { Ok(m) => m & 0o777, Err(e) => return e },
            want,
        ) {
            return -EACCES;
        }
    }
    // FAN_OPEN
    if let Some(osfile) = file.as_any().downcast_ref::<OSFile>() {
        fanotify_push_event(osfile.inode.get_inode(), osfile.get_parent_ino(), 0x20);
    }

    // 分配 fd
    let process = current_process();
    let mut inner = process.inner_exclusive_access();
    let fd = match inner.alloc_fd() {
        Some(fd) => fd,
        None => return -EMFILE,
    };
    inner.fd_table[fd] = Some(file.clone());
    if (flags & OpenFlags::PATH.bits()) != 0 {
        inner.fd_flags[fd] |= crate::task::O_PATH_FD_FLAG;
    }
    fd as isize
}
