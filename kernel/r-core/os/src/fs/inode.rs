//! OSInode — shared inode object (one per ext4 inode)
//!
//! Holds the ext4 handle and inode number. Multiple OSFiles can share the same OSInode.
//! Per-fd state (offset, read/write flags) lives in OSFile.

use crate::mm::UserBuffer;
use crate::drivers::block::EXT4_FS;
use crate::fs::{icache, logical_size, page_cache};
use crate::config::PAGE_SIZE;
use lwext4_rust::{file::{Ext4File, InodeTypes}, bindings::{ext4_dir, ext4_dir_close, ext4_dir_entry_next, ext4_direntry, ext4_fclose, ext4_fcreate_by_inode, ext4_file, ext4_fopen_by_inode, ext4_fread, ext4_fseek, ext4_ftruncate, ext4_fwrite, ext4_inode_cleanup, ext4_owner_set_by_inode, ext4_mode_set_by_inode, ext4_atime_set_by_inode, ext4_mtime_set_by_inode, ext4_ctime_set_by_inode, ext4_atime_nsec_set_by_inode, ext4_mtime_nsec_set_by_inode, ext4_ctime_nsec_set_by_inode}};
use alloc::{sync::Arc, vec::Vec, vec};
use alloc::ffi::CString;
use crate::timer::get_real_time_s;
use spin::Mutex;
use crate::syscall::errno::*;
use super::page_cache::CachedPage;

/// ROOT_INODE 硬编码为 2
pub const ROOT_INODE: u32 = 2;

/// IoVec
#[repr(C)]
#[derive(Debug, Clone)]
pub struct IoVec {
    ///
    pub base: *const u8,
    ///
    pub len: usize,
}

/// Shared in-memory inode — one per ext4 inode
pub struct OSInode {
    /// inode 号（ext4 磁盘 inode 编号）
    pub ino: u32,
    inner: Mutex<OSInodeInner>,
}

pub struct OSInodeInner {
    pub file: Ext4File,
    pub need_close: bool,
    pub need_delete: bool,
}
unsafe impl Send for OSInodeInner {}
unsafe impl Sync for OSInodeInner {}

impl OSInode {
    /// create a new inode in memory
    pub fn new(ino: u32, file: Ext4File, need_close: bool) -> Self {
        Self {
            ino,
            inner: Mutex::new(OSInodeInner { file, need_close, need_delete: false }),
        }
    }



    // ── page cache helpers ──────────────────────────────────────────
    // 锁约定：调用方持 inner；仅在真正调用 lwext4 时再嵌套 EXT4_FS（顺序 inner → EXT4_FS）
    // read_at：按 UserBuffer 片反复调 cached_read
    // write_at：逻辑全在函数内（未越界按片改 cache；越界拼 Vec 一次 fwrite）

    /// miss 时按需从盘填充并插入；hit 直接返回（hit 不碰 EXT4_FS）
    fn get_page(
        ino: u32,
        page_idx: usize,
        file: &mut ext4_file,
        file_size: usize,
        need_load: bool,
    ) -> Option<Arc<CachedPage>> {
        if let Some(page) = page_cache::get(ino, page_idx) {
            return Some(page);
        }
        let page = page_cache::alloc_page()?;
        if need_load {
            let start = page_cache::page_start(page_idx);
            if start < file_size {
                let valid = core::cmp::min(PAGE_SIZE, file_size - start);
                let bytes = page.bytes();
                let mut read_len: usize = 0;
                let ret = {
                    let _fs = EXT4_FS.lock();
                    unsafe {
                        ext4_fseek(file, start as i64, 0);
                        ext4_fread(
                            file,
                            bytes.as_mut_ptr() as *mut core::ffi::c_void,
                            valid,
                            &mut read_len,
                        )
                    }
                };
                if ret != 0 {
                    error!("get_page: fseek or fread failed: ret={}", ret);
                    return None;
                }
            } else {
                error!("get_page: start >= file_size: start={} file_size={}", start, file_size);
                return None;
            }
        }
        Some(page_cache::get_or_insert(ino, page_idx, page))
    }

    /// 确保 `page_idx` 已在 page cache 中（miss 则从盘填充）。逻辑 EOF 之外返回 None。
    pub fn ensure_cached_page(&self, page_idx: usize) -> Option<Arc<CachedPage>> {
        let mut inner = self.inner.lock();
        let file = match inner.file.file_desc_get() {
            Some(f) if !f.mp.is_null() => f,
            _ => return None,
        };
        let logical = self.get_size().unwrap() as usize;
        let disk_size = file.fsize as usize;
        let start = page_cache::page_start(page_idx);
        if start >= logical {
            return None;
        }
        // 超出盘上 size 的页假定只在 page cache；miss 时填零页，不打 ext4
        let need_load = start < disk_size;
        Self::get_page(self.ino, page_idx, file, disk_size, need_load)
    }

