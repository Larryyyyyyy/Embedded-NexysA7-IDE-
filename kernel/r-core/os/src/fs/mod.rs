//! File trait & inode(dir, file, pipe, stdin, stdout)

pub(crate) mod dcache;
pub(crate) mod icache;
pub(crate) mod page_cache;
pub(crate) mod logical_size;
mod dev;
mod dummy;
mod epoll;
mod eventfd;
mod fanotify;
mod file_cap;
mod inode;
mod osfile;
mod klog;
mod memfile;
mod mqueue;
mod pidfile;
mod pipe;
mod proc;
pub(crate) mod socket;
mod stdio;
mod timerfd;

use crate::task::wakeup_task;
use crate::{mm::UserBuffer, task::current_process};
use crate::syscall::errno::*;
use crate::sync::SpinLock;
use alloc::collections::BTreeMap;
use alloc::vec::Vec;
use lazy_static::lazy_static;
use lwext4_rust::bindings::ext4_dir_is_empty_by_inode;
use lwext4_rust::file::InodeTypes;
use alloc::sync::{Arc, Weak};
use alloc::string::{String, ToString};

/// 挂载点记录
pub struct MountPoint {
    /// 源设备/标签
    pub source: String,
    /// 挂载目标目录
    pub target: String,
    /// 文件系统类型
    pub fstype: String,
    /// 挂载标志
    pub flags: usize,
}

lazy_static! {
    /// 全局挂载表（预置根文件系统）
    pub static ref MOUNT_TABLE: SpinLock<Vec<MountPoint>> = {
        let mut v = Vec::new();
        v.push(MountPoint {
            source: String::from("/dev/block0"),
            target: String::from("/"),
            fstype: String::from("ext4"),
            flags: 0,
        });
        SpinLock::new(v)
    };
    /// 全局 POSIX record locks
    pub static ref POSIX_RECORD_LOCKS: SpinLock<BTreeMap<u32, InodeRecordLockState>> =
        SpinLock::new(BTreeMap::new());
}

/// want/got stx_mode & S_IFMT
pub const STATX_TYPE: u32 = 0x0001;
/// want/got stx_mode & ~S_IFMT
pub const STATX_MODE: u32 = 0x0002;
/// want/got stx_nlink
pub const STATX_NLINK: u32 = 0x0004;
/// want/got stx_uid
pub const STATX_UID: u32 = 0x0008;
/// want/got stx_gid
pub const STATX_GID: u32 = 0x0010;
/// want/got stx_atime
pub const STATX_ATIME: u32 = 0x0020;
/// want/got stx_mtime
pub const STATX_MTIME: u32 = 0x0040;
/// want/got stx_ctime
pub const STATX_CTIME: u32 = 0x0080;
/// want/got stx_ino
pub const STATX_INO: u32 = 0x0100;
/// want/got stx_size
pub const STATX_SIZE: u32 = 0x0200;
/// want/got stx_blocks
pub const STATX_BLOCKS: u32 = 0x0400;
/// fields in a normal stat() call
pub const STATX_BASIC_STATS: u32 = 0x0000_07ff;
/// want/got stx_btime
pub const STATX_BTIME: u32 = 0x0800;

/// file read lock
pub const FCNTL_F_RDLCK: i16 = 0;
/// file write lock
pub const FCNTL_F_WRLCK: i16 = 1;
/// file unlock
pub const FCNTL_F_UNLCK: i16 = 2;
/// seek from beginning of file
pub const FCNTL_SEEK_SET: i16 = 0;
/// seek from current position
pub const FCNTL_SEEK_CUR: i16 = 1;
/// seek from end of file
pub const FCNTL_SEEK_END: i16 = 2;

/// trait File for all file types
pub trait File: Send + Sync {
    /// the file readable?
    fn readable(&self) -> bool;
    /// the file writable?
    fn writable(&self) -> bool;
    /// read from the file to buf, return the number of bytes read
    fn read(&self, buf: UserBuffer) -> usize;
    /// write to the file from buf, return the number of bytes written
    fn write(&self, buf: UserBuffer) -> usize;
    /// write to the file from kernel, return the number of bytes written
    fn write_any(&self, buf: &[u8]) -> usize;
    /// get any
    fn as_any(&self) -> &dyn core::any::Any;
}

