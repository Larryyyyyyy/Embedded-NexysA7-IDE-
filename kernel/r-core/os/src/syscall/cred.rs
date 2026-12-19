//! UID/GID/capability 相关系统调用

use crate::fs::{CapUserData, CapUserHeader, LINUX_CAPABILITY_VERSION_1, LINUX_CAPABILITY_VERSION_2, LINUX_CAPABILITY_VERSION_3};
use crate::mm::{ translated_ref, translated_refmut};
use crate::syscall::errno::*;
use crate::task::{
    Cred,
    CAP_MASK_ALL, CAP_SETPCAP,
    current_process, current_user_token, parse_id_arg, pid2process,
};
use alloc::vec::Vec;

/// getuid syscall
pub fn sys_getuid() -> isize {
    info!("sys_getuid: Process {} get uid", current_process().getpid());
    let process = current_process();
    let inner = process.inner_exclusive_access();
    inner.cred.uid as isize
}

/// geteuid syscall
pub fn sys_geteuid() -> isize {
    info!("sys_geteuid: Process {} get euid", current_process().getpid());
    let process = current_process();
    let inner = process.inner_exclusive_access();
    inner.cred.euid as isize
}

/// getgid syscall
pub fn sys_getgid() -> isize {
    info!("sys_getgid: Process {} get gid", current_process().getpid());
    let process = current_process();
    let  inner = process.inner_exclusive_access();
    inner.cred.gid as isize
}

/// getegid syscall
pub fn sys_getegid() -> isize {
    info!("sys_getegid: Process {} get egid", current_process().getpid());
    let process = current_process();
    let inner = process.inner_exclusive_access();
    inner.cred.egid as isize
}

/// setregid
pub fn sys_setregid(rgid: i32, egid: i32) -> isize {
    trace!("sys_setregid: Process {} set rgid {:?} egid {:?}", current_process().getpid(), rgid, egid);
    let rgid = match parse_id_arg(rgid) {
        Ok(v) => v,
        Err(e) => return e,
    };
    let egid = match parse_id_arg(egid) {
        Ok(v) => v,
        Err(e) => return e,
    };
    let ret = match current_process().inner_exclusive_access().cred.apply_setregid(rgid, egid) {
        Ok(()) => 0,
        Err(e) => e,
    };
    trace!("sys_setregid: result={}", ret);
    ret
}

/// setgid
pub fn sys_setgid(gid: i32) -> isize {
    trace!("sys_setgid: Process {} set gid {}", current_process().getpid(), gid);
    if gid < 0 {
        return -EINVAL;
    }
    let ret = match current_process()
        .inner_exclusive_access()
        .cred
        .apply_setgid(gid as u32)
    {
        Ok(()) => 0,
        Err(e) => e,
    };
    trace!("sys_setgid: result={}", ret);
    ret
}

/// setreuid
pub fn sys_setreuid(ruid: i32, euid: i32) -> isize {
    trace!("sys_setreuid: Process {} set ruid {:?} euid {:?}", current_process().getpid(), ruid, euid);
    let ruid = match parse_id_arg(ruid) {
        Ok(v) => v,
        Err(e) => return e,
    };
    let euid = match parse_id_arg(euid) {
        Ok(v) => v,
        Err(e) => return e,
    };
    let ret = match current_process()
        .inner_exclusive_access()
        .cred
        .apply_setreuid(ruid, euid)
    {
        Ok(()) => 0,
        Err(e) => e,
    };
    trace!("sys_setreuid: result={}", ret);
    ret
}

/// setuid
pub fn sys_setuid(uid: i32) -> isize {
    trace!("sys_setuid: Process {} set uid {}", current_process().getpid(), uid);
    if uid < 0 {
        return -EINVAL;
    }
    let ret = match current_process()
        .inner_exclusive_access()
        .cred
        .apply_setuid(uid as u32)
    {
        Ok(()) => 0,
        Err(e) => e,
    };
    trace!("sys_setuid: result={}", ret);
    ret
}

/// setresuid
pub fn sys_setresuid(ruid: i32, euid: i32, suid: i32) -> isize {
    trace!("sys_setresuid: Process {} set ruid {} euid {} suid {}", current_process().getpid(), ruid, euid, suid);
    let ruid = match parse_id_arg(ruid) {
        Ok(v) => v,
        Err(e) => return e,
    };
    let euid = match parse_id_arg(euid) {
        Ok(v) => v,
        Err(e) => return e,
    };
    let suid = match parse_id_arg(suid) {
        Ok(v) => v,
        Err(e) => return e,
    };
    let ret = match current_process()
        .inner_exclusive_access()
        .cred
        .apply_setresuid(ruid, euid, suid)
    {
        Ok(()) => 0,
        Err(e) => e,
    };
    trace!("sys_setresuid: result={}", ret);
    ret
}

