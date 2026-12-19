//! klog 相关系统调用

use alloc::vec::Vec;

use crate::config::LOG_BUFFER_SIZE;
use crate::syscall::errno::*;
use crate::task::{KLOG, block_current_and_run_next, current_process};

/// syslog syscall
pub fn sys_syslog(action: i32, buf: *const u8, len: i32) -> isize {
    trace!("sys_syslog: Process {} syslog with action {}, len {}", current_process().getpid(), action, len);
    const SYSLOG_ACTION_READ: i32 = 2;
    const SYSLOG_ACTION_READ_ALL: i32 = 3;
    const SYSLOG_ACTION_READ_CLEAR: i32 = 4;
    const SYSLOG_ACTION_CLEAR: i32 = 5;
    const SYSLOG_ACTION_SIZE_UNREAD: i32 = 9;
    const SYSLOG_ACTION_SIZE_BUFFER: i32 = 10;
    if action > 10 || action < 0 {
        return -EINVAL;
    }
    if (action == SYSLOG_ACTION_READ || action == SYSLOG_ACTION_READ_ALL || action == SYSLOG_ACTION_READ_CLEAR) && len < 0 {
        return -EINVAL;
    }
    let cur_uid = current_process().inner_exclusive_access().cred.euid;
    if (action != SYSLOG_ACTION_READ_ALL && action != SYSLOG_ACTION_SIZE_BUFFER) && cur_uid != 0 {
        return -EPERM;
    }
    match action {
        SYSLOG_ACTION_SIZE_BUFFER => {
            LOG_BUFFER_SIZE as isize
        },
        SYSLOG_ACTION_SIZE_UNREAD => {
            let klog = KLOG.lock();
            if klog.head >= klog.tail {
                (klog.head - klog.tail) as isize
            } else {
                (LOG_BUFFER_SIZE - klog.tail + klog.head) as isize
            }
        },
        SYSLOG_ACTION_READ => {
            if buf.is_null() || len <= 0 { return -EINVAL; }
            loop {
                let mut klog = KLOG.lock();
                if klog.head != klog.tail {
                    let mut temp_vec = Vec::new();
                    let mut current = klog.tail;
                    while current != klog.head {
                        temp_vec.push(klog.buffer[current]);
                        current = (current + 1) % LOG_BUFFER_SIZE;
                    }
                    let read_len = temp_vec.len().min(len as usize);
                    klog.tail = (klog.tail + read_len) % LOG_BUFFER_SIZE;
                    return read_len as isize;
                }
                drop(klog);
                block_current_and_run_next();
            }
        },
        SYSLOG_ACTION_CLEAR => {
            let mut klog = KLOG.lock();
            klog.head = 0;
            klog.tail = 0;
            0
        },
        SYSLOG_ACTION_READ_ALL | SYSLOG_ACTION_READ_CLEAR => {
            if buf.is_null() || len == 0 {
                return -EINVAL;
            }
            let mut klog = KLOG.lock();
            let mut temp_vec = Vec::new();
            let mut current = klog.tail;
            while current != klog.head {
                temp_vec.push(klog.buffer[current]);
                current = (current + 1) % LOG_BUFFER_SIZE;
            }
            let read_len = temp_vec.len().min(len as usize);
            if read_len == 0 {
                return 0;
            }
            let process = current_process();
            let mut inner = process.inner_exclusive_access();
            let user_buffers = inner.memory_set.translated_byte_buffer(buf, read_len, 1);
            drop(inner);
            if user_buffers.is_empty() {
                return -EFAULT;
            }

            let mut src_offset = 0;
            for user_buf in user_buffers {
                let copy_size = user_buf.len();
                if src_offset + copy_size <= temp_vec.len() {
                    user_buf.copy_from_slice(&temp_vec[src_offset .. src_offset + copy_size]);
                    src_offset += copy_size;
                }
            }
            if action == SYSLOG_ACTION_READ_CLEAR {
                klog.tail = (klog.tail + read_len) % LOG_BUFFER_SIZE;
            }
            read_len as isize
        },
        _ => {
            -EINVAL
        }
    }
}