/// The stat of a inode
///
/// Layout matches Linux `struct stat` on 64-bit (asm-generic):
/// `st_dev` / `st_rdev` are `unsigned long` (8 bytes), not `u32`.
#[repr(C)]
#[derive(Debug, Clone)]
pub struct Stat {
    /// ID of device containing file (`st_dev`)
    pub dev: u64,
    /// inode number
    pub inode: u64,
    /// file type and mode
    pub mode: u32,
    /// number of hard links
    pub nlink: u32,
    /// uid
	pub uid: u32,
    /// gid
	pub gid: u32,
    /// device id (if special file) (`st_rdev`)
    pub rdev: u64,
    /// __pad1
	pub __pad: u64,
    /// size of files
    pub size: u64,
    /// blksize
    pub blksize: i32,
    /// __pad2
    pub __pad2: i32,
    /// blocks
    pub blocks: i64,
    /// atime
    pub atime_sec: i64,
    /// atime_nsec
    pub atime_nsec: i64,
    /// mtime
    pub mtime_sec: i64,
    /// mtime_nsec
    pub mtime_nsec: i64,
    /// ctime
    pub ctime_sec: i64,
    /// ctime_nsec
    pub ctime_nsec: i64,
    /// __unused
    pub __unused: [u32; 2],
}

/// Linux `struct statx_timestamp`
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct StatxTimestamp {
    /// seconds
    pub tv_sec: i64,
    /// nanoseconds
    pub tv_nsec: u32,
    /// reserved
    pub __reserved: i32,
}

/// Linux `struct statx` (uapi/linux/stat.h)
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct Statx {
    /// mask of fields provided in this struct
    pub stx_mask: u32,
    /// block size for I/O
    pub stx_blksize: u32,
    /// extra file attributes
    pub stx_attributes: u64,
    /// number of hard links
    pub stx_nlink: u32,
    /// uid
    pub stx_uid: u32,
    /// gid
    pub stx_gid: u32,
    /// file type and mode
    pub stx_mode: u16,
    /// spare
    pub __spare0: u16,
    /// inode number
    pub stx_ino: u64,
    /// size of file
    pub stx_size: u64,
    /// number of 512-byte blocks allocated
    pub stx_blocks: u64,
    /// mask of supported stx_attributes
    pub stx_attributes_mask: u64,
    /// last access time
    pub stx_atime: StatxTimestamp,
    /// birth (creation) time
    pub stx_btime: StatxTimestamp,
    /// last status change time
    pub stx_ctime: StatxTimestamp,
    /// last modification time
    pub stx_mtime: StatxTimestamp,
    /// major device ID (if special file)
    pub stx_rdev_major: u32,
    /// minor device ID (if special file)
    pub stx_rdev_minor: u32,
    /// major ID of device containing file
    pub stx_dev_major: u32,
    /// minor ID of device containing file
    pub stx_dev_minor: u32,
    /// mount ID
    pub stx_mnt_id: u64,
    /// direct I/O memory alignment
    pub stx_dio_memalign: u32,
    /// direct I/O offset alignment
    pub stx_dio_offset_align: u32,
    /// spare
    pub __spare3: [u64; 12],
}

/// 终端大小结构体的定义
#[repr(C)]
pub struct Winsize {
    /// 行
    pub ws_row: u16,
    /// 列
    pub ws_col: u16,
    /// 水平像素
    pub ws_xpixel: u16,
    /// 垂直像素
    pub ws_ypixel: u16,
}

/// 文件系统信息
#[repr(C)]
pub struct Statfs {
    /// 文件系统类型 (Ext4 是 0xEF53)
    pub f_type: i64,
    /// 优化传输的块大小
    pub f_bsize: i64,
    /// 文件系统总数据块数
    pub f_blocks: u64,
    /// 可用剩余块数
    pub f_bfree: u64,
    /// 非特权用户可用的剩余块数
    pub f_bavail: u64,
    /// 总文件节点数
    pub f_files: u64,
    /// 剩余文件节点数
    pub f_ffree: u64,
    /// 文件系统 ID
    pub f_fsid: [i32; 2],
    /// 文件名最大长度
    pub f_namelen: i64,
    /// 片段大小
    pub f_frsize: i64,
    /// 挂载标志
    pub f_flags: i64,
    /// 备用字段
    pub f_spare: [i64; 4],
}

/// PollFd
#[repr(C)]
#[derive(Debug, Default, Clone)]
pub struct PollFd {
    /// 文件描述符
    pub fd: i32,
    /// 事件掩码
    pub events: i16,
    /// 返回的事件掩码
    pub revents: i16,
}

/// Fcntl file lock
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct KernelFlock {
    /// 锁类型：F_RDLCK、F_WRLCK 或 F_UNLCK
    pub l_type: i16,
    /// 锁的起始位置
    pub l_whence: i16,
    /// 锁的偏移量
    pub l_start: i64,
    /// 锁的长度
    pub l_len: i64,
    /// 锁的进程 ID
    pub l_pid: i32,
}