/// getresuid
pub fn sys_getresuid(ruid: *mut i32, euid: *mut i32, suid: *mut i32) -> isize {
    trace!("sys_getresuid: Process {} get ruid {} euid {} suid {}", current_process().getpid(), ruid as usize, euid as usize, suid as usize);
    let token = current_user_token();
    let process = current_process();
    let  mut inner = process.inner_exclusive_access();
    if !ruid.is_null() {
        if inner.memory_set.translated_byte_buffer(ruid as *const u8, core::mem::size_of::<i32>(), 1).is_empty() {
            return -EFAULT;
        }
        *translated_refmut(token, ruid) = inner.cred.uid as i32;
    }
    if !euid.is_null() {
        if inner.memory_set.translated_byte_buffer(euid as *const u8, core::mem::size_of::<i32>(), 1).is_empty() {
            return -EFAULT;
        }
        *translated_refmut(token, euid) = inner.cred.euid as i32;
    }
    if !suid.is_null() {
        if inner.memory_set.translated_byte_buffer(suid as *const u8, core::mem::size_of::<i32>(), 1).is_empty() {
            return -EFAULT;
        }
        *translated_refmut(token, suid) = inner.cred.suid as i32;
    }
    0
}

/// setresgid
pub fn sys_setresgid(rgid: i32, egid: i32, sgid: i32) -> isize {
    trace!("sys_setresgid: Process {} set rgid {} egid {} sgid {}", current_process().getpid(), rgid, egid, sgid);
    let rgid = match parse_id_arg(rgid) {
        Ok(v) => v,
        Err(e) => return e,
    };
    let egid = match parse_id_arg(egid) {
        Ok(v) => v,
        Err(e) => return e,
    };
    let sgid = match parse_id_arg(sgid) {
        Ok(v) => v,
        Err(e) => return e,
    };
    let ret = match current_process()
        .inner_exclusive_access()
        .cred
        .apply_setresgid(rgid, egid, sgid)
    {
        Ok(()) => 0,
        Err(e) => e,
    };
    trace!("sys_setresgid: result={}", ret);
    ret
}

/// getresgid
pub fn sys_getresgid(rgid: *mut i32, egid: *mut i32, sgid: *mut i32) -> isize {
    trace!("sys_getresgid: Process {} get rgid {} egid {} sgid {}", current_process().getpid(), rgid as usize, egid as usize, sgid as usize);
    let token = current_user_token();
    let process = current_process();
    let mut inner = process.inner_exclusive_access();
    if !rgid.is_null() {
        if inner.memory_set.translated_byte_buffer(rgid as *const u8, core::mem::size_of::<i32>(), 1).is_empty() {
            return -EFAULT;
        }
        *translated_refmut(token, rgid) = inner.cred.gid as i32;
    }
    if !egid.is_null() {
        if inner.memory_set.translated_byte_buffer(egid as *const u8, core::mem::size_of::<i32>(), 1).is_empty() {
            return -EFAULT;
        }
        *translated_refmut(token, egid) = inner.cred.egid as i32;
    }
    if !sgid.is_null() {
        if inner.memory_set.translated_byte_buffer(sgid as *const u8, core::mem::size_of::<i32>(), 1).is_empty() {
            return -EFAULT;
        }
        *translated_refmut(token, sgid) = inner.cred.sgid as i32;
    }
    0
}

/// setfsuid
pub fn sys_setfsuid(uid: i32) -> isize {
    trace!("sys_setfsuid: Process {} set fsuid {}", current_process().getpid(), uid);
    current_process()
        .inner_exclusive_access()
        .cred
        .apply_setfsuid(uid) as isize
}

/// setfsgid
pub fn sys_setfsgid(gid: i32) -> isize {
    trace!("sys_setfsgid: Process {} set fsgid {}", current_process().getpid(), gid);
    let old = current_process()
        .inner_exclusive_access()
        .cred
        .apply_setfsgid(gid) as isize;
    trace!("sys_setfsgid: returned old={}", old);
    old
}