    /// 用零把文件从当前 fsize 撑到 `to`（盘上写 0；逻辑扩展路径已停用）
    #[allow(dead_code)]
    fn zero_extend_file(file: &mut ext4_file, to: u64) -> Result<(), isize> {
        let mut pos = file.fsize;
        if pos >= to {
            return Ok(());
        }
        let _fs = EXT4_FS.lock();
        if unsafe { ext4_fseek(file, pos as i64, 0) } != 0 {
            return Err(-EINVAL);
        }
        const ZERO_CHUNK: usize = 16 * 1024;
        let zeros = [0u8; ZERO_CHUNK];
        while pos < to {
            let n = core::cmp::min(ZERO_CHUNK as u64, to - pos) as usize;
            let mut wl: usize = 0;
            let rc = unsafe {
                ext4_fwrite(
                    file,
                    zeros.as_ptr() as *const core::ffi::c_void,
                    n,
                    &mut wl,
                )
            };
            if rc != 0 {
                return Err(-(rc as isize));
            }
            if wl == 0 {
                return Err(-ENOSPC);
            }
            pos += wl as u64;
        }
        Ok(())
    }

    /// 逻辑放大：只灌 `[old_logical, to)` 进 page cache，更新逻辑 size 表；不改盘上 inode/fsize
    fn zero_extend_and_cache(
        ino: u32,
        file: &mut ext4_file,
        old_logical: usize,
        to: u64,
    ) -> Result<(), isize> {
        let end = to as usize;
        // 真写入盘上补零：停用
        // Self::zero_extend_file(file, to)?;

        let disk_size = file.fsize as usize;
        let mut pos = old_logical;
        while pos < end {
            let page_idx = page_cache::page_index(pos);
            let poff = page_cache::page_off(pos);
            let chunk = core::cmp::min(PAGE_SIZE - poff, end - pos);
            let start = page_cache::page_start(page_idx);
            let covers_full = poff == 0 && chunk == PAGE_SIZE;
            let need_load = !(covers_full || start >= disk_size);
            let page = match Self::get_page(ino, page_idx, file, disk_size, need_load) {
                Some(p) => p,
                None => return Err(-ENOMEM),
            };
            page.bytes()[poff..poff + chunk].fill(0);
            pos += chunk;
        }
        logical_size::change(ino, to);
        Ok(())
    }

    /// 内核缓冲 ← page cache（`read_all` / `read_at`）
    /// logical 用 `logical_size::get_size`；盘上可读上限用 `file.fsize`
    fn cached_read(ino: u32, file: &mut ext4_file, offset: usize, dst: &mut [u8]) -> usize {
        let logical = logical_size::get_size(ino).unwrap() as usize;
        let disk_size = file.fsize as usize;
        if offset >= logical || dst.is_empty() {
            return 0;
        }
        let to_read = core::cmp::min(dst.len(), logical - offset);
        let mut pos = offset;
        let mut read = 0;
        while read < to_read {
            let page_idx = page_cache::page_index(pos);
            let poff = page_cache::page_off(pos);
            let chunk = core::cmp::min(PAGE_SIZE - poff, to_read - read);
            let start = page_cache::page_start(page_idx);
            let need_load = start < disk_size;
            let page = match Self::get_page(ino, page_idx, file, disk_size, need_load) {
                Some(p) => p,
                None => break,
            };
            dst[read..read + chunk].copy_from_slice(&page.bytes()[poff..poff + chunk]);
            pos += chunk;
            read += chunk;
        }
        read
    }

    /// 从 UserBuffer 取出越界段（不含 lseek 补洞的 0）
    ///
    /// `skip` = in_bound，`len` = extend_len；对应文件偏移 `offset + skip` 起的用户数据。
    #[allow(dead_code)]
    fn collect_extend_bytes(buf: &UserBuffer, skip: usize, len: usize) -> Vec<u8> {
        if len == 0 {
            return Vec::new();
        }
        let mut out = Vec::with_capacity(len);
        let mut skipped = 0usize;
        let mut need = len;
        for slice in buf.buffers.iter() {
            if need == 0 {
                break;
            }
            let mut i = 0usize;
            if skipped < skip {
                let s = core::cmp::min(slice.len(), skip - skipped);
                skipped += s;
                i = s;
            }
            if i < slice.len() && need > 0 {
                let n = core::cmp::min(slice.len() - i, need);
                out.extend_from_slice(&slice[i..i + n]);
                need -= n;
            }
        }
        out
    }