/// LockRange
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LockRange {
    /// 锁的起始位置
    pub start: u64,
    /// 锁的结束位置
    pub end: Option<u64>,
}

/// POSIX record lock
#[derive(Clone, Debug)]
pub struct PosixRecordLock {
    /// 锁的拥有者进程 ID
    pub owner_pid: usize,
    /// 锁的类型：F_RDLCK、F_WRLCK 或 F_UNLCK
    pub lock_type: i16,
    /// 锁的起始位置
    pub range: LockRange,
}

/// Inode record lock state
#[derive(Default)]
pub struct InodeRecordLockState {
    /// locked ranges on this inode
    pub locks: Vec<PosixRecordLock>,
    /// waiters waiting for locks on this inode
    pub waiters: Vec<Weak<crate::task::TaskControlBlock>>,
}

/// 从 OSInode 构造 Stat（逻辑与原版 fill_stat_from_os_inode 一致）
/// 从 File trait object 构造 Stat（逻辑与原版 fill_stat_from_file 一致）
pub fn build_stat_from_file(file: &Arc<dyn File + Send + Sync>) -> Stat {
    if let Some(osfile) = file.as_any().downcast_ref::<OSFile>() {
        osfile.inode.to_stat()
    } 
    else if file.as_any().downcast_ref::<ProcDir>().is_some() {
        // /proc 目录
        Stat {
            dev: 0, inode: 1, mode: 0x4000 | 0o555, nlink: 2, uid: 0, gid: 0,
            rdev: 0, __pad: 0, size: 0, blksize: 1024, __pad2: 0, blocks: 0,
            atime_sec: 0, atime_nsec: 0, mtime_sec: 0, mtime_nsec: 0,
            ctime_sec: 0, ctime_nsec: 0, __unused: [0, 0],
        }
    } else if file.as_any().downcast_ref::<ProcFile>().is_some() {
        // /proc 文件
        Stat {
            dev: 0, inode: 2, mode: 0x8000 | 0o444, nlink: 1, uid: 0, gid: 0,
            rdev: 0, __pad: 0, size: 4096, blksize: 1024, __pad2: 0, blocks: 8,
            atime_sec: 0, atime_nsec: 0, mtime_sec: 0, mtime_nsec: 0,
            ctime_sec: 0, ctime_nsec: 0, __unused: [0, 0],
        }
    }
    else if file.as_any().downcast_ref::<DevNull>().is_some()
        || file.as_any().downcast_ref::<Stdin>().is_some()
        || file.as_any().downcast_ref::<Stdout>().is_some()
        || file.as_any().downcast_ref::<DevTtyS0>().is_some() {
        Stat {
            dev: 0,
            inode: 0,
            mode: 0o20000 | 0o666,
            nlink: 1,
            uid: 0, gid: 0,
            rdev: 0x0103,
            __pad: 0,
            size: 0,
            blksize: 4096,
            __pad2: 0,
            blocks: 0,
            atime_sec: 0, atime_nsec: 0,
            mtime_sec: 0, mtime_nsec: 0,
            ctime_sec: 0, ctime_nsec: 0,
            __unused: [0, 0],
        }
    } else if file.as_any().downcast_ref::<Pipe>().is_some() {
        Stat {
            dev: 0,
            inode: 0,
            mode: 0o10000 | 0o666,
            nlink: 1,
            uid: 0,
            gid: 0,
            rdev: 0,
            __pad: 0,
            size: 0,
            blksize: 4096,
            __pad2: 0,
            blocks: 0,
            atime_sec: 0, atime_nsec: 0,
            mtime_sec: 0, mtime_nsec: 0,
            ctime_sec: 0, ctime_nsec: 0,
            __unused: [0, 0],
        }
    } else {
        // stdin/stdout/pipe 等非 OSInode 类型，返回伪 stat
        Stat {
            dev: 0,
            inode: 0,
            mode: InodeTypes::EXT4_INODE_MODE_CHARDEV as u32,
            nlink: 1,
            uid: 0,
            gid: 0,
            rdev: 0,
            __pad: 0,
            size: 0,
            blksize: 1024,
            __pad2: 0,
            blocks: 0,
            atime_sec: 0, atime_nsec: 0,
            mtime_sec: 0, mtime_nsec: 0,
            ctime_sec: 0, ctime_nsec: 0,
            __unused: [0, 0],
        }
    }
}



/// Linux device major number encoding (operates on low 32 bits of encoded `dev_t`)
pub fn linux_dev_major(dev: u64) -> u32 {
    let dev = dev as u32;
    (dev >> 8) & 0xfff
}

