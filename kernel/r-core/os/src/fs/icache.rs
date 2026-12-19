//! Inode cache (icache)
//!
//! 缓存磁盘 inode 元数据，避免路径遍历时重复从磁盘读取 inode 的 mode/uid/gid 等字段。
//! 以 inode 号为 key，缓存完整的 `ext4_inode` 副本。

use alloc::{collections::BTreeMap, sync::Arc};
use lazy_static::lazy_static;
use lwext4_rust::bindings::{ext4_inode, ext4_inode_ref, ext4_fs_get_inode_ref, ext4_fs_put_inode_ref};
use spin::Mutex;

use crate::drivers::block::EXT4_FS;


lazy_static! {
    /// 全局 inode 缓存表
///
/// key = inode 号，value = 磁盘 inode 的完整内存副本。
/// 命中后权限检查、类型判断等均零 IO 完成。
/// 当前无 LRU 驱逐策略。
    pub static ref INODE_CACHE: Mutex<BTreeMap<u32, Arc<InodeCache>>> =
        Mutex::new(BTreeMap::new());
}

/// 内存中的 inode 缓存条目：磁盘 `ext4_inode` 的完整副本
pub struct InodeCache {
    /// 从磁盘拷贝的 ext4_inode（Copy + Clone），独立于 ext4 层 inode ref 生命周期
    pub disk: ext4_inode,
}

/// 从 inode 缓存或磁盘加载 inode 元数据
///
/// 缓存命中则直接返回。未命中时持 `EXT4_FS` 读盘再 `or_insert`
/// （两次 miss 共用同一份 `Arc`，且 insert 与 `invalidate_inode` 串行）。
///
/// 调用方已持有 `EXT4_FS` 时不要调用（`spin::Mutex` 不能重入）。
pub fn load_inode(ino: u32) -> Result<Arc<InodeCache>, isize> {
    // 1. 查缓存
    {
        let cache = INODE_CACHE.lock();
        if let Some(cached) = cache.get(&ino) {
            return Ok(cached.clone());
        }
    }

    // 2. 未命中 → 从磁盘读
    let fs_guard = EXT4_FS.lock();
    let fs_ptr = fs_guard.0.get_ext4_fs_ptr();
    let mut ref_: ext4_inode_ref = unsafe { core::mem::zeroed() };
    let rc = unsafe { ext4_fs_get_inode_ref(fs_ptr, ino, &mut ref_) };
    if rc != 0 {
        drop(fs_guard);
        return Err(-(rc as isize));
    }
    let disk: ext4_inode = unsafe { *ref_.inode };
    unsafe { ext4_fs_put_inode_ref(&mut ref_); }

    let inode = Arc::new(InodeCache { disk });
    let cached = INODE_CACHE.lock().entry(ino).or_insert(inode).clone();
    drop(fs_guard);
    Ok(cached)
}

/// 读取 inode 的基本元数据（mode, uid, gid）
///
/// 委托给 `load_inode`，共享全局缓存。
pub fn inode_stat(ino: u32) -> Result<(u16, u16, u16), isize> {
    let cache = load_inode(ino)?;
    let d = &cache.disk;
    Ok((d.mode, d.uid, d.gid))
}

/// 使指定 ino 的缓存失效
///
/// 只摘 `INODE_CACHE`。调用方必须已持有 `EXT4_FS`（与 `load_inode` 的 insert 同一把锁），
/// 否则过期 load 会在空坑里把旧副本插回去。
pub fn invalidate_inode(ino: u32) {
    INODE_CACHE.lock().remove(&ino);
}
