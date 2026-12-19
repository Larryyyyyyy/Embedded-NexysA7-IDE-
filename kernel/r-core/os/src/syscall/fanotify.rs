//! fanotify 相关系统调用

use crate::fs::{FANOTIFY_GROUPS, FanotifyFile, FanotifyGroup, dcache, open_file, resolve_user_path};
use crate::sync::SpinLock;
use crate::syscall::errno::*;
use crate::task::current_process;
use alloc::vec::Vec;

/// fanotify_init 系统调用
pub fn sys_fanotify_init(flags: usize, event_f_flags: usize) -> isize {
    trace!("sys_fanotify_init: flags {:#x}, event_f_flags {:#x}", flags, event_f_flags);
    // class 位校验：FAN_CLASS_NOTIF(0x00) / CONTENT(0x04) / PRE_CONTENT(0x08) 三选一
    const CLASS_MASK: usize = 0x0C;
    let class = flags & CLASS_MASK;
    if class != 0 && class != 0x04 && class != 0x08 {
        return -EINVAL;
    }
    // 拒绝未知标志位
    const VALID_FLAGS: usize = 0x0001 | 0x0002 | 0x0004 | 0x0008
        | 0x0010 | 0x0020 | 0x0100 | 0x0200 | 0x0400 | 0x0800;
    if flags & !VALID_FLAGS != 0 {
        return -EINVAL;
    }
    let process = current_process();
    let mut inner = process.inner_exclusive_access();
    let new_fd =  match inner.alloc_fd() {
        Some(fd) => fd,
        None => return -EMFILE,
    };
    let group = alloc::sync::Arc::new(FanotifyGroup {
        events: SpinLock::new(Vec::new()),
        marks: SpinLock::new(Vec::new()),
    });
    let mut fanotify_groups = FANOTIFY_GROUPS.lock();
    fanotify_groups.push(alloc::sync::Arc::downgrade(&group));
    if flags & 0x0001 != 0 { // FAN_CLOEXEC
        inner.fd_flags[new_fd] |= 1;
    }
    inner.fd_table[new_fd] = Some(alloc::sync::Arc::new(FanotifyFile::new(group)));
    new_fd as isize
}

/// fanotify_mark 系统调用
pub fn sys_fanotify_mark(fd: isize, flags: usize, mask: u64, dirfd: isize, pathname: *const u8) -> isize {
    trace!("sys_fanotify_mark: fd {}, flags {:#x}, mask {:#x}, dirfd {}, pathname {:?}", fd, flags, mask, dirfd, pathname);
    const FAN_MARK_ADD: usize = 0x0001;
    const FAN_MARK_REMOVE: usize = 0x0002;
    const FAN_MARK_FLUSH: usize = 0x0080;
    const FAN_MARK_MOUNT: usize = 0x0010;
    const FAN_MARK_FILESYSTEM: usize = 0x0100;
    const FAN_MARK_DONT_FOLLOW: usize = 0x0004;
    const FAN_MARK_ONLYDIR: usize = 0x0008;
    const FAN_MARK_IGNORED_MASK: usize = 0x0020;
    const FAN_MARK_IGNORED_SURV_MODIFY: usize = 0x0040;
    const FAN_MARK_EVICTABLE: usize = 0x0200;
    // 检查 flags 合法性
    const MARK_VALID_FLAGS: usize = FAN_MARK_ADD | FAN_MARK_REMOVE | FAN_MARK_DONT_FOLLOW
        | FAN_MARK_ONLYDIR | FAN_MARK_MOUNT | FAN_MARK_IGNORED_MASK
        | FAN_MARK_IGNORED_SURV_MODIFY | FAN_MARK_FLUSH | FAN_MARK_FILESYSTEM
        | FAN_MARK_EVICTABLE;
    if flags & !MARK_VALID_FLAGS != 0 {
        return -EINVAL;
    }
    if flags & (FAN_MARK_ADD | FAN_MARK_REMOVE | FAN_MARK_FLUSH) == 0 {
        return -EINVAL; // 必须指定 ADD/REMOVE/FLUSH 之一
    }
    // 检查 fd 有效性
    let process = current_process();
    let inner = process.inner_exclusive_access();
    if fd < 0 || fd as usize >= inner.fd_table.len() || inner.fd_table[fd as usize].is_none() {
        return -EBADF;
    }
    let group;
    if let Some(file) = &inner.fd_table[fd as usize] {
        if let Some(file) = file.as_any().downcast_ref::<FanotifyFile>() {
            group = file.group.clone();
        }
        else {
            return -EINVAL; // fd 不是 fanotify 实例
        }
    }
    else {
        panic!("Computer science does not exist.");
    }
    drop(inner);
    // FLUSH 操作不需要 pathname
    if flags & FAN_MARK_FLUSH != 0 {
        return 0;
    }
    // 解析路径
    let path_str = match current_process().inner_exclusive_access().memory_set.translated_str(pathname) {
        Ok(s) => s,
        Err(e) => return e,
    };
    if path_str.is_empty() {
        // 如果没指定路径，需要 FAN_MARK_MOUNT 或 FAN_MARK_FILESYSTEM
        if pathname.is_null() && (flags & (FAN_MARK_MOUNT | FAN_MARK_FILESYSTEM) != 0) {
            return 0;
        }
        return -EFAULT;
    }

    let mut lu_flags = dcache::LookupFlags::empty();
    if flags & FAN_MARK_DONT_FOLLOW != 0 {
        lu_flags.insert(dcache::LookupFlags::NO_FOLLOW);
    }
    if flags & FAN_MARK_ONLYDIR != 0 {
        lu_flags.insert(dcache::LookupFlags::DIRECTORY);
    }

    let ino = match resolve_user_path(&path_str, dirfd, lu_flags) {
        Ok(dcache::LookupResult::Found(dentry)) => {
            let osfile = match open_file(dentry, 0) {
                Ok(f) => f,
                Err(e) => return e,
            };
            osfile.inode.get_inode()
        }
        Ok(dcache::LookupResult::Notfound(..)) => return -ENOENT,
        Err(e) => return e,
    };

    let mut marks = group.marks.lock();
    // 存储/更新 mark（以 ino 为键）
    if flags & FAN_MARK_ADD != 0 {
        // 同 ino 合并 mask，不替换
        if let Some((_, existing)) = marks.iter_mut().find(|(i, _)| *i == ino) {
            *existing |= mask;
        } else {
            marks.push((ino, mask));
        }
    } else if flags & FAN_MARK_REMOVE != 0 {
        for (i, m) in marks.iter_mut() {
            if *i == ino {
                *m &= !mask;
            }
        }
        marks.retain(|(_, m)| *m != 0);
    }
    0
}