/// getgroups
pub fn sys_getgroups(size: i32, list: *mut u32) -> isize {
    trace!("sys_getgroups: Process {} size {} list {:?}", current_process().getpid(), size, list as usize);
    if size < 0 {
        return -EINVAL;
    }
    let ngroups = current_process().inner_exclusive_access().cred.groups.len();
    if size == 0 {
        return ngroups as isize;
    }
    if list.is_null() {
        return -EFAULT;
    }
    if (size as usize) < ngroups {
        return -EINVAL;
    }
    let token = current_user_token();
    let process = current_process();
    let groups = process.inner_exclusive_access().cred.groups.clone();
    let total = ngroups * core::mem::size_of::<u32>();
    let bufs = process.inner_exclusive_access().memory_set.translated_byte_buffer(list as *const u8, total, 1);
    if bufs.iter().map(|b| b.len()).sum::<usize>() < total {
        return -EFAULT;
    }
    for (i, &g) in groups.iter().enumerate() {
        *translated_refmut(token, unsafe { list.add(i) }) = g;
    }
    ngroups as isize
}

/// setgroups
pub fn sys_setgroups(size: usize, list: *const u32) -> isize {
    trace!("sys_setgroups: Process {} size {} list {:?}", current_process().getpid(), size, list as usize);
    if size > Cred::NGROUPS_MAX {
        return -EINVAL;
    }
    if list.is_null() && size != 0 {
        return -EFAULT;
    }
    let mut groups = Vec::with_capacity(size);
    if size > 0 {
        let token = current_user_token();
        let total = size * core::mem::size_of::<u32>();
        let process = current_process();
        let bufs = process.inner_exclusive_access().memory_set.translated_byte_buffer(list as *const u8, total, 0);
        if bufs.iter().map(|b| b.len()).sum::<usize>() < total {
            return -EFAULT;
        }
        for i in 0..size {
            groups.push(*translated_ref(token, unsafe { list.add(i) }));
        }
    }
    match current_process()
        .inner_exclusive_access()
        .cred
        .apply_setgroups(groups)
    {
        Ok(()) => 0,
        Err(e) => e,
    }
}

/// capget 系统调用：获取进程 capabilities
pub fn sys_capget(hdrp: *mut u8, datap: *mut u8) -> isize {
    trace!("sys_capget: Process {} hdrp {} datap {}", current_process().getpid(), hdrp as usize, datap as usize);
    if hdrp.is_null() {
        return -EFAULT;
    }
    let token = current_user_token();
    let hdr_len = core::mem::size_of::<CapUserHeader>();
    let process = current_process();
    let hdr_bufs = process.inner_exclusive_access().memory_set.translated_byte_buffer(hdrp, hdr_len, 1);
    if hdr_bufs.iter().map(|b| b.len()).sum::<usize>() < hdr_len {
        return -EFAULT;
    }
    // 写回 header：固定使用 v3 版本
    let hdr = translated_refmut(token, hdrp as *mut CapUserHeader);
    if hdr.version != LINUX_CAPABILITY_VERSION_1 && hdr.version != LINUX_CAPABILITY_VERSION_2 && hdr.version != LINUX_CAPABILITY_VERSION_3 {
        hdr.version = LINUX_CAPABILITY_VERSION_3;
        return -EINVAL;
    }
    let cap_data_count = if hdr.version == LINUX_CAPABILITY_VERSION_1 { 1 } else { 2 };
    let target_pid = hdr.pid;
    let target_process = if target_pid < 0 {
        return -EINVAL;
    } else if target_pid == 0 {
        current_process()
    } else {
        match pid2process(target_pid as usize) {
            Some(p) => p,
            None => return -ESRCH,
        }
    };
    // 写入 capability data（v1: data[0]；v2/v3: data[0]+data[1]）
    if !datap.is_null() {
        let process = target_process;
        let mut inner = process.inner_exclusive_access();
        let data_len = cap_data_count * core::mem::size_of::<CapUserData>();
        let data_bufs = inner.memory_set.translated_byte_buffer(datap, data_len, 1);
        if data_bufs.iter().map(|b| b.len()).sum::<usize>() < data_len {
            return -EFAULT;
        }
        let data0 = translated_refmut(token, datap as *mut CapUserData);
        data0.effective = inner.cred.cap_effective_lo();
        data0.permitted = inner.cred.cap_permitted_lo();
        data0.inheritable = inner.cred.cap_inheritable_lo();
        if cap_data_count >= 2 {
            let data1 = translated_refmut(token, unsafe { datap.add(core::mem::size_of::<CapUserData>()) } as *mut CapUserData);
            data1.effective = inner.cred.cap_effective_hi();
            data1.permitted = inner.cred.cap_permitted_hi();
            data1.inheritable = inner.cred.cap_inheritable_hi();
        }
    }
    0
}

