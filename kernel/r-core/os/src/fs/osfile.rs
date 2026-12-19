//! OSFile — per-fd file object
//!
//! Each fd maps to one OSFile. Multiple OSFiles can share the same OSInode.
//! OSFile owns the per-fd state (offset, read/write flags) while OSInode
//! owns the shared ext4 handle and inode metadata.
#![allow(missing_docs)]

use super::{File, OSInode};
use super::dcache::{Dentry, get_dentry_full_path, ROOT_DENTRY};
use super::fanotify_push_event;
use crate::drivers::block::EXT4_FS;
use crate::fs::{icache, is_dir_empty_by_inode};
use crate::mm::{buddy_frame_alloc, ElfImage, UserBuffer};
use crate::config::PAGE_SIZE;
use crate::syscall::errno::{EINVAL, ENOENT, ENOTEMPTY};
use alloc::collections::BTreeMap;
use alloc::ffi::CString;
use alloc::sync::{Arc, Weak};
use bitflags::bitflags;
use lazy_static::lazy_static;
use crate::timer::get_real_time_s;
use lwext4_rust::bindings::{
    ext4_dir_rm, ext4_file, ext4_fopen_by_inode, ext4_fremove, ext4_funlink, ext4_inode_cleanup,
    ext4_tmpfile_create,
};
use lwext4_rust::file::{Ext4File, Ext4Handle, InodeTypes};
use spin::Mutex;

lazy_static! {
    /// 全局 OSInode 缓存：ino → Weak<OSInode>
    /// 同一 inode 的多次 open 共享同一个 OSInode
    static ref OSINODE_CACHE: Mutex<BTreeMap<u32, Weak<OSInode>>> =
        Mutex::new(BTreeMap::new());
}
pub fn open_file(dentry:Arc<Dentry>,flags:u32) -> Result<Arc<OSFile>, isize> {
    // 伪装 dentry 不能进 ext4；调用方应先分流 open_fake_dentry
    if dentry.is_fake() {
        return Err(-ENOENT);
    }
    let osinode=open_inode(dentry.ino.unwrap())?;
    // 验证 generation：防止 lookup 后 inode 被删除复用
    if let Some(cached_gen) = dentry.generation {
        let current_gen = osinode.get_generation()?;
        if current_gen != cached_gen {
            return Err(-ENOENT);
        }
    }
    let oflags = OpenFlags::from_bits_truncate(flags);
    let (mut readable, mut writable) = oflags.read_write();
    let append = oflags.contains(OpenFlags::APPEND);
    // 目录不可读写（read()/write() 目录返回 -EISDIR）
    if osinode.get_file_type().unwrap_or(InodeTypes::EXT4_INODE_MODE_FILE)
        == InodeTypes::EXT4_INODE_MODE_DIRECTORY
    {
        readable = false;
        writable = false;
    }
    // O_APPEND: 初始偏移量置为文件末尾
    let offset = if append {
        osinode.get_size().unwrap_or(0) as usize
    } else {
        0
    };
    let osfile = OSFile::new(readable, writable, append, offset, osinode, dentry);
    Ok(Arc::new(osfile))
}
/// 按 inode 号打开或复用 OSInode（固定 O_RDWR）
///
/// OSInode 是全局共享的文件句柄，始终以读写模式打开底层 ext4 handle。
/// per-fd 的读写权限由 OSFile::readable/writable 控制。
pub fn open_inode(ino: u32) -> Result<Arc<OSInode>, isize> {
    // 1. 缓存命中 → 直接复用；死 Weak = Drop 进行中，等 EXT4_FS 后再走创建
    let stale = {
        let cache = OSINODE_CACHE.lock();
        if let Some(weak) = cache.get(&ino) {
            if let Some(inode) = weak.upgrade() {
                return Ok(inode);
            }
            true
        } else {
            false
        }
    };
    if stale {
        // cache 已放下；等 FS（等了不用），避免与 Drop 的 FS→remove(cache) 死锁，不优雅，但是只能如！
        drop(EXT4_FS.lock());
    }

    // 2. 未命中 → 按类型创建
 
    let file_type = icache::load_inode(ino)?.disk.mode as u32 & 0xF000;
    let inode_type = InodeTypes::from(file_type as usize);
    let _fs = EXT4_FS.lock();
    let (ext4file, need_close) = match inode_type {
        InodeTypes::EXT4_INODE_MODE_FILE | InodeTypes::EXT4_INODE_MODE_DIRECTORY => {
            let mut raw_file: ext4_file = unsafe { core::mem::zeroed() };
            let rc = unsafe { ext4_fopen_by_inode(&mut raw_file, ino, 2) }; // O_RDWR
            if rc != 0 {
                return Err(-(rc as isize));
            }
            let path = alloc::format!("/{{ino:{}}}", ino);
            let f = Ext4File::new(Ext4Handle::File(raw_file), &path, inode_type);
            (f, true)
        }
        _ => {
            let path = alloc::format!("/{{ino:{}}}", ino);
            let f = Ext4File::new(
                Ext4Handle::File(unsafe { core::mem::zeroed() }),
                &path,
                inode_type,
            );
            (f, false)
        }
    };

    let inode = Arc::new(OSInode::new(ino, ext4file, need_close));
    OSINODE_CACHE.lock().insert(ino, Arc::downgrade(&inode));
    Ok(inode)
}