    /// 读到用户缓冲（syscall read）：按片调 `cached_read`，短读则停
    ///
    /// 持 `inner`；cache hit 不拿 `EXT4_FS`，miss 填页时由 `get_page` 嵌套加锁。
    pub fn read_at(&self, offset: usize, buf: &mut UserBuffer) -> usize {
        let mut inner = self.inner.lock();
        let file = match inner.file.file_desc_get() {
            Some(f) if !f.mp.is_null() => f,
            Some(f) => {
                error!(
                    "[read_at] ino={} REJECT mp=null offset={} len={} fsize={} fpos={}",
                    self.ino, offset, buf.len(), f.fsize, f.fpos
                );
                return 0;
            }
            None => return 0,
        };
        let mut pos = offset;
        let mut total = 0;
        for slice in buf.buffers.iter_mut() {
            let n = Self::cached_read(self.ino, file, pos, slice);
            pos += n;
            total += n;
            if n != slice.len() {
                break;
            }
        }
        total
    }

    /// 从用户缓冲写（syscall write）
    ///
    /// 1. `append`：在 `inner` 内把 `*offset` 改到当前逻辑 EOF 再写  
    /// 2. `offset > old_logical`：逻辑补洞 + 灌 page cache（不写盘）  
    /// 3. 越界段：只进 page cache（真 fwrite 已注释）  
    /// 4. 更新逻辑 size 表
    ///
    /// 持 `inner`；仅 miss 填盘内页时嵌套 `EXT4_FS`。
    /// 返回写入字节数；`append` 时会把 `*offset` 设为写入起点（调用方再 `+=` 写入长度）。
    pub fn write_at(&self, offset: &mut usize, buf: &UserBuffer, append: bool) -> usize {
        let write_len = {
            let mut inner = self.inner.lock();
            let file = match inner.file.file_desc_get() {
                Some(f) if !f.mp.is_null() => f,
                Some(f) => {
                    error!(
                        "[write_at] ino={} REJECT mp=null offset={} len={} fsize={}",
                        self.ino, *offset, buf.len(), f.fsize
                    );
                    return 0;
                }
                None => return 0,
            };
            let old_logical = self.get_size().unwrap() as usize;
            if append {
                *offset = old_logical;
            }
            let offset = *offset;
            let total = buf.len();
            if total == 0 {
                return 0;
            }
            let disk_size = file.fsize as usize;
            // lseek / pwrite 越过逻辑 EOF：只灌 cache + 改逻辑表
            if offset > old_logical {
                if Self::zero_extend_and_cache(self.ino, file, old_logical, offset as u64).is_err()
                {
                    return 0;
                }
            }
            // 越界段真写入落盘：停用（只靠 page cache）
            // let in_bound = ...; let extend = collect_extend_bytes(...); ext4_fwrite(...);
            let to_cache = total;
            let mut written = 0usize;
            for slice in buf.buffers.iter() {
                if written >= to_cache {
                    break;
                }
                let n = core::cmp::min(slice.len(), to_cache - written);
                let data = &slice[..n];
                let mut off = 0;
                while off < data.len() {
                    // 当前文件偏移 = 起始 offset + 已写入量
                    let pos = offset + written;
                    // page_idx: pos 落在第几号文件页
                    let page_idx = page_cache::page_index(pos);
                    // poff: pos 在该页内的偏移
                    let poff = page_cache::page_off(pos);
                    // chunk: 本轮写入长度（受页剩余 / 本片剩余限制）
                    let chunk = core::cmp::min(PAGE_SIZE - poff, data.len() - off);
                    // start: 该页对应的文件起始偏移
                    let start = page_cache::page_start(page_idx);
                    // covers_full: 整页都被本次写入盖住，无需先读旧内容
                    let covers_full = poff == 0 && chunk == PAGE_SIZE;
                    let need_load = !(covers_full || start >= disk_size);
                    let page = match Self::get_page(self.ino, page_idx, file, disk_size, need_load)
                    {
                        Some(p) => p,
                        None => break,
                    };
                    page.bytes()[poff..poff + chunk]
                        .copy_from_slice(&data[off..off + chunk]);
                    off += chunk;      // 本片已消费
                    written += chunk;  // 累计成功写入（pos 下一轮用 offset + written）
                }
                if off != data.len() {
                    break;
                }
            }
            let new_end = offset + written;
            if new_end > old_logical {
                logical_size::change(self.ino, new_end as u64);
            }
            written
        };
        write_len
    }

