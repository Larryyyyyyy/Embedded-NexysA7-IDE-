//! 同步相关系统调用

use crate::mm::translated_refmut;
use crate::sync::{Condvar, Mutex, MutexBlocking, MutexSpin, Semaphore};
use crate::task::{current_process, current_task, current_user_token};
use crate::syscall::errno::*;
use alloc::{sync::Arc, vec};

/// mutex create syscall
pub fn sys_mutex_create(blocking: bool) -> isize {
    trace!("sys_mutex_create: Process {} create a {} mutex", current_process().getpid(), if blocking { "blocking" } else { "spin" });
    let process = current_process();
    let mutex: Option<Arc<dyn Mutex>> = if !blocking {
        Some(Arc::new(MutexSpin::new()))
    } else {
        Some(Arc::new(MutexBlocking::new()))
    };
    let mut process_inner = process.inner_exclusive_access();
    if let Some(id) = process_inner
        .mutex_list
        .iter()
        .enumerate()
        .find(|(_, item)| item.is_none())
        .map(|(id, _)| id)
    {
        process_inner.mutex_list[id] = mutex;
        id as isize
    } else {
        process_inner.mutex_list.push(mutex);
        process_inner.mutex_list.len() as isize - 1
    }
}
/// mutex lock syscall
pub fn sys_mutex_lock(mutex_id: usize) -> isize {
    trace!("sys_mutex_lock: Process {} lock mutex with id {}", current_process().getpid(), mutex_id);
    let process = current_process();
    let mut process_inner = process.inner_exclusive_access();
    let tid = current_task().unwrap().inner_exclusive_access().res.as_ref().unwrap().tid;
    while tid >= process_inner.need.len() {
        for _ in 0..100 {
            process_inner.need.push(vec![0; /* mutex_count + sem_count */ 100]);
        }
    }
    if process_inner.enable_deadlock_detect {
        if process.check_deadlock(&process_inner, tid, mutex_id) {
            return -0xdead;
        }
    }
    let mutex = Arc::clone(process_inner.mutex_list[mutex_id].as_ref().unwrap());
    drop(process_inner);
    drop(process);
    mutex.lock();
    0
}
/// mutex unlock syscall
pub fn sys_mutex_unlock(mutex_id: usize) -> isize {
    trace!("sys_mutex_unlock: Process {} unlock mutex with id {}", current_process().getpid(), mutex_id);
    let process = current_process();
    let process_inner = process.inner_exclusive_access();
    let mutex = Arc::clone(process_inner.mutex_list[mutex_id].as_ref().unwrap());
    drop(process_inner);
    drop(process);
    mutex.unlock();
    0
}
/// semaphore create syscall
pub fn sys_semaphore_create(res_count: usize) -> isize {
    trace!("sys_semaphore_create: Process {} create a semaphore with resource count {}", current_process().getpid(), res_count);
    let process = current_process();
    let mut process_inner = process.inner_exclusive_access();
    let id = if let Some(id) = process_inner
        .semaphore_list
        .iter()
        .enumerate()
        .find(|(_, item)| item.is_none())
        .map(|(id, _)| id)
    {
        process_inner.semaphore_list[id] = Some(Arc::new(Semaphore::new(res_count)));
        id
    } else {
        process_inner
            .semaphore_list
            .push(Some(Arc::new(Semaphore::new(res_count))));
        process_inner.semaphore_list.len() - 1
    };
    id as isize
}
/// semaphore up syscall
pub fn sys_semaphore_up(sem_id: usize) -> isize {
    trace!("sys_semaphore_up: Process {} up semaphore with id {}", current_process().getpid(), sem_id);
    let process = current_process();
    let process_inner = process.inner_exclusive_access();
    let mutex_count = process_inner.mutex_list.len();
    let deadlock_detect = process_inner.enable_deadlock_detect;
    let sem = Arc::clone(process_inner.semaphore_list[sem_id].as_ref().unwrap());
    drop(process_inner);
    sem.up(sem_id + mutex_count, deadlock_detect);
    0
}
/// semaphore down syscall
pub fn sys_semaphore_down(sem_id: usize) -> isize {
    trace!("sys_semaphore_down: Process {} down semaphore with id {}", current_process().getpid(), sem_id);
    let process = current_process();
    let mut process_inner = process.inner_exclusive_access();
    let mutex_count = process_inner.mutex_list.len();
    // let sem_count = process_inner.semaphore_list.len();
    let tid = current_task().unwrap().inner_exclusive_access().res.as_ref().unwrap().tid;
    let deadlock_detect = process_inner.enable_deadlock_detect;
    if deadlock_detect {
        while tid >= process_inner.need.len() {
            for _ in 0..100 {
                process_inner.need.push(vec![0; /* mutex_count + sem_count */ 100]);
            }
        }
        process_inner.need[tid][sem_id + mutex_count] += 1;
        if process.check_deadlock(&process_inner, tid, sem_id + mutex_count) {
            process_inner.need[tid][sem_id + mutex_count] -= 1;
            return -0xdead;
        }
    }
    let sem = Arc::clone(process_inner.semaphore_list[sem_id].as_ref().unwrap());
    drop(process_inner);
    sem.down(sem_id + mutex_count, deadlock_detect);
    0
}
/// condvar create syscall
pub fn sys_condvar_create() -> isize {
    trace!("sys_condvar_create: Process {} create a condition variable", current_process().getpid());
    let process = current_process();
    let mut process_inner = process.inner_exclusive_access();
    let id = if let Some(id) = process_inner
        .condvar_list
        .iter()
        .enumerate()
        .find(|(_, item)| item.is_none())
        .map(|(id, _)| id)
    {
        process_inner.condvar_list[id] = Some(Arc::new(Condvar::new()));
        id
    } else {
        process_inner
            .condvar_list
            .push(Some(Arc::new(Condvar::new())));
        process_inner.condvar_list.len() - 1
    };
    id as isize
}
/// condvar signal syscall
pub fn sys_condvar_signal(condvar_id: usize) -> isize {
    trace!("sys_condvar_signal: Process {} signal condition variable with id {}", current_process().getpid(), condvar_id);
    let process = current_process();
    let process_inner = process.inner_exclusive_access();
    let condvar = Arc::clone(process_inner.condvar_list[condvar_id].as_ref().unwrap());
    drop(process_inner);
    condvar.signal();
    0
}
/// condvar wait syscall
pub fn sys_condvar_wait(condvar_id: usize, mutex_id: usize) -> isize {
    trace!("sys_condvar_wait: Process {} wait on condition variable with id {} using mutex with id {}", current_process().getpid(), condvar_id, mutex_id);
    let process = current_process();
    let process_inner = process.inner_exclusive_access();
    let condvar = Arc::clone(process_inner.condvar_list[condvar_id].as_ref().unwrap());
    let mutex = Arc::clone(process_inner.mutex_list[mutex_id].as_ref().unwrap());
    drop(process_inner);
    condvar.wait(mutex);
    0
}
/// enable deadlock detection syscall
pub fn sys_enable_deadlock_detect(enabled: usize) -> isize {
    trace!("sys_enable_deadlock_detect: Process {} set deadlock detection to {}", current_process().getpid(), enabled != 0);
    let process = current_process();
    let mut process_inner = process.inner_exclusive_access();
    process_inner.enable_deadlock_detect = enabled != 0;
    0
}