/// 从 OSINODE_CACHE 中移除指定 inode，由 OSInode::Drop 调用
pub fn remove_inode_cache(ino: u32) {
    OSINODE_CACHE.lock().remove(&ino);
}

/// O_TMPFILE：在已校验为可写目录的 `dir` 下创建匿名临时文件并打开。
///
/// 调用方负责：path 已 resolve 为目录、写权限检查。本函数持 `EXT4_FS` 锁创建 inode。
pub fn create_tmpfile(
    dir: &Arc<Dentry>,
    mode: u32,
    uid: u32,
    gid: u32,
    flags: u32,
) -> Result<Arc<OSFile>, isize> {
    let mode = (mode & 0o7777) | (InodeTypes::EXT4_INODE_MODE_FILE as u32);
    let timestamp = get_real_time_s() as u32;
    let mut new_ino: u32 = 0;
    {
        let _fs = EXT4_FS.lock();
        let ret = unsafe { ext4_tmpfile_create(mode, uid, gid, timestamp, &mut new_ino) };
        if ret != 0 {
            return Err(-(ret as isize));
        }
    }
    let osinode = match open_inode(new_ino) {
        Ok(i) => i,
        Err(e) => {
            let _fs = EXT4_FS.lock();
            unsafe {
                let _ = ext4_inode_cleanup(new_ino);
            }
            return Err(e);
        }
    };
    // 一开始就标记：最后一档 Drop → ext4_inode_cleanup（无目录项，不必 unlink）
    osinode.mark_delete();
    let gen = icache::load_inode(new_ino)
        .ok()
        .map(|c| c.disk.generation as u32);
    let dentry = Dentry::new_temp(dir, new_ino, gen);
    let oflags = OpenFlags::from_bits_truncate(flags);
    let (readable, writable) = oflags.read_write();
    let append = oflags.contains(OpenFlags::APPEND);
    Ok(Arc::new(OSFile::new(
        readable,
        writable,
        append,
        0,
        osinode,
        dentry,
    )))
}

bitflags! {
    ///  The flags argument to the open() system call
    pub struct OpenFlags: u32 {
        //只读，除了O_PATH之外默认都能读
        const RDONLY = 0;
        //只写
        const WRONLY = 1 << 0;
        //读写
        const RDWR = 1 << 1;
        //创建文件
        const CREATE = 1 << 6;
     
        const EXCL = 1 << 7;
        const NOCTTY = 1 << 8;
        const TRUNC  = 1 << 9;
        const APPEND = 1 << 10;
        const NONBLOCK = 1 << 11;
        const DSYNC = 1 << 12;
        const SYNC = 1 << 13;
        const DIRECT = 1 << 14;
        const LARGEFILE = 1 << 15;
        const DIRECTORY = 1 << 16;
        const NOFOLLOW = 1 << 17;
        const NOATIME = 1 << 18;
        const CLOEXEC = 1 << 19;
        const PATH = 1 << 21;
        const TMPFILE = 1 << 22;
    }
}

impl OpenFlags {
    /// 从 flags 位掩码中解析读写权限：(readable, writable)
    pub fn read_write(&self) -> (bool, bool) {
        // O_PATH 优先级最高：只用于路径操作，不可读写
        if self.contains(Self::PATH) {
            return (false, false);
        }
        let access_bits = self.bits() & 0b11;
        if access_bits & Self::RDWR.bits() != 0 {
            (true, true)
        } else if access_bits & Self::WRONLY.bits() != 0 {
            (false, true)
        } else {
            (true, false)
        }
    }
}