    /// get raw ext4_file pointer (only if still open: `mp != NULL`)
    pub fn raw_file_ptr(&self) -> Option<*mut ext4_file> {
        let mut inner = self.inner.lock();
        match inner.file.file_desc_get() {
            Some(f) if !f.mp.is_null() => Some(f as *mut ext4_file),
            Some(_) => {
                error!("[raw_file_ptr] ino={} REJECT mp=null", self.ino);
                None
            }
            None => None,
        }
    }

    /// get inode number
    pub fn get_inode(&self) -> u32 {
        self.ino
    }

    /// get generation
    pub fn get_generation(&self) -> Result<u32, isize> {
        Ok(icache::load_inode(self.ino)?.disk.generation as u32)
    }

    /// get file type
    pub fn get_file_type(&self) -> Result<InodeTypes, isize> {
        let mode = self.get_file_mode()?;
        Ok(InodeTypes::from((mode & 0xF000) as usize))
    }

    /// get nlink
    pub fn get_nlink(&self) -> Result<u32, isize> {
        Ok(icache::load_inode(self.ino)?.disk.links_count as u32)
    }

    /// get uid
    pub fn get_uid(&self) -> Result<u32, isize> {
        Ok(icache::load_inode(self.ino)?.disk.uid as u32)
    }

    /// get gid
    pub fn get_gid(&self) -> Result<u32, isize> {
        Ok(icache::load_inode(self.ino)?.disk.gid as u32)
    }

    /// get rdev (`st_rdev`)
    ///
    /// Only meaningful for char/block device inodes (encoded in `i_block[0]`).
    /// Regular files/dirs/etc. must return 0 — `blocks[0]` is a data block pointer there.
    pub fn get_rdev(&self) -> Result<u64, isize> {
        let mode = self.get_file_mode()?;
        const S_IFMT: u32 = 0xF000;
        const S_IFCHR: u32 = 0x2000;
        const S_IFBLK: u32 = 0x6000;
        match mode & S_IFMT {
            S_IFCHR | S_IFBLK => {
                Ok(icache::load_inode(self.ino)?.disk.blocks[0] as u64)
            }
            _ => Ok(0),
        }
    }

    /// get file size：逻辑表优先，未登记则读盘上 inode
    pub fn get_size(&self) -> Result<u64, isize> {
        logical_size::get_size(self.ino)
    }

    /// get blksize
    pub fn get_blksize(&self) -> u32 {
        512
    }

    /// get blocks
    pub fn get_blocks(&self) -> Result<u64, isize> {
        Ok(icache::load_inode(self.ino)?.disk.blocks_count_lo as u64)
    }

    /// Decode ext4 on-disk time: low 32-bit seconds + extra (nsec<<2 | epoch).
    /// Matches Linux: sec = (i32)sec_lo + ((epoch & 3) << 32), nsec = extra >> 2.
    fn decode_ext4_time(sec_lo: u32, extra: u32) -> (i64, i64) {
        let epoch = (extra & 3) as i64;
        let nsec = (extra >> 2) as i64;
        let sec = (sec_lo as i32 as i64).wrapping_add(epoch << 32);
        (sec, nsec)
    }

    /// time (atime, mtime, ctime) in nanoseconds (includes epoch-extended seconds)
    pub fn get_time(&self) -> Result<(usize, usize, usize), isize> {
        let ino = icache::load_inode(self.ino)?.disk;
        let (asec, ansec) = Self::decode_ext4_time(ino.access_time, ino.atime_extra);
        let (msec, mnsec) = Self::decode_ext4_time(ino.modification_time, ino.mtime_extra);
        let (csec, cnsec) = Self::decode_ext4_time(ino.change_inode_time, ino.ctime_extra);
        let to_ns = |sec: i64, nsec: i64| -> usize {
            // Positive path used by libctest (e.g. 1<<32); clamp negatives to 0.
            if sec < 0 {
                return 0;
            }
            (sec as usize)
                .saturating_mul(1_000_000_000)
                .saturating_add(nsec.max(0) as usize)
        };
        Ok((to_ns(asec, ansec), to_ns(msec, mnsec), to_ns(csec, cnsec)))
    }