/// Linux device minor number encoding (operates on low 32 bits of encoded `dev_t`)
pub fn linux_dev_minor(dev: u64) -> u32 {
    let dev = dev as u32;
    (dev & 0xff) | ((dev >> 12) & 0xffff_f00)
}

/// 将 Stat 转换为 Statx，req_mask 是用户请求的字段掩码
pub fn stat_to_statx(stat: &Stat, req_mask: u32) -> Statx {
    // glibc LA 常带 partial mask（如 0x77）；补全 BASIC_STATS 并置位 stx_mask
    let mask = req_mask | STATX_BASIC_STATS;
    let mut sx = Statx {
        stx_mask: 0,
        stx_blksize: 0,
        stx_attributes: 0,
        stx_nlink: 0,
        stx_uid: 0,
        stx_gid: 0,
        stx_mode: 0,
        __spare0: 0,
        stx_ino: 0,
        stx_size: 0,
        stx_blocks: 0,
        stx_attributes_mask: 0,
        stx_atime: StatxTimestamp {
            tv_sec: 0,
            tv_nsec: 0,
            __reserved: 0,
        },
        stx_btime: StatxTimestamp {
            tv_sec: 0,
            tv_nsec: 0,
            __reserved: 0,
        },
        stx_ctime: StatxTimestamp {
            tv_sec: 0,
            tv_nsec: 0,
            __reserved: 0,
        },
        stx_mtime: StatxTimestamp {
            tv_sec: 0,
            tv_nsec: 0,
            __reserved: 0,
        },
        stx_rdev_major: 0,
        stx_rdev_minor: 0,
        stx_dev_major: 0,
        stx_dev_minor: 0,
        stx_mnt_id: 0,
        stx_dio_memalign: 0,
        stx_dio_offset_align: 0,
        __spare3: [0; 12],
    };
    let mut got = 0u32;

    if mask & STATX_TYPE != 0 || mask & STATX_MODE != 0 {
        sx.stx_mode = (stat.mode & 0xffff) as u16;
        if mask & STATX_TYPE != 0 {
            got |= STATX_TYPE;
        }
        if mask & STATX_MODE != 0 {
            got |= STATX_MODE;
        }
    }
    if mask & STATX_NLINK != 0 {
        sx.stx_nlink = stat.nlink;
        got |= STATX_NLINK;
    }
    if mask & STATX_UID != 0 {
        sx.stx_uid = stat.uid;
        got |= STATX_UID;
    }
    if mask & STATX_GID != 0 {
        sx.stx_gid = stat.gid;
        got |= STATX_GID;
    }
    if mask & STATX_ATIME != 0 {
        sx.stx_atime.tv_sec = stat.atime_sec;
        sx.stx_atime.tv_nsec = stat.atime_nsec as u32;
        got |= STATX_ATIME;
    }
    if mask & STATX_MTIME != 0 {
        sx.stx_mtime.tv_sec = stat.mtime_sec;
        sx.stx_mtime.tv_nsec = stat.mtime_nsec as u32;
        got |= STATX_MTIME;
    }
    if mask & STATX_CTIME != 0 {
        sx.stx_ctime.tv_sec = stat.ctime_sec;
        sx.stx_ctime.tv_nsec = stat.ctime_nsec as u32;
        got |= STATX_CTIME;
    }
    if mask & STATX_INO != 0 {
        sx.stx_ino = stat.inode;
        got |= STATX_INO;
    }
    if mask & STATX_SIZE != 0 {
        sx.stx_size = stat.size;
        got |= STATX_SIZE;
    }
    if mask & STATX_BLOCKS != 0 {
        sx.stx_blocks = stat.blocks as u64;
        got |= STATX_BLOCKS;
    }
    if mask & (STATX_TYPE | STATX_MODE | STATX_NLINK | STATX_UID | STATX_GID | STATX_INO | STATX_SIZE | STATX_BLOCKS) != 0 {
        sx.stx_blksize = stat.blksize as u32;
    }
    sx.stx_dev_major = linux_dev_major(stat.dev);
    sx.stx_dev_minor = linux_dev_minor(stat.dev);
    sx.stx_rdev_major = linux_dev_major(stat.rdev);
    sx.stx_rdev_minor = linux_dev_minor(stat.rdev);

    sx.stx_mask = got;
    sx
}

/// 将 Statx 结构体复制到已翻译好的用户空间 buffer
pub fn copy_statx_to_user(buf: &mut [&mut [u8]], sx: &Statx) -> isize {
    let sx_bytes: &[u8] = unsafe {
        core::slice::from_raw_parts(sx as *const _ as *const u8, core::mem::size_of::<Statx>())
    };
    // buf 是按页切开的用户缓冲；必须用累计字节偏移，不能用页下标
    let mut offset = 0usize;
    for slice in buf.iter_mut() {
        if offset >= sx_bytes.len() {
            break;
        }
        let n = slice.len().min(sx_bytes.len() - offset);
        slice[..n].copy_from_slice(&sx_bytes[offset..offset + n]);
        offset += n;
    }
    0
}