/// 前置检查 open 标志组合的合理性，对应 Linux `build_open_flags()` 中的校验。
///
/// 在路径解析之前调用，非法组合直接返回 `-EINVAL`。
pub fn validate_open_flags(flags: u32) -> Result<(), isize> {
    let oflags = OpenFlags::from_bits_truncate(flags);
    let acc = flags & 0b11; // O_ACCMODE

    // 1. 非 O_PATH 时，访问模式必须恰好是 RDONLY(0), WRONLY(1) 或 RDWR(2)
    if !oflags.contains(OpenFlags::PATH) && acc != 0 && acc != 1 && acc != 2 {
        return Err(-EINVAL);
    }

    // 2. O_TMPFILE 必须配 O_WRONLY 或 O_RDWR
    if oflags.contains(OpenFlags::TMPFILE) {
        if acc != 1 && acc != 2 {
            return Err(-EINVAL);
        }
        
        // O_TMPFILE 不能和 O_TRUNC 同时用（临时文件创建即空，截断无意义）
        if oflags.contains(OpenFlags::TRUNC) {
            return Err(-EINVAL);
        }
    }

    // 3. O_CREAT 不能和 O_DIRECTORY 同时用（open 不能创建目录）
    if oflags.contains(OpenFlags::CREATE) && oflags.contains(OpenFlags::DIRECTORY) {
        return Err(-EINVAL);
    }

    // 4. O_PATH 不能配任何 I/O 或创建相关标志
    if oflags.contains(OpenFlags::PATH) {
        let forbidden = OpenFlags::RDWR.bits()
            | OpenFlags::WRONLY.bits()
            | OpenFlags::CREATE.bits()
            | OpenFlags::EXCL.bits()
            | OpenFlags::TRUNC.bits()
            | OpenFlags::APPEND.bits()
            | OpenFlags::TMPFILE.bits();
        if flags & forbidden != 0 {
            return Err(-EINVAL);
        }
    }

    // 5. O_TRUNC 必须有写权限（O_WRONLY 或 O_RDWR），不能和 O_RDONLY 共存
    if oflags.contains(OpenFlags::TRUNC) && !oflags.contains(OpenFlags::PATH) {
        if acc != 1 && acc != 2 {
            return Err(-EINVAL);
        }
    }

    Ok(())
}

/// Per-fd file object — similar to Linux `struct file`
pub struct OSFile {
    /// 文件当前读写偏移量（per-fd）
    pub offset: Mutex<usize>,
    /// fd 是否可读
    pub readable: bool,
    /// fd 是否可写
    pub writable: bool,
    /// fd 是否以 O_APPEND 打开（write 前自动 seek 到文件末尾）
    pub append: bool,
    /// 是否有过实际写入（用于区分 FAN_CLOSE_WRITE / FAN_CLOSE_NOWRITE）
    pub dirtied: Mutex<bool>,
    /// 指向共享的 inode
    pub inode: Arc<OSInode>,
    /// dentry cache 条目，用于获取文件路径（TempFile → O_TMPFILE）
    pub dentry: Arc<Dentry>,
}

impl OSFile {
    /// 创建新的 per-fd OSFile 实例
    pub fn new(readable: bool, writable: bool, append: bool, offset: usize, inode: Arc<OSInode>, dentry: Arc<Dentry>) -> Self {
        Self {
            offset: Mutex::new(offset),
            readable,
            writable,
            append,
            dirtied: Mutex::new(false),
            inode,
            dentry,
        }
    }

    /// 从 open flags 解析读写权限：(readable, writable)
    pub fn readable_writable_from_flags(flags: u32) -> (bool, bool) {
        OpenFlags::from_bits_truncate(flags).read_write()
    }

    fn get_dentry_path(&self) -> CString {
        let path = get_dentry_full_path(&self.dentry, &ROOT_DENTRY);
        CString::new(path).unwrap()
    }

    /// 获取父目录的 inode 号
    pub fn get_parent_ino(&self) -> u32 {
        self.dentry.parent.clone()
            .and_then(|p| p.ino)
            .unwrap_or(0)
    }