    /// build Stat from this inode
    pub fn to_stat(&self) -> super::Stat {
        let ino = icache::load_inode(self.ino)
            .map(|c| c.disk)
            .unwrap_or_else(|_| unsafe { core::mem::zeroed() });
        let (atime_sec, atime_nsec) = Self::decode_ext4_time(ino.access_time, ino.atime_extra);
        let (mtime_sec, mtime_nsec) = Self::decode_ext4_time(ino.modification_time, ino.mtime_extra);
        let (ctime_sec, ctime_nsec) = Self::decode_ext4_time(ino.change_inode_time, ino.ctime_extra);
        super::Stat {
            // Filesystem device id: kernel-defined, stable u64 (not from inode blocks).
            dev: 0,
            inode: self.get_inode() as u64,
            mode: self.get_file_mode().unwrap(),
            nlink: self.get_nlink().unwrap(),
            uid: self.get_uid().unwrap(),
            gid: self.get_gid().unwrap(),
            rdev: self.get_rdev().unwrap_or(0),
            __pad: 0,
            size: self.get_size().unwrap(),
            blksize: self.get_blksize() as i32,
            __pad2: 0,
            blocks: self.get_blocks().unwrap() as i64,
            atime_sec,
            atime_nsec,
            mtime_sec,
            mtime_nsec,
            ctime_sec,
            ctime_nsec,
            __unused: [0, 0],
        }
    }

    /// get directory entries at offset, returns (buffer, next_offset)
    ///
    /// OSInode 的 path 是占位符 `/{ino:N}`，不能走 `ext4_dir_open(path)`。
    /// 与 `ext4_dir_is_empty_by_inode` 一样，按 inode 打开再遍历。
    /// 锁顺序：`inner` → `EXT4_FS`（本路径全程盘 I/O，两把锁叠着拿）。
    pub fn get_dirent(&self, offset: usize, size: usize) -> (Vec<u8>, usize) {
        let _inner = self.inner.lock();
        let _fs = EXT4_FS.lock();
        let mut buffer = Vec::new();
        let mut last_offset = offset;
        let mut current_disk_offset: i64 = 0;
        unsafe {
            let mut dir: ext4_dir = core::mem::zeroed();
            let open_rc = ext4_fopen_by_inode(&mut dir.f, self.ino, 0);
            if open_rc != 0 {
                warn!(
                    "[get_dirent] fopen_by_inode FAILED ino={} rc={} offset={} size={}",
                    self.ino, open_rc, offset, size
                );
                return (Vec::new(), 0);
            }
            dir.next_off = 0;
            loop {
                let dir_entry = ext4_dir_entry_next(&mut dir);
                if dir_entry.is_null() {
                    break;
                }
                let de: &ext4_direntry = &*dir_entry;
                let entry_len = de.entry_length as i64;
                if entry_len <= 0 {
                    break;
                }
                let next_disk_offset = current_disk_offset + entry_len;
                if current_disk_offset >= offset as i64 {
                    let name_len = de.name_length as usize;
                    let name = &de.name[..name_len];
                    let head_size = 19;
                    let reclen = ((head_size + name_len + 1 + 7) & !7) as u16;
                    if buffer.is_empty() && (reclen as usize) > size {
                        break;
                    }
                    if buffer.len() + (reclen as usize) > size {
                        break;
                    }
                    buffer.extend_from_slice(&(de.inode as u64).to_ne_bytes());
                    buffer.extend_from_slice(&next_disk_offset.to_ne_bytes());
                    buffer.extend_from_slice(&reclen.to_ne_bytes());
                    let d_type = match de.inode_type {
                        1 => 8,
                        2 => 4,
                        3 => 2,
                        4 => 6,
                        5 => 1,
                        6 => 12,
                        7 => 10,
                        _ => 0,
                    };
                    buffer.push(d_type);
                    buffer.extend_from_slice(name);
                    buffer.push(0);
                    let padding = reclen as usize - (head_size + name_len + 1);
                    buffer.extend_from_slice(&vec![0u8; padding]);
                    last_offset = next_disk_offset as usize;
                }
                current_disk_offset = next_disk_offset;
            }
            let rc = ext4_dir_close(&mut dir);
            if rc != 0 {
                debug!("[get_dirent] dir close failed ino={} rc={}", self.ino, rc);
            }
            (buffer, last_offset)
        }
    }

   
    /// get file mode
    pub fn get_file_mode(&self) -> Result<u32, isize> {
        Ok(icache::load_inode(self.ino)?.disk.mode as u32)
    }