/// 从 Stat 填充 Statx 结构体（调用方已翻译 buffer）
pub fn fill_statx_from_stat(stat: &Stat, buf: &mut [&mut [u8]], req_mask: u32) -> isize {
    let sx = stat_to_statx(stat, req_mask);
    copy_statx_to_user(buf, &sx)
}

/// 从 OSInode 填充 Statx 结构体（调用方已翻译 buffer）
pub fn fill_statx_from_os_inode(
    inode: &Arc<OSInode>,
    buf: &mut [&mut [u8]],
    req_mask: u32,
) -> isize {
    fill_statx_from_stat(&inode.to_stat(), buf, req_mask)
}

/// 将 Stat 结构体复制到已翻译好的用户空间 buffer
pub fn copy_stat_to_user(buf: &mut [&mut [u8]], stat: &Stat, fd: usize) -> isize {
    let mut stat = stat.clone();
    if fd == 1 || fd == 2 {
        const S_IFCHR: u32 = 0x2000;
        stat.mode = (stat.mode & !0xF000) | S_IFCHR;
    }
    let stat_bytes: &[u8] = unsafe {
        core::slice::from_raw_parts(&stat as *const _ as *const u8, core::mem::size_of::<Stat>())
    };
    // buf 是按页切开的用户缓冲；必须用累计字节偏移，不能用页下标
    let mut offset = 0usize;
    for slice in buf.iter_mut() {
        if offset >= stat_bytes.len() {
            break;
        }
        let n = slice.len().min(stat_bytes.len() - offset);
        slice[..n].copy_from_slice(&stat_bytes[offset..offset + n]);
        offset += n;
    }
    0
}

/// 从 fd 对应的 File trait object 填充 Stat 结构体（调用方已翻译 buffer）
pub fn fill_stat_from_file(file: &Arc<dyn File + Send + Sync>, buf: &mut [&mut [u8]], fd: usize) -> isize {
    copy_stat_to_user(buf, &build_stat_from_file(file), fd)
}



/// 通过 inode 号检查目录是否为空
///
/// 跳过 "." 和 ".."，若存在其他条目则返回 `Ok(false)`。
///
/// 返回:
/// - `Ok(true)`  目录为空
/// - `Ok(false)` 目录非空
/// - `Err(...)`  出错（非目录、inode 不存在等）
pub fn is_dir_empty_by_inode(ino: u32) -> Result<bool, isize> {
    let ret = unsafe { ext4_dir_is_empty_by_inode(ino) };
    match ret {
        0 => Ok(true),
        39 /* ENOTEMPTY */ => Ok(false),
        r => Err(-(r as isize)),
    }
}

/// 将具体文件类型装箱为 `Arc<dyn File + Send + Sync>`
///
/// `File` 已要求 `Send + Sync`，这里先落到 `Arc<dyn File>` 再返回，
/// 给类型检查器一个明确的 unsized coercion 位点（`as Arc<dyn Trait>` 不合法）。
#[inline]
pub fn arc_file<T: File + 'static>(f: T) -> Arc<dyn File + Send + Sync> {
    let file: Arc<dyn File> = Arc::new(f);
    file
}

/// 从伪装 File 反查绝对路径（供 dirfd 解析拿 dentry）
fn fake_file_abs_path(file: &Arc<dyn File + Send + Sync>) -> Option<alloc::string::String> {
    if let Some(d) = file.as_any().downcast_ref::<proc::ProcDir>() {
        return Some(d.path().to_string());
    }
    if let Some(f) = file.as_any().downcast_ref::<proc::ProcFile>() {
        return Some(f.path().to_string());
    }
    if file.as_any().downcast_ref::<dev::DevNull>().is_some() {
        return Some("/dev/null".to_string());
    }
    if file.as_any().downcast_ref::<dev::DevZero>().is_some() {
        return Some("/dev/zero".to_string());
    }
    if file.as_any().downcast_ref::<dev::DevURandom>().is_some() {
        return Some("/dev/urandom".to_string());
    }
    if file.as_any().downcast_ref::<dev::DevTtyS0>().is_some() {
        return Some("/dev/ttyS0".to_string());
    }
    // /dev/shm/<name> 未存路径，无法反查
    None
}

