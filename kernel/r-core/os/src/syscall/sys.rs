//! Implementation of system information related syscalls

use crate::board::clock_freq;
use crate::mm::translated_refmut;
use crate::task::{GLOBAL_UTS, SysInfo, UtsName, current_process, current_user_token};
use crate::syscall::errno::*;
use crate::timer::get_time;

/// Get system information
pub fn sys_uname(buf: *mut u8) -> isize {
    info!("sys_uname: Process {} get system information", current_process().getpid());
    let process = current_process();
    let mut inner = process.inner_exclusive_access();
    let user_buf = inner.memory_set.translated_byte_buffer(buf, core::mem::size_of::<UtsName>(), 0);
    if user_buf.is_empty() {
        return -EFAULT;
    }
    let uts_name = GLOBAL_UTS.lock().clone();
    let uts_name_ptr = &uts_name as *const _ as *const u8;
    let mut current_offset = 0;
    for byte in user_buf.into_iter() {
        let chunk_len = byte.len();
        unsafe {
            byte.copy_from_slice(core::slice::from_raw_parts(
                uts_name_ptr.add(current_offset),
                chunk_len,
            ));
        }
        current_offset += chunk_len;
    }
    0
}
/// sethostname syscall: 设置系统主机名
pub fn sys_sethostname(name_ptr: *const u8, len: usize) -> isize {
    trace!("sys_sethostname: Process {} name_ptr {:?}, len {}", current_process().getpid(), name_ptr, len);
    if len > 64 {
        return -EINVAL; 
    }
    let process = current_process();
    let inner = process.inner_exclusive_access();
    if inner.cred.uid != 0 {
        return -EPERM;
    }
    drop(inner);
    if name_ptr.is_null() {
        return -EFAULT;
    }
    let process = current_process();
    let mut inner = process.inner_exclusive_access();
    let buffers = inner.memory_set.translated_byte_buffer(name_ptr, len, 0);
    if buffers.is_empty() && len > 0 {
        return -EFAULT;
    }
    let mut sethost_buf = [0u8; 65];
    let mut curr_idx = 0;
    for buf in buffers {
        let copy_len = buf.len();
        sethost_buf[curr_idx..curr_idx + copy_len].copy_from_slice(buf);
        curr_idx += copy_len;
    }
    if curr_idx != len {
        return -EFAULT;
    }
    let mut uts = GLOBAL_UTS.lock();
    uts.nodename = sethost_buf;
    0
}
/// setdomainname syscall: 设置系统域名
pub fn sys_setdomainname(name_ptr: *const u8, len: usize) -> isize {
    trace!("sys_setdomainname: Process {} name_ptr {:?}, len {}", current_process().getpid(), name_ptr, len);
    if len > 64 {
        return -EINVAL; 
    }
    let process = current_process();
    let inner = process.inner_exclusive_access();
    if inner.cred.uid != 0 {
        return -EPERM;
    }
    drop(inner);
    if name_ptr.is_null() {
        return -EFAULT;
    }
    let process = current_process();
    let mut inner = process.inner_exclusive_access();
    let buffers = inner.memory_set.translated_byte_buffer(name_ptr, len, 0);
    if buffers.is_empty() && len > 0 {
        return -EFAULT;
    }
    let mut sethost_buf = [0u8; 65];
    let mut curr_idx = 0;
    for buf in buffers {
        let copy_len = buf.len();
        sethost_buf[curr_idx..curr_idx + copy_len].copy_from_slice(buf);
        curr_idx += copy_len;
    }
    if curr_idx != len {
        return -EFAULT;
    }
    let mut uts = GLOBAL_UTS.lock();
    uts.domainname = sethost_buf;
    0
}
/// Generatre random data
pub fn sys_getrandom(buf: *mut u8, buflen: usize, flags: u32) -> isize {
    info!("sys_getrandom: Process {} get random data with buf {} buflen {} flags {}", current_process().getpid(), buf as usize, buflen, flags);
    const GRND_NONBLOCK: u32 = 0x0001;
    const GRND_RANDOM: u32 = 0x0002;
    const GRND_INSECURE: u32 = 0x0004;
    if buflen == 0 {
        return 0;
    }
    if (buf as isize) < 0 {
        return -EFAULT;
    }
    if buf.is_null() {
        return -EFAULT;
    }
    let allowed_flags = GRND_NONBLOCK | GRND_RANDOM | GRND_INSECURE;
    if (flags & !allowed_flags) != 0 {
        return -EINVAL;
    }
    let mut seed = get_time() as u64;
    if seed == 0 {
        seed = 0x1145141919810;
    }
    let process = current_process();
    let mut inner = process.inner_exclusive_access();
    let user_buf = inner.memory_set.translated_byte_buffer(buf, buflen, 1);
    if user_buf.is_empty() && buflen > 0 {
        return -EFAULT;
    }
    let mut global_offset = 0;
    for slice in user_buf {
        for byte in slice.iter_mut() {
            if global_offset >= buflen {
                break;
            }
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            *byte = (seed & 0xFF) as u8;
            global_offset += 1;
        }
    }
    buflen as isize
}
/// sysinfo syscall
pub fn sys_sysinfo(info: *mut u8) -> isize {
    trace!("sys_sysinfo: Process {} get system info", current_process().getpid());
    let info_size = core::mem::size_of::<SysInfo>();
    let binding = current_process();
    let mut inner = binding.inner_exclusive_access();
    let user_buf = inner.memory_set.translated_byte_buffer(info, info_size, 1);
    drop(inner);
    if user_buf.is_empty() {
        return -EFAULT;
    }
    let sys_info = SysInfo {
        uptime: (get_time() / clock_freq()) as i64,
        loads: [0, 0, 0],
        totalram: 128 * 1024 * 1024,  // 128 MB
        freeram: 64 * 1024 * 1024,   // 64 MB
        sharedram: 0,
        bufferram: 0,
        totalswap: 0,
        freeswap: 0,
        procs: 4,
        totalhigh: 0,
        freehigh: 0,
        mem_unit: 1,
    };
    let info_ptr = &sys_info as *const _ as *const u8;
    let mut current_offset = 0;
    for byte in user_buf.into_iter() {
        let chunk_len = byte.len();
        unsafe {
            byte.copy_from_slice(core::slice::from_raw_parts(
                info_ptr.add(current_offset),
                chunk_len,
            ));
        }
        current_offset += chunk_len;
    }
    0
}
/// getcpu 系统调用：获取当前 CPU 和 NUMA 节点
pub fn sys_getcpu(cpu: *mut u32, node: *mut u32) -> isize {
    trace!("sys_getcpu: Process {} cpu {} node {}", current_process().getpid(), cpu as usize, node as usize);
    let token = current_user_token();
    {
        let process_gc = current_process();
        let mut inner_gc = process_gc.inner_exclusive_access();
        if !cpu.is_null() {
            if inner_gc.memory_set.translated_byte_buffer(cpu as *const u8, core::mem::size_of::<u32>(), 1).is_empty() {
                return -EFAULT;
            }
        }
        if !node.is_null() {
            if inner_gc.memory_set.translated_byte_buffer(node as *const u8, core::mem::size_of::<u32>(), 1).is_empty() {
                return -EFAULT;
            }
        }
    }
    if !cpu.is_null() {
        *translated_refmut(token, cpu) = 0;
    }
    if !node.is_null() {
        *translated_refmut(token, node) = 0;
    }
    0
}
