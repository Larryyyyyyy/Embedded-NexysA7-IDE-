//! System V 共享内存（shm）相关系统调用实现

use crate::task::{CAP_IPC_OWNER, SHM_MANAGER, ShmIdDs, current_process, current_user_token};
use crate::config::PAGE_SIZE;
use crate::mm::{FrameTracker, MapPermission, VirtAddr, translated_ref, translated_refmut};
use crate::timer::get_time;
use crate::syscall::errno::*;
use alloc::{vec::Vec, sync::Arc};

/// shmget 系统调用：获取共享内存段
///
/// 参数：
/// - key: 共享内存键值（0 = IPC_PRIVATE 即私有匿名段）
/// - size: 段大小（字节）
/// - shmflg: 标志位（IPC_CREAT=0o1000, IPC_EXCL=0o2000, 低 9 位为权限 mode）
pub fn sys_shmget(key: usize, size: usize, shmflg: u32) -> isize {
    trace!("sys_shmget: process {} shmget key = {} size ={} shmflg = {}", current_process().getpid(), key, size, shmflg);
    const IPC_CREAT: u32 = 0o1000;
    const IPC_EXCL: u32 = 0o2000;
    if size == 0 {
        return -EINVAL;
    }
    let mut manager = SHM_MANAGER.lock();
    // IPC_PRIVATE：总是创建新段
    if key == 0 {
        return manager.create(key, size, shmflg);
    }
    // 按 key 查找已存在的段
    if let Some(idx) = manager.find_by_key(key) {
        if (shmflg & IPC_CREAT) != 0 && (shmflg & IPC_EXCL) != 0 {
            return -EEXIST;
        }
        // 允许重新获取时 size 更小或相等
        let seg = manager.segments[idx].as_ref().unwrap();
        if size > seg.size {
            return -EINVAL;
        }
        // 检查权限：请求者需要对段有访问权限
        let mode = shmflg & 0o777;
        let seg_mode = seg.mode as u32;
        if (mode & !seg_mode) != 0 {
            return -EACCES;
        }
        return seg.id as isize;
    }
    // 不存在且没有 IPC_CREAT
    if (shmflg & IPC_CREAT) == 0 {
        return -ENOENT;
    }
    manager.create(key, size, shmflg)
}

/// shmat 系统调用：将共享内存段映射到进程地址空间
///
/// 参数：
/// - shmid: 共享内存段 ID
/// - shmaddr: 建议映射地址（0 表示由内核选择）
/// - shmflg: 标志位（SHM_RDONLY=0o10000, SHM_RND=0o20000, SHM_REMAP=0o40000）
pub fn sys_shmat(shmid: usize, shmaddr: usize, shmflg: u32) -> isize {
    trace!("sys_shmat: process {} shmat shmid = {}, shmaddr = {}, shmflg = {}", current_process().getpid(), shmid, shmaddr, shmflg);
    const SHM_RDONLY: u32 = 0o10000;
    const SHM_RND: u32 = 0o20000;
    let manager = SHM_MANAGER.lock();
    let seg_idx = match manager.find_by_id(shmid) {
        Some(i) => i,
        None => return -EINVAL,
    };
    let (frame_count, deleted) = {
        let seg = manager.segments[seg_idx].as_ref().unwrap();
        (seg.frames.len(), seg.deleted)
    };
    if deleted {
        return -EIDRM;
    }
    if frame_count == 0 {
        return -ENOMEM;
    }
    // 克隆 FrameTracker 引用（Arc 引用计数 +1）
    let frames: Vec<Arc<FrameTracker>> = {
        let seg = manager.segments[seg_idx].as_ref().unwrap();
        seg.frames.iter().cloned().collect()
    };
    drop(manager);
    let process = current_process();
    let mut inner = process.inner_exclusive_access();
    let map_va = if shmaddr == 0 {
        inner.memory_set.find_free_area(frame_count * PAGE_SIZE)
    } else {
        if (shmflg & SHM_RND) != 0 {
            shmaddr & !(PAGE_SIZE - 1)
        } else {
            if shmaddr % PAGE_SIZE != 0 {
                return -EINVAL;
            }
            shmaddr
        }
    };
    if map_va == 0 {
        return -ENOMEM;
    }
    let start_va = VirtAddr::from(map_va);
    let end_va = VirtAddr::from(map_va + frame_count * PAGE_SIZE);
    let perm = if (shmflg & SHM_RDONLY) != 0 {
        MapPermission::R | MapPermission::U
    } else {
        MapPermission::R | MapPermission::W | MapPermission::U
    };
    inner.memory_set.map_existing_frames(start_va, end_va, perm, frames);
    drop(inner);
    // 更新 attach 计数
    let mut manager = SHM_MANAGER.lock();
    if let Some(seg) = manager.segments[seg_idx].as_mut() {
        seg.nattch += 1;
        seg.attach_addr = map_va;
        seg.lpid = current_process().getpid();
        seg.atime = get_time() as i64;
    }
    map_va as isize
}