    /// 按 inode 号设置所有者（uid/gid），同时更新 ctime
    ///
    /// 直接调用 lwext4 的 inode 级 set_owner，内部包装锁+事务+时间戳。
    /// 操作完成后使 icache 中该 ino 的缓存失效。
    pub fn set_owner(&self, uid: u32, gid: u32, timestamp: u32) -> isize {
        let _fs = EXT4_FS.lock();
        let ret = unsafe {
            ext4_owner_set_by_inode(self.ino, uid, gid, timestamp)
        };
        if ret != 0 {
            drop(_fs);
            return -(ret as isize);
        }
        icache::invalidate_inode(self.ino);
        drop(_fs);
        0
    }

    /// 按 inode 号设置权限模式，同时更新 ctime
    ///
    /// 直接调用 lwext4 的 inode 级 set_mode，内部包装锁+事务+时间戳。
    /// 操作完成后使 icache 中该 ino 的缓存失效。
    pub fn set_mode(&self, mode: u32, timestamp: u32) -> isize {
        let _fs = EXT4_FS.lock();
        let ret = unsafe {
            ext4_mode_set_by_inode(self.ino, mode, timestamp)
        };
        if ret != 0 {
            drop(_fs);
            return -(ret as isize);
        }
        icache::invalidate_inode(self.ino);
        drop(_fs);
        0
    }

    /// Split a 64-bit second value into on-disk sec_lo + epoch (high 2 bits).
    fn split_ext4_sec(sec: i64) -> (u32, u32) {
        ((sec as u32), ((sec >> 32) as u32) & 3)
    }

    /// 按 inode 号设置访问时间（同时更新 ctime）
    ///
    /// 调用 lwext4 的 inode 级 set_atime，内部自动同步 ctime。
    /// 操作完成后使 icache 失效。
    pub fn set_atime(&self, atime: u32) -> isize {
        let _fs = EXT4_FS.lock();
        let ret = unsafe {
            ext4_atime_set_by_inode(self.ino, atime)
        };
        if ret != 0 {
            drop(_fs);
            return -(ret as isize);
        }
        icache::invalidate_inode(self.ino);
        drop(_fs);
        0
    }

    /// 按 inode 号设置修改时间（同时更新 ctime）
    ///
    /// 调用 lwext4 的 inode 级 set_mtime，内部自动同步 ctime。
    /// 操作完成后使 icache 失效。
    pub fn set_mtime(&self, mtime: u32) -> isize {
        let _fs = EXT4_FS.lock();
        let ret = unsafe {
            ext4_mtime_set_by_inode(self.ino, mtime)
        };
        if ret != 0 {
            drop(_fs);
            return -(ret as isize);
        }
        icache::invalidate_inode(self.ino);
        drop(_fs);
        0
    }

    /// 按 inode 号设置状态变更时间
    ///
    /// 调用 lwext4 的 inode 级 set_ctime。
    /// 操作完成后使 icache 失效。
    pub fn set_ctime(&self, ctime: u32) -> isize {
        let _fs = EXT4_FS.lock();
        let ret = unsafe {
            ext4_ctime_set_by_inode(self.ino, ctime)
        };
        if ret != 0 {
            drop(_fs);
            return -(ret as isize);
        }
        icache::invalidate_inode(self.ino);
        drop(_fs);
        0
    }

    /// 设置访问时间（64 位秒 + 纳秒），写入 i_atime 与 atime_extra(epoch|nsec)
    ///
    /// lwext4 的 set_atime 会同步更新 ctime 秒，这里同步写 ctime_extra。
    pub fn set_atime_timespec(&self, sec: i64, nsec: u32) -> isize {
        let (sec_lo, epoch) = Self::split_ext4_sec(sec);
        let ret = self.set_atime(sec_lo);
        if ret != 0 {
            return ret;
        }
        let ret = self.set_atime_nsec(nsec, epoch);
        if ret != 0 {
            return ret;
        }
        self.set_ctime_nsec(nsec, epoch)
    }

    /// 设置修改时间（64 位秒 + 纳秒）
    ///
    /// lwext4 的 set_mtime 会同步更新 ctime 秒，这里同步写 ctime_extra。
    pub fn set_mtime_timespec(&self, sec: i64, nsec: u32) -> isize {
        let (sec_lo, epoch) = Self::split_ext4_sec(sec);
        let ret = self.set_mtime(sec_lo);
        if ret != 0 {
            return ret;
        }
        let ret = self.set_mtime_nsec(nsec, epoch);
        if ret != 0 {
            return ret;
        }
        self.set_ctime_nsec(nsec, epoch)
    }