/// capset 系统调用：设置进程 capabilities（对齐 Linux cap_capset）
pub fn sys_capset(hdrp: *mut u8, datap: *mut u8) -> isize {
    trace!("sys_capset: Process {} hdrp {} datap {}", current_process().getpid(), hdrp as usize, datap as usize);
    let cap_user_to_u64 = |d0: &CapUserData, d1: Option<&CapUserData>| {
        let merge = |f: fn(&CapUserData) -> u32| -> u64 {
            let low = f(d0) as u64;
            let high = d1.map(|d| (f(d) as u64) << 32).unwrap_or(0);
            (low | high) & CAP_MASK_ALL
        };
        (
            merge(|d| d.effective),
            merge(|d| d.permitted),
            merge(|d| d.inheritable),
        )
    };
    if hdrp.is_null() || datap.is_null() {
        return -EFAULT;
    }
    let token = current_user_token();
    let hdr_len = core::mem::size_of::<CapUserHeader>();
    let process = current_process();
    if process.inner_exclusive_access().memory_set.translated_byte_buffer(hdrp, hdr_len, 1)
        .iter()
        .map(|b| b.len())
        .sum::<usize>()
        < hdr_len
    {
        return -EFAULT;
    }
    let hdr = translated_ref(token, hdrp as *const CapUserHeader);
    // 版本校验：非法 version 返回 EINVAL，同时写回 preferred version
    if hdr.version != LINUX_CAPABILITY_VERSION_1
        && hdr.version != LINUX_CAPABILITY_VERSION_2
        && hdr.version != LINUX_CAPABILITY_VERSION_3
    {
        translated_refmut(token, hdrp as *mut CapUserHeader).version = LINUX_CAPABILITY_VERSION_3;
        return -EINVAL;
    }
    let target_pid = hdr.pid;
    if target_pid < 0 {
        return -EINVAL;
    }
    let my_pid = current_process().getpid() as i32;
    // Linux：capset 只能修改当前进程（pid==0 表示自身），不能改其他进程
    if target_pid != 0 && target_pid != my_pid {
        return -EPERM;
    }
    let cap_data_count = if hdr.version == LINUX_CAPABILITY_VERSION_1 { 1 } else { 2 };
    let data_len = cap_data_count * core::mem::size_of::<CapUserData>();
    let process = current_process();
    if process.inner_exclusive_access().memory_set.translated_byte_buffer(datap, data_len, 0)
        .iter()
        .map(|b| b.len())
        .sum::<usize>()
        < data_len
    {
        return -EFAULT;
    }
    let data0 = translated_ref(token, datap as *const CapUserData);
    let data1 = if cap_data_count >= 2 {
        Some(translated_ref(
            token,
            unsafe { datap.add(core::mem::size_of::<CapUserData>()) } as *const CapUserData,
        ))
    } else {
        None
    };
    let (new_effective, new_permitted, new_inheritable) =
        cap_user_to_u64(data0, data1.as_ref().copied());
    let process = current_process();
    let mut inner = process.inner_exclusive_access();
    let old_permitted = inner.cred.cap_permitted;
    let old_inheritable = inner.cred.cap_inheritable;
    let has_setpcap = inner.cred.capable(CAP_SETPCAP);
    // Linux cap_capset 子集规则（E'=new_effective, P'=new_permitted, I'=new_inheritable）
    // 1. E' ⊆ P'：effective 必须是 permitted 的子集
    if (new_effective & !new_permitted) != 0 {
        return -EPERM;
    }
    // 2. P' ⊆ P：permitted 只能缩小，不能获得新的 permitted 位
    if (new_permitted & !old_permitted) != 0 {
        return -EPERM;
    }
    // 3. 无 CAP_SETPCAP 时：I' ⊆ I ∪ P
    if !has_setpcap && (new_inheritable & !(old_inheritable | old_permitted)) != 0 {
        return -EPERM;
    }
    // 4. I' ⊆ I ∪ B：inheritable 不能获得 bset 之外的 cap
    let cap_bset = inner.cred.cap_bset;
    if (new_inheritable & !(old_inheritable | cap_bset)) != 0 {
        return -EPERM;
    }
    inner.cred.set_cap_effective_lo(new_effective as u32);
    inner.cred.set_cap_effective_hi((new_effective >> 32) as u32);
    inner.cred.set_cap_permitted_lo(new_permitted as u32);
    inner.cred.set_cap_permitted_hi((new_permitted >> 32) as u32);
    inner.cred.set_cap_inheritable_lo(new_inheritable as u32);
    inner.cred.set_cap_inheritable_hi((new_inheritable >> 32) as u32);
    0
}
