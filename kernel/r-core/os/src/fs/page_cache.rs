//! Page cache — file data pages keyed by ino → page_index
//!
//! 数据页来自物理帧分配器，不走内核堆。
//! close 不失效；unlink（inode 真正销毁）/ truncate 缩小时失效。
//!
//! `CachedPage` 内帧用 `Arc<FrameTracker>`，便于 mmap 与 page cache 共享同一物理页：
//! - MAP_SHARED：PTE 直接指向 cache 页并可写
//! - MAP_PRIVATE：PTE 指向 cache 页（通常无 W），写时 COW

use alloc::{collections::BTreeMap, sync::Arc};
use lazy_static::lazy_static;
use spin::Mutex;

use crate::config::PAGE_SIZE;
use crate::mm::{frame_alloc, FrameTracker};

/// 单个 inode 的页表：page_index → CachedPage
type InodePages = BTreeMap<usize, Arc<CachedPage>>;

lazy_static! {
    /// 全局页缓存：ino → (page_index → CachedPage)
    ///
    /// 两级索引：unlink / truncate 只动对应 inode 的内层表，不必扫全缓存。
    /// 当前无 LRU；内存压力下的回收后续再做。
    static ref PAGE_CACHE: Mutex<BTreeMap<u32, InodePages>> = Mutex::new(BTreeMap::new());
}

/// 一页文件数据
pub struct CachedPage {
    pub frame: Arc<FrameTracker>,
}

impl CachedPage {
    /// 页内字节（内核可直接访问的物理页映射）
    pub fn bytes(&self) -> &'static mut [u8] {
        self.frame.ppn.get_bytes_array()
    }
}

/// 查缓存
pub fn get(ino: u32, page_index: usize) -> Option<Arc<CachedPage>> {
    PAGE_CACHE
        .lock()
        .get(&ino)
        .and_then(|pages| pages.get(&page_index).cloned())
}

/// 插入；若已有则返回已有页（避免双填）
pub fn get_or_insert(ino: u32, page_index: usize, page: Arc<CachedPage>) -> Arc<CachedPage> {
    let mut cache = PAGE_CACHE.lock();
    let pages = cache.entry(ino).or_default();
    if let Some(existing) = pages.get(&page_index) {
        return existing.clone();
    }
    pages.insert(page_index, page.clone());
    page
}

/// 分配一页（FrameTracker::new 已清零）
pub fn alloc_page() -> Option<Arc<CachedPage>> {
    Some(Arc::new(CachedPage {
        frame: Arc::new(frame_alloc().unwrap()),
    }))
}

/// 删除某 inode 的全部页（inode 销毁时）
pub fn remove_all(ino: u32) {
    PAGE_CACHE.lock().remove(&ino);
}

/// 删除 page_index >= from_page 的页（truncate 缩小）
pub fn remove_from(ino: u32, from_page: usize) {
    let mut cache = PAGE_CACHE.lock();
    let empty = if let Some(pages) = cache.get_mut(&ino) {
        // split_off 保留 [from_page, ∞) 到返回值，原 map 留下 [< from_page]
        let _dropped = pages.split_off(&from_page);
        pages.is_empty()
    } else {
        false
    };
    if empty {
        cache.remove(&ino);
    }
}

/// 文件偏移 → 页号
#[inline]
pub fn page_index(offset: usize) -> usize {
    offset / PAGE_SIZE
}

/// 文件偏移 → 页内偏移
#[inline]
pub fn page_off(offset: usize) -> usize {
    offset % PAGE_SIZE
}

/// 页起始文件偏移
#[inline]
pub fn page_start(page_index: usize) -> usize {
    page_index * PAGE_SIZE
}