/// shmctl 系统调用：控制共享内存段
///
/// 参数：
/// - shmid: 共享内存段 ID
/// - cmd: 命令（IPC_RMID=0, IPC_SET=1, IPC_STAT=2）
/// - buf: 用户态 shmid_ds 缓冲区指针
pub fn sys_shmctl(shmid: usize, cmd: u32, buf: *mut u8) -> isize {
    trace!("sys_shmctl: process {} shmid = {}, cmd = {}", current_process().getpid(), shmid, cmd);
    const IPC_RMID: u32 = 0;
    const IPC_SET: u32 = 1;
    const IPC_STAT: u32 = 2;
    const SHM_LOCK: u32 = 11;
    const SHM_UNLOCK: u32 = 12;
    if (cmd == IPC_STAT || cmd == IPC_SET) && !buf.is_null() {
        if current_process().inner_exclusive_access().memory_set.translated_byte_buffer(buf as *const u8, 1, 1).is_empty() || (buf as isize) < 0 { 
            return -EFAULT;
        }
    }
    let mut manager = SHM_MANAGER.lock();
    let seg_idx = match manager.find_by_id(shmid) {
        Some(i) => i,
        None => return -EINVAL,
    };
    match cmd {
        IPC_RMID => {
            let seg = manager.segments[seg_idx].as_mut().unwrap();
            // 只允许 owner 或 root (uid=0) 删除
            let cred = current_process().inner_exclusive_access().cred.clone();
            let cur_uid = cred.euid;
            if cur_uid != seg.uid && cur_uid != seg.cuid && !cred.capable(CAP_IPC_OWNER) {
                return -EPERM;
            }
            seg.deleted = true;
            // 如果没有进程 attach，立即释放
            if seg.nattch == 0 {
                manager.segments[seg_idx] = None;
            }
            0
        }
        IPC_STAT => {
            if buf.is_null() {
                return -EFAULT;
            }
            let token = current_user_token();
            let seg = manager.segments[seg_idx].as_ref().unwrap();
            let ds = ShmIdDs {
                perm_key: seg.key as i32,
                perm_uid: seg.uid,
                perm_gid: seg.gid,
                perm_cuid: seg.cuid,
                perm_cgid: seg.cgid,
                perm_mode: seg.mode as u32,
                perm_seq: 0,
                perm_pad1: 0,
                perm_unused1: 0,
                perm_unused2: 0,
                shm_segsz: seg.size as u64,
                shm_atime: seg.atime,
                shm_dtime: seg.dtime,
                shm_ctime: seg.ctime,
                shm_cpid: seg.cpid as i32,
                shm_lpid: seg.lpid as i32,
                shm_nattch: seg.nattch as u64,
                unused0: 0,
                unused1: 0,
            };
            *translated_refmut(token, buf as *mut ShmIdDs) = ds;
            0
        }
        IPC_SET => {
            if buf.is_null() {
                return -EFAULT;
            }
            let token = current_user_token();
            let cred = current_process().inner_exclusive_access().cred.clone();
            let cur_uid = cred.euid;
            let ds = translated_ref(token, buf as *const ShmIdDs);
            let seg = manager.segments[seg_idx].as_mut().unwrap();
            if cur_uid != seg.uid && cur_uid != seg.cuid && !cred.capable(CAP_IPC_OWNER) {
                return -EPERM;
            }
            seg.uid = ds.perm_uid;
            seg.gid = ds.perm_gid;
            seg.mode = (ds.perm_mode & 0o777) as u16;
            seg.ctime = get_time() as i64;
            0
        }
        SHM_LOCK | SHM_UNLOCK => {
            let euid = current_process().inner_exclusive_access().cred.euid;
            if euid != 0 {
                -EPERM
            } else {
                -ENOSYS
            }
        }
        _ => -EINVAL,
    }
}

/// shmdt 系统调用：解除共享内存段映射
pub fn sys_shmdt(shmaddr: usize) -> isize {
    if shmaddr == 0 {
        return -EINVAL;
    }
    let mut manager = SHM_MANAGER.lock();
    let seg_idx = manager.segments.iter().position(|seg_opt| {
        seg_opt.as_ref().map_or(false, |seg| seg.attach_addr == shmaddr && seg.nattch > 0)
    });
    let seg_idx = match seg_idx {
        Some(i) => i,
        None => return -EINVAL,
    };
    let page_count = {
        let seg = manager.segments[seg_idx].as_mut().unwrap();
        seg.nattch -= 1;
        seg.dtime = get_time() as i64;
        seg.frames.len()
    };
    {
        let seg = manager.segments[seg_idx].as_ref().unwrap();
        if seg.nattch == 0 && seg.deleted {
        }
    }
    drop(manager);
    let process = current_process();
    let mut inner = process.inner_exclusive_access();
    let start_va = VirtAddr::from(shmaddr);
    let end_va = VirtAddr::from(shmaddr + page_count * PAGE_SIZE);
    inner.memory_set.remove_framed_area(start_va, end_va, false);
    0
}