pub fn sys_set_robust_list(list_head: usize, len: usize) -> isize {
    info!("sys_set_robust_list: task tid={} set robust list head={:#x} len={}", current_task().unwrap().tid, list_head, len);
    const ROBUST_LIST_HEAD_LEN: usize = 24;
    if len != ROBUST_LIST_HEAD_LEN {
        return -EINVAL;
    }
    let task = current_task().unwrap();
    let mut task_inner = task.inner_exclusive_access();
    task_inner.robust_list_head = list_head;
    task_inner.robust_list_len = len;
    0
}

/// get_robust_list：获取指定线程的 robust list
pub fn sys_get_robust_list(tid: i32, head_ptr: *mut usize, len_ptr: *mut usize) -> isize {
    trace!("sys_get_robust_list: tid={} head_ptr = {} len_ptr = {}", tid, head_ptr as usize, len_ptr as usize);
    if head_ptr.is_null() || len_ptr.is_null() {
        return -EFAULT;
    }
    let task = if tid == 0 {
        current_task().unwrap()
    } else {
        match crate::task::tid2task(tid as usize) {
            Some(t) => t,
            None => return -ESRCH,
        }
    };
    if task.process.upgrade().is_none() {
        return -ESRCH;
    }
    let (head, len) = {
        let task_inner = task.inner_exclusive_access();
        (task_inner.robust_list_head, task_inner.robust_list_len)
    };
    let token = current_user_token();
    let process = current_process();
    if process.inner_exclusive_access().memory_set.translated_byte_buffer(head_ptr as *const u8, core::mem::size_of::<usize>(), 1).is_empty() {
        return -EFAULT;
    }
    if process.inner_exclusive_access().memory_set.translated_byte_buffer(len_ptr as *const u8, core::mem::size_of::<usize>(), 1).is_empty() {
        return -EFAULT;
    }
    *translated_refmut(token, head_ptr) = head;
    *translated_refmut(token, len_ptr) = len;
    0
}