/// 打开伪装 dentry：用完整路径复用 open_proc / open_dev
///
/// `FakeLink`（/proc/*/exe）：与 main 一致，重定向打开真实可执行文件。
pub fn open_fake_dentry(
    dentry: &Arc<dcache::Dentry>,
) -> Result<Arc<dyn File + Send + Sync>, isize> {
    open_fake_dentry_flags(dentry, 0)
}

/// 同 [`open_fake_dentry`]，可传入 open flags（FakeLink 打开真文件时使用）
pub fn open_fake_dentry_flags(
    dentry: &Arc<dcache::Dentry>,
    flags: u32,
) -> Result<Arc<dyn File + Send + Sync>, isize> {
    let mut path = dcache::get_dentry_full_path(dentry, &dcache::ROOT_DENTRY);
    // 与 open_proc / open_dev 一致：去掉末尾 '/'
    if path.len() > 1 && path.ends_with('/') {
        path.pop();
    }
    // /proc/<pid|self>/exe → 真实 ELF（模仿 main 的 resolve_proc_exe + open_inode）
    if dentry.is_fake_link() {
        let real = proc::resolve_proc_exe(&path).ok_or(-ENOENT)?;
        return match resolve_user_path(&real, -100, dcache::LookupFlags::empty()) {
            Ok(dcache::LookupResult::Found(real_d)) => {
                open_file(real_d, flags).map(|f| f as Arc<dyn File + Send + Sync>)
            }
            Ok(dcache::LookupResult::Notfound(..)) => Err(-ENOENT),
            Err(e) => Err(e),
        };
    }
    if dentry.kind == dcache::DentryKind::FakeDir {
        return Ok(arc_file(proc::ProcDir::new(path)));
    }
    if path.starts_with("/dev") {
        return dev::open_dev(&path);
    }
    if path.starts_with("/proc") {
        return proc::open_proc(&path);
    }
    if path == "/etc/passwd" || path == "/etc/group" || path == "/etc/protocols" {
        return Ok(arc_file(proc::ProcFile::new(path)));
    }
    Err(-ENOENT)
}

/// 将路径字符串解析为 dentry
///
/// 调用方需先自行完成：`translated_str`、空路径判断、分量名长度检查。
/// 本函数内会拿进程锁和文件系统锁。
pub fn resolve_user_path(
    path: &str,
    dirfd: isize,
    flags: dcache::LookupFlags,
) -> Result<dcache::LookupResult, isize> {
    let process = current_process();
    let inner = process.inner_exclusive_access();
    let cred = inner.cred.clone();
    let root = inner.root.clone();
    let (starting_dir, name) = if path.starts_with('/') {
        (None, path.to_string())
    } else if dirfd == -100 {
        (Some(inner.cwd.clone()), path.to_string())
    } else {
        let fd = dirfd as usize;
        if fd >= inner.fd_table.len() || inner.fd_table[fd].is_none() {
            return Err(-EBADF);
        }
        let file = inner.fd_table[fd].clone().unwrap();
        if let Some(osfile) = file.as_any().downcast_ref::<OSFile>() {
            (Some(osfile.dentry.clone()), path.to_string())
        } else if let Some(abs) = fake_file_abs_path(&file) {
            // 伪装 fd：反查路径 → 解析出起点 dentry，再拼相对 path
            drop(inner);
            let start = match dcache::lookup_filename(
                None,
                &abs,
                dcache::LookupFlags::empty(),
                root.clone(),
                cred.clone(),
            ) {
                Ok(dcache::LookupResult::Found(d)) => d,
                Ok(dcache::LookupResult::Notfound(..)) => return Err(-ENOENT),
                Err(e) => return Err(e),
            };
            return dcache::lookup_filename(Some(start), path, flags, root, cred);
        } else {
            return Err(-ENOTDIR);
        }
    };
    drop(inner);
    dcache::lookup_filename(starting_dir, &name, flags, root, cred)
}

/// 读取用户空间的 flock 结构体
pub fn read_user_flock(arg: usize) -> Result<KernelFlock, isize> {
    let len = core::mem::size_of::<KernelFlock>();
    let ptr = arg as *const u8;
    let process = current_process();
    let mut inner = process.inner_exclusive_access();
    let bufs = inner.memory_set.translated_byte_buffer(ptr, len, 0);
    let mut bytes = Vec::with_capacity(len);
    for buf in bufs {
        bytes.extend_from_slice(buf);
    }
    if bytes.len() < len {
        return Err(-EFAULT);
    }
    Ok(unsafe { core::ptr::read_unaligned(bytes.as_ptr() as *const KernelFlock) })
}

