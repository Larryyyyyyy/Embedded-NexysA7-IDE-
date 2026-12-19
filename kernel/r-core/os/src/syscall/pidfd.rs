//! pidfd 相关系统调用

use crate::fs::PidFile;
use crate::task::{SignalFlags, current_process, is_rt_signal, pid2process, wakeup_task, RLIMIT_SIGPENDING};
use crate::syscall::errno::*;
use alloc::sync::Arc;
use alloc::vec::Vec;

/// pidfd_open 系统调用
pub fn sys_pidfd_open(pid: usize, flags: usize) -> isize {
    trace!("sys_pidfd_open: Process{} pid {} flags {}", current_process().getpid(), pid, flags);
    if flags != 0 {
        return -EINVAL;
    }
    if (pid as isize) < 0 {
        return -EINVAL;
    }
    let process = current_process();
    let mut inner = process.inner_exclusive_access();
    if let Some(process) = pid2process(pid) {
        let new_fd =  match inner.alloc_fd() {
            Some(fd) => fd,
            None => return -EMFILE,
        };
        inner.fd_table[new_fd] = Some(Arc::new(PidFile::new(process)));
        new_fd as isize
    }
    else {
        -ESRCH
    }
}
/// pidfd_getfd 系统调用
pub fn sys_pidfd_getfd(pidfd: usize, target_fd: usize, flags: usize) -> isize {
    trace!("sys_pidfd_getfd: Process {} pidfd {} target_fd {} flags {}", current_process().getpid(), pidfd, target_fd, flags);
    if flags != 0 {
        return -EINVAL;
    }
    let process = current_process();
    let uid;
    let target_process = {
        let inner = process.inner_exclusive_access();
        uid = inner.cred.uid;
        if pidfd >= inner.fd_table.len() {
            return -EBADF;
        }
        let file = match &inner.fd_table[pidfd] {
            Some(f) => f.clone(),
            None => return -EBADF,
        };
        let pid_file = match file.as_any().downcast_ref::<PidFile>() {
            Some(pf) => pf,
            None => return -ESRCH,
        };
        pid_file.process.clone()
    };
    let file_to_steal = {
        let target_inner = target_process.inner_exclusive_access();
        if target_inner.cred.uid != uid {
            return -EPERM;
        }
        if target_fd >= target_inner.fd_table.len() {
            return -EBADF;
        }
        match &target_inner.fd_table[target_fd] {
            Some(f) => f.clone(),
            None => return -EBADF,
        }
    };
    let mut inner = process.inner_exclusive_access();
    let new_fd = match inner.alloc_fd() {
        Some(fd) => fd,
        None => return -EMFILE,
    };
    inner.fd_table[new_fd] = Some(file_to_steal);
    new_fd as isize
}
/// pidfd版
pub fn sys_pidfd_send_signal(pidfd: usize, signal: usize, info: *const u8, flags: usize) -> isize {
    trace!("sys_pidfd_send_signal: Process {} pidfd {} signal {} info {} flags {}", current_process().getpid(), pidfd, signal, info as usize, flags);
    if flags != 0 {
        return -EINVAL;
    }
    let process = current_process();
    let uid;
    let euid;
    let target_process = {
        let inner = process.inner_exclusive_access();
        uid = inner.cred.uid;
        euid = inner.cred.euid;
        if pidfd >= inner.fd_table.len() {
            return -EBADF;
        }
        let file = match &inner.fd_table[pidfd] {
            Some(f) => f.clone(),
            None => return -EBADF,
        };
        let pid_file = match file.as_any().downcast_ref::<PidFile>() {
            Some(pf) => pf,
            None => return -ESRCH,
        };
        pid_file.process.clone()
    };
    let target_uid = target_process.inner_exclusive_access().cred.uid;
    let target_euid = target_process.inner_exclusive_access().cred.euid;
    if !(uid == target_uid || uid == target_euid || euid == target_uid || euid == target_euid) {
        return -EPERM;
    }
    if signal == 0 {
        return 0;
    }
    if signal > 64 {
        return -EINVAL;
    }
    let flag = match SignalFlags::from_bits(1u64 << (signal - 1)) {
        Some(f) => f,
        None => return -EINVAL,
    };
    let mut target_inner = target_process.inner_exclusive_access();
    if is_rt_signal(signal)
        && target_inner.rt_queued_total() >= target_inner.rlimits[RLIMIT_SIGPENDING].rlim_cur as usize
    {
        return -EAGAIN;
    }
    target_inner.enqueue_signal(flag);
    let tasks: Vec<_> = target_inner.tasks.iter().filter_map(|t| t.clone()).collect();
    drop(target_inner);
    // 找一个倒霉线程处理信号
    let mut target_task = None;
    for task in &tasks {
        let task_inner = task.inner_exclusive_access();
        if (task_inner.signals_mask & flag).bits() == 0
            || flag == SignalFlags::SIGKILL
            || flag == SignalFlags::SIGSTOP
        {
            target_task = Some(task.clone());
            drop(task_inner);
            break;
        }
        drop(task_inner);
    }
    if let Some(task) = target_task {
        wakeup_task(task);
    }
    0
}