    /// 删除文件/目录
    /// - 目录：先检查是否为空，非空返回 -ENOTEMPTY；空则 ext4_dir_rm 彻底删
    /// - 文件：`nlink` 由调用方在持 `EXT4_FS` 之前读好（`get_nlink`/`load_inode` 会再抢这把锁）
    /// - O_TMPFILE：无目录项，跳过 unlink，确保 mark_delete 后由 Drop 清理
    ///
    /// lwext4 返回正 errno，这里统一转成 syscall 用的负 errno。
    /// 调用方必须已持有 `EXT4_FS`。
    pub fn delete(&self, is_dir: bool, nlink: u32) -> isize {
        if self.dentry.is_temp() {
            self.inode.mark_delete();
            return 0;
        }
        let ino = self.inode.get_inode();
        if is_dir {
            match is_dir_empty_by_inode(ino) {
                Ok(true) => {}
                Ok(false) => return -ENOTEMPTY,
                Err(e) => return e,
            }
            let cpath = self.get_dentry_path();
            // rmdir 会减少父目录 nlink，需一并失效
            let parent_ino = self.get_parent_ino();
            let rc = unsafe { ext4_dir_rm(cpath.as_ptr()) };
            if rc != 0 {
                return -(rc as isize);
            }
            if let Some(ref parent) = self.dentry.parent {
                Dentry::replace(None, None, parent, self.dentry.name.clone());
            }
            icache::invalidate_inode(ino);
            if parent_ino != 0 {
                icache::invalidate_inode(parent_ino);
            }
            return 0;
        }
        let cpath = self.get_dentry_path();
        let rc = if nlink > 1 {
            unsafe { ext4_fremove(cpath.as_ptr()) }
        } else {
            unsafe { ext4_funlink(cpath.as_ptr()) }
        };
        if rc != 0 {
            return -(rc as isize);
        }
        // 成功摘掉最后一条硬链接后再标记，避免 funlink 失败仍误 cleanup
        if nlink <= 1 {
            self.inode.mark_delete();
        }
        if let Some(ref parent) = self.dentry.parent {
            Dentry::replace(None, None, parent, self.dentry.name.clone());
        }
        icache::invalidate_inode(ino);
        0
    }

    /// 整文件读进连续 buddy 页，给 exec / spawn / ELF cache。不做 ELF 魔术校验。
    pub fn read_all(&self) -> Option<ElfImage> {
        let logical = self.inode.get_size().unwrap() as usize;
        if logical == 0 {
            return Some(ElfImage {
                block: None,
                len: 0,
            });
        }
        let n = (logical + PAGE_SIZE - 1) / PAGE_SIZE;
        let block = buddy_frame_alloc(n).unwrap();
        let mut image = ElfImage {
            block: Some(block),
            len: logical,
        };
        let nread = self.inode.read_at(0, &mut UserBuffer::from_kernel(image.as_bytes_mut()));
        if nread == 0 {
            return None;
        }
        image.len = nread;
        Some(image)
    }

    /// 截断文件到指定大小
    pub fn truncate(&self, size: u64) -> isize {
        self.inode.truncate(size)
    }

    /// 获取 inode 号
    pub fn get_inode(&self) -> u32 {
        self.inode.get_inode()
    }
}

impl File for OSFile {
    fn readable(&self) -> bool {
        self.readable
    }

    fn writable(&self) -> bool {
        self.writable
    }

    fn read(&self, mut buf: UserBuffer) -> usize {
        let mut offset = self.offset.lock();
        let total_requested: usize = buf.buffers.iter().map(|s| s.len()).sum();
        if total_requested == 0 {
            return 0;
        }
        let read_len = self.inode.read_at(*offset, &mut buf);
        *offset += read_len;
        if read_len > 0 {
            fanotify_push_event(self.get_inode(), self.get_parent_ino(), 0x01); // FAN_ACCESS
        }
        read_len
    }

    fn write(&self, buf: UserBuffer) -> usize {
        let mut offset = self.offset.lock();
        let total_requested: usize = buf.buffers.iter().map(|s| s.len()).sum();
        if total_requested == 0 {
            return 0;
        }
        let write_len = self.inode.write_at(&mut *offset, &buf, self.append);
        *offset += write_len;
        if write_len > 0 {
            *self.dirtied.lock() = true;
            fanotify_push_event(self.get_inode(), self.get_parent_ino(), 0x02); // FAN_MODIFY
        }
        write_len
    }

    fn write_any(&self, buf: &[u8]) -> usize {
        let mut offset = self.offset.lock();
        if buf.is_empty() {
            return 0;
        }
        // 低频路径：拷贝到 Vec 再包成 UserBuffer，复用 write_at
        let write_len = {
            let mut owned = buf.to_vec();
            let slice: &'static mut [u8] = unsafe {
                core::slice::from_raw_parts_mut(owned.as_mut_ptr(), owned.len())
            };
            let ub = UserBuffer::new(alloc::vec![slice]);
            let n = self.inode.write_at(&mut *offset, &ub, self.append);
            // ub 先于 owned 析构；owned 活过整个 write_at
            n
        };
        *offset += write_len;
        if write_len > 0 {
            *self.dirtied.lock() = true;
        }
        write_len
    }

    fn as_any(&self) -> &dyn core::any::Any {
        self as &OSFile
    }
}