/// 将 flock 结构体写入用户空间
pub fn write_user_flock(arg: usize, flock: &KernelFlock) -> Result<(), isize> {
    let bytes = unsafe {
        core::slice::from_raw_parts(
            (flock as *const KernelFlock) as *const u8,
            core::mem::size_of::<KernelFlock>(),
        )
    };
    let process = current_process();
    let mut inner = process.inner_exclusive_access();
    let mut bufs = inner.memory_set.translated_byte_buffer(arg as *mut u8 as *const u8, bytes.len(), 1);
    let mut copied = 0usize;
    for buf in &mut bufs {
        if copied >= bytes.len() {
            break;
        }
        let take = core::cmp::min(buf.len(), bytes.len() - copied);
        buf[..take].copy_from_slice(&bytes[copied..copied + take]);
        copied += take;
    }
    if copied < bytes.len() {
        return Err(-EFAULT);
    }
    Ok(())
}

fn ranges_overlap(a: LockRange, b: LockRange) -> bool {
    fn lock_range_end_before(a: Option<u64>, b: Option<u64>) -> bool {
        match (a, b) {
            (Some(x), Some(y)) => x <= y,
            (Some(_), None) => true,
            (None, Some(_)) => false,
            (None, None) => true,
        }
    }
    !(lock_range_end_before(a.end, Some(b.start)) || lock_range_end_before(b.end, Some(a.start)))
}

fn merge_ranges(a: LockRange, b: LockRange) -> LockRange {
    let start = a.start.min(b.start);
    let end = match (a.end, b.end) {
        (None, _) | (_, None) => None,
        (Some(x), Some(y)) => Some(x.max(y)),
    };
    LockRange { start, end }
}

fn range_after_subtract(base: LockRange, cut: LockRange) -> Vec<LockRange> {
    let mut out = Vec::new();
    if !ranges_overlap(base, cut) {
        out.push(base);
        return out;
    }
    if base.start < cut.start {
        out.push(LockRange {
            start: base.start,
            end: Some(cut.start),
        });
    }
    match (base.end, cut.end) {
        (Some(base_end), Some(cut_end)) if cut_end < base_end => {
            out.push(LockRange {
                start: cut_end,
                end: Some(base_end),
            });
        }
        (None, Some(cut_end)) => {
            out.push(LockRange {
                start: cut_end,
                end: None,
            });
        }
        _ => {}
    }
    out
}

fn ranges_touch_or_overlap(a: LockRange, b: LockRange) -> bool {
    if ranges_overlap(a, b) {
        return true;
    }
    match (a.end, b.end) {
        (Some(ae), _) if ae == b.start => true,
        (_, Some(be)) if be == a.start => true,
        _ => false,
    }
}

fn normalize_owner_locks(locks: &mut Vec<PosixRecordLock>) {
    locks.sort_by(|a, b| {
        (a.owner_pid, a.range.start, a.lock_type).cmp(&(b.owner_pid, b.range.start, b.lock_type))
    });
    let mut merged: Vec<PosixRecordLock> = Vec::with_capacity(locks.len());
    for lock in locks.drain(..) {
        if let Some(last) = merged.last_mut() {
            if last.owner_pid == lock.owner_pid
                && last.lock_type == lock.lock_type
                && ranges_touch_or_overlap(last.range, lock.range)
            {
                last.range = merge_ranges(last.range, lock.range);
                continue;
            }
        }
        merged.push(lock);
    }
    *locks = merged;
}

/// 将 flock 的 l_start/l_len 转换为绝对的 LockRange
pub fn resolve_flock_range(inode: &OSFile, flock: &KernelFlock) -> Result<LockRange, isize> {
    let base: i128 = match flock.l_whence {
        FCNTL_SEEK_SET => 0,
        FCNTL_SEEK_CUR => *inode.offset.lock() as i128,
        FCNTL_SEEK_END => inode.inode.get_size().unwrap() as i128,
        _ => return Err(-EINVAL),
    };
    let start_point = base + flock.l_start as i128;
    let (start, end) = if flock.l_len > 0 {
        let start = start_point;
        let end = start_point + flock.l_len as i128;
        (start, Some(end))
    } else if flock.l_len == 0 {
        (start_point, None)
    } else {
        let end = start_point;
        let start = start_point + flock.l_len as i128;
        (start, Some(end))
    };
    if start < 0 {
        return Err(-EINVAL);
    }
    if let Some(end) = end {
        if end < 0 || end < start {
            return Err(-EINVAL);
        }
        return Ok(LockRange {
            start: start as u64,
            end: Some(end as u64),
        });
    }
    Ok(LockRange {
        start: start as u64,
        end: None,
    })
}

