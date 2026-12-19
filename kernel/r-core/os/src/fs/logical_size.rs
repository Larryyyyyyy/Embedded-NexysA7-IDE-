//! 逻辑文件大小表：ino → logical_isize
//!
//! 比盘上 inode/`file.fsize` 更大时以本表为准；不改盘上 size。
//! 提供 get / get_size / change（upsert）/ remove，无单独 create。

use alloc::collections::BTreeMap;
use lazy_static::lazy_static;
use spin::Mutex;

use crate::fs::icache;

lazy_static! {
    static ref LOGICAL_SIZE: Mutex<BTreeMap<u32, u64>> = Mutex::new(BTreeMap::new());
}

/// 查表；无记录则 `None`
pub fn get(ino: u32) -> Option<u64> {
    LOGICAL_SIZE.lock().get(&ino).copied()
}

/// 对外可见大小：逻辑表优先，未登记则读盘上 inode
pub fn get_size(ino: u32) -> Result<u64, isize> {
    if let Some(sz) = get(ino) {
        return Ok(sz);
    }
    let disk = icache::load_inode(ino)?.disk;
    Ok(((disk.size_hi as u64) << 32) | (disk.size_lo as u64))
}

/// 写入或覆盖逻辑大小（无单独 create）
pub fn change(ino: u32, size: u64) {
    LOGICAL_SIZE.lock().insert(ino, size);
}

/// 删除表项
pub fn remove(ino: u32) {
    LOGICAL_SIZE.lock().remove(&ino);
}