    /// 设置 ctime（64 位秒 + 纳秒）
    pub fn set_ctime_timespec(&self, sec: i64, nsec: u32) -> isize {
        let (sec_lo, epoch) = Self::split_ext4_sec(sec);
        let ret = self.set_ctime(sec_lo);
        if ret != 0 {
            return ret;
        }
        self.set_ctime_nsec(nsec, epoch)
    }

    /// 按 inode 号设置访问时间 extra（nsec + epoch）
    pub fn set_atime_nsec(&self, nsec: u32, epoch: u32) -> isize {
        let _fs = EXT4_FS.lock();
        let ret = unsafe {
            ext4_atime_nsec_set_by_inode(self.ino, nsec, epoch)
        };
        if ret != 0 {
            drop(_fs);
            return -(ret as isize);
        }
        icache::invalidate_inode(self.ino);
        drop(_fs);
        0
    }

    /// 按 inode 号设置修改时间 extra（nsec + epoch）
    pub fn set_mtime_nsec(&self, nsec: u32, epoch: u32) -> isize {
        let _fs = EXT4_FS.lock();
        let ret = unsafe {
            ext4_mtime_nsec_set_by_inode(self.ino, nsec, epoch)
        };
        if ret != 0 {
            drop(_fs);
            return -(ret as isize);
        }
        icache::invalidate_inode(self.ino);
        drop(_fs);
        0
    }

    /// 按 inode 号设置状态变更时间 extra（nsec + epoch）
    pub fn set_ctime_nsec(&self, nsec: u32, epoch: u32) -> isize {
        let _fs = EXT4_FS.lock();
        let ret = unsafe {
            ext4_ctime_nsec_set_by_inode(self.ino, nsec, epoch)
        };
        if ret != 0 {
            drop(_fs);
            return -(ret as isize);
        }
        icache::invalidate_inode(self.ino);
        drop(_fs);
        0
    }

    /// 在当前 inode（目录）下创建新文件/目录
    ///
    /// `filetype` 必须是目录项类型（`EXT4_DE_REG_FILE` / `EXT4_DE_DIR` 等）。
    /// `mode` 会自动补上对应的 inode 类型位（若调用方只传了权限位）。
    /// 持 `EXT4_FS` 锁调用 `ext4_fcreate_by_inode`，返回新创建的 inode 号。
    pub fn create(&self, name: &str, filetype: i32, mode: u32, uid: u32, gid: u32) -> Result<u32, isize> {
        // lwext4 alloc_inode 要的是 DE_*；set_mode 会整份覆盖 mode，必须带上类型位
        let (filetype, mode) = match filetype {
            t if t == InodeTypes::EXT4_DE_REG_FILE as i32
                || t == InodeTypes::EXT4_INODE_MODE_FILE as i32 =>
            {
                (
                    InodeTypes::EXT4_DE_REG_FILE as i32,
                    (mode & 0o7777) | (InodeTypes::EXT4_INODE_MODE_FILE as u32),
                )
            }
            t if t == InodeTypes::EXT4_DE_DIR as i32
                || t == InodeTypes::EXT4_INODE_MODE_DIRECTORY as i32 =>
            {
                (
                    InodeTypes::EXT4_DE_DIR as i32,
                    (mode & 0o7777) | (InodeTypes::EXT4_INODE_MODE_DIRECTORY as u32),
                )
            }
            t if t == InodeTypes::EXT4_DE_SYMLINK as i32
                || t == InodeTypes::EXT4_INODE_MODE_SOFTLINK as i32 =>
            {
                (
                    InodeTypes::EXT4_DE_SYMLINK as i32,
                    (mode & 0o7777) | (InodeTypes::EXT4_INODE_MODE_SOFTLINK as u32),
                )
            }
            other => (other, mode),
        };
        let c_name = CString::new(name).map_err(|_| -EINVAL)?;
        let timestamp = get_real_time_s() as u32;
        let mut new_ino: u32 = 0;
        let _fs = EXT4_FS.lock();
        let ret = unsafe {
            ext4_fcreate_by_inode(
                self.ino,
                c_name.as_ptr(),
                filetype,
                mode,
                uid,
                gid,
                timestamp,
                &mut new_ino,
            )
        };
        if ret != 0 {
            drop(_fs);
            return Err(-(ret as isize));
        }
        icache::invalidate_inode(self.ino);
        drop(_fs);
        Ok(new_ino)
    }