/// 查找与请求锁冲突的现有锁，如果没有冲突则返回 None
pub fn find_conflicting_lock(
    state: &InodeRecordLockState,
    owner_pid: usize,
    req_type: i16,
    req_range: LockRange,
) -> Option<PosixRecordLock> {
    fn locks_conflict(req_type: i16, existing_type: i16) -> bool {
        req_type == FCNTL_F_WRLCK || existing_type == FCNTL_F_WRLCK
    }
    if req_type == FCNTL_F_UNLCK {
        return None;
    }
    state
        .locks
        .iter()
        .find(|lock| {
            lock.owner_pid != owner_pid
                && ranges_overlap(lock.range, req_range)
                && locks_conflict(req_type, lock.lock_type)
        })
        .cloned()
}

/// 为指定所有者应用锁
pub fn apply_lock_for_owner(
    state: &mut InodeRecordLockState,
    owner_pid: usize,
    req_type: i16,
    req_range: LockRange,
) {
    let mut updated = Vec::with_capacity(state.locks.len() + 2);
    let mut new_lock_range = if req_type == FCNTL_F_UNLCK {
        None
    } else {
        Some(req_range)
    };
    for lock in state.locks.drain(..) {
        if lock.owner_pid != owner_pid {
            updated.push(lock);
            continue;
        }
        if !ranges_overlap(lock.range, req_range) {
            updated.push(lock);
            continue;
        }
        if lock.lock_type == req_type && req_type != FCNTL_F_UNLCK {
            if let Some(range) = new_lock_range {
                new_lock_range = Some(merge_ranges(range, lock.range));
            }
            continue;
        }
        for remain in range_after_subtract(lock.range, req_range) {
            updated.push(PosixRecordLock {
                owner_pid,
                lock_type: lock.lock_type,
                range: remain,
            });
        }
    }
    if let Some(range) = new_lock_range {
        updated.push(PosixRecordLock {
            owner_pid,
            lock_type: req_type,
            range,
        });
    }
    normalize_owner_locks(&mut updated);
    state.locks = updated;
}

/// 唤醒等待 inode 锁的进程
pub fn wake_inode_lock_waiters(state: &mut InodeRecordLockState) {
    let waiters = core::mem::take(&mut state.waiters);
    for waiter in waiters {
        if let Some(task) = waiter.upgrade() {
            wakeup_task(task);
        }
    }
}

/// 释放指定进程对 inode 的锁
pub fn release_process_inode_locks(inode_no: u32, owner_pid: usize) {
    let mut table = POSIX_RECORD_LOCKS.lock();
    if let Some(state) = table.get_mut(&inode_no) {
        let before = state.locks.len();
        state.locks.retain(|lock| lock.owner_pid != owner_pid);
        if state.locks.len() != before {
            wake_inode_lock_waiters(state);
        }
        if state.locks.is_empty() && state.waiters.is_empty() {
            table.remove(&inode_no);
        }
    }
}

pub use dev::{open_dev, DevNull, DevTtyS0};
pub use dummy::DummyFile;
pub use epoll::{Epoll, EpollEvent, epoll_close_cleanup};
pub use eventfd::EventFd;
pub use fanotify::*;
pub use file_cap::{read_file_caps, LINUX_CAPABILITY_VERSION_1, LINUX_CAPABILITY_VERSION_2, LINUX_CAPABILITY_VERSION_3, CapUserHeader, CapUserData};
pub use inode::{OSInode, IoVec, ROOT_INODE};
pub use osfile::{OSFile, OpenFlags, create_tmpfile, open_file, open_inode, validate_open_flags};
pub use klog::{KernelLogBuffer, klog_write_args};
pub use memfile::MemFile;
pub use mqueue::{Mqueue, MqAttr, MsqidDs, SysvMsgQueue, MSG_REGISTRY, MSG_NEXT_ID, MSG_KEY_MAP, alloc_msgid, cleanup_msg_queues, safe_read_user, valid_user_ptr};
pub use pidfile::*;
pub use pipe::{make_pipe, Pipe};
pub use proc::{
    open_proc, get_proc_dirent, get_proc_num_dirent, get_proc_net_dirent, get_fake_dir_dirent,
    resolve_proc_exe, ProcDir, ProcFile, is_proc_dir,
};
pub use socket::{Socket, SockAddrIn, SockAddrIn6, SockAddrAlg, SocketState, CmsgHdr, Ifreq, In6PktInfo, MsgHdr, SOCK_STREAM, SOCK_DGRAM, SOCK_RAW, SOCK_SEQPACKET, socket_connect, deliver_to_raw_sockets, try_deliver_to_dgram, is_valid_salg_name, icmp6_filter_block};
pub use stdio::{Stdin, Stdout};
pub use timerfd::TimerFd;
