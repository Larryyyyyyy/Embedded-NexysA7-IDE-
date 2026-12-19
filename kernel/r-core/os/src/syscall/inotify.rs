//! inotify 相关系统调用

use crate::task::current_process;
use crate::syscall::errno::*;

/// inotify_init1 系统调用
pub fn sys_inotify_init1(flags: usize) -> isize {
    trace!("sys_inotify_init1: flags {:#x}", flags);
    let process = current_process();
    let mut inner = process.inner_exclusive_access();
    let new_fd =  match inner.alloc_fd() {
        Some(fd) => fd,
        None => return -EMFILE,
    };
    if flags & 0x80000 != 0 { // O_CLOEXEC
        inner.fd_flags[new_fd] |= 1;
    }
    if flags & 0x800 != 0 { // O_NONBLOCK
        inner.fd_flags[new_fd] |= 0x800;
    }
    inner.fd_table[new_fd] = Some(alloc::sync::Arc::new(crate::fs::DummyFile::new_readonly()));
    new_fd as isize
}
/// inotify_add_watch 系统调用（桩：不支持 inotify 监视）
pub fn sys_inotify_add_watch(fd: isize, _pathname: *const u8, _mask: u32) -> isize {
    trace!("sys_inotify_add_watch: fd={}", fd);
    let process = current_process();
    let inner = process.inner_exclusive_access();
    if fd < 0 || fd as usize >= inner.fd_table.len() || inner.fd_table[fd as usize].is_none() {
        return -EBADF;
    }
    drop(inner);
    -ENOSYS
}
/// inotify_rm_watch 系统调用（桩：不支持 inotify 监视）
pub fn sys_inotify_rm_watch(fd: isize, _wd: i32) -> isize {
    trace!("sys_inotify_rm_watch: fd={}", fd);
    let process = current_process();
    let inner = process.inner_exclusive_access();
    if fd < 0 || fd as usize >= inner.fd_table.len() || inner.fd_table[fd as usize].is_none() {
        return -EBADF;
    }
    drop(inner);
    -ENOSYS
}