    /// 仅 Drop 调用。调用方已持 `inner` 和 `EXT4_FS`，这里不再加锁。
    fn close(inner: &mut OSInodeInner) -> i32 {
        if inner.need_close == false {
            return -1;
        }
        if let Some(file) = inner.file.file_desc_get() {
            if file.mp.is_null() {
                trace!("OSInode close: It refuse to drop symlink.");
                return 0;
            }
            return unsafe { ext4_fclose(file) };
        }
        if let Some(file) = inner.file.dir_desc_get() {
            return unsafe { ext4_dir_close(file) };
        }
        -1
    }

    /// truncate file to given size.
    ///
    /// - 扩大：逻辑表 + page cache 灌零（不改盘上 size）
    /// - 缩小到盘内：`ext4_ftruncate` + 删逻辑表项
    /// - 缩小但仍 ≥ 盘上 size：只改逻辑表 + 裁 page cache
    ///
    /// 持 `inner`；仅 `ftruncate` / miss 填页嵌套 `EXT4_FS`。
    pub fn truncate(&self, size: u64) -> isize {
        let mut inner = self.inner.lock();
        let file = match inner.file.file_desc_get() {
            Some(f) if !f.mp.is_null() => f,
            _ => {
                debug!("[truncate] ino={} invalid handle (no file or mp=null)", self.ino);
                return -EINVAL;
            }
        };

        let cur = self.get_size().unwrap() as u64;
        let disk = file.fsize;
        debug!(
            "[truncate] enter ino={} size={} logical={} disk_fsize={} fpos={} mp={:#x} flags={:#x}",
            self.ino, size, cur, disk, file.fpos, file.mp as usize, file.flags
        );
        if size < cur {
            if size < disk {
                debug!(
                    "[truncate] ino={} calling ext4_ftruncate {} -> {}",
                    self.ino, disk, size
                );
                let rc = {
                    let _fs = EXT4_FS.lock();
                    let rc = unsafe { ext4_ftruncate(file, size) };
                    if rc == 0 {
                        icache::invalidate_inode(self.ino);
                    }
                    rc
                };
                debug!(
                    "[truncate] ino={} ext4_ftruncate rc={} fsize={} fpos={}",
                    self.ino, rc, file.fsize, file.fpos
                );
                if rc != 0 {
                    return -(rc as isize);
                }
                logical_size::remove(self.ino);
            } else {
                // 逻辑缩小，盘上不动
                logical_size::change(self.ino, size);
            }
            let new_size = size as usize;
            let boundary = page_cache::page_index(new_size);
            let poff = page_cache::page_off(new_size);
            if poff == 0 {
                page_cache::remove_from(self.ino, boundary);
            } else {
                page_cache::remove_from(self.ino, boundary + 1);
                if let Some(page) = page_cache::get(self.ino, boundary) {
                    page.bytes()[poff..].fill(0);
                }
            }
        } else if size > cur {
            debug!(
                "[truncate] ino={} logical extend {} -> {} (cache only)",
                self.ino, cur, size
            );
            if let Err(e) =
                Self::zero_extend_and_cache(self.ino, file, cur as usize, size)
            {
                debug!("[truncate] ino={} zero_extend_and_cache failed e={}", self.ino, e);
                return e;
            }
            debug!("[truncate] ino={} extend done logical={}", self.ino, size);
        } else {
            debug!("[truncate] ino={} noop (size==cur=={})", self.ino, cur);
        }
        debug!("[truncate] done ino={} target={}", self.ino, size);
        0
    }

    /// mark inode for deferred cleanup on last close
    pub fn mark_delete(&self) {
        self.inner.lock().need_delete = true;
    }
}
// Drop：inner → EXT4_FS 罩住全程（close / cleanup / 摘表）；禁止 EXT4_FS → inner
// 表项最后才摘，stale Weak 一直可见，open 等 FS 就能错开整段 teardown
impl Drop for OSInode {
    fn drop(&mut self) {
        let mut inner = self.inner.lock();
        let need_del = inner.need_delete;
        let _fs = EXT4_FS.lock();
        let _ = Self::close(&mut inner);
        if need_del {
            let rc = unsafe { ext4_inode_cleanup(self.ino) };
            if rc != 0 {
                error!(
                    "[osinode-drop] CLEANUP FAILED ino={} rc={} — blocks may LEAK",
                    self.ino, rc
                );
            }
            icache::invalidate_inode(self.ino);
            page_cache::remove_all(self.ino);
            logical_size::remove(self.ino);
        }
        super::osfile::remove_inode_cache(self.ino);
    }
}