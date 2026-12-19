//! 关机前定向刷写关键编译产物的页缓存。

use super::dcache::{self, LookupResult, ROOT_DENTRY};
use super::open_inode;
use crate::syscall::errno::*;
use crate::task::Cred;
use log::{error, info};
use lwext4_rust::file::InodeTypes;

/// buildstorm / tgoskits 需要落盘的最终产物路径
const SHUTDOWN_SYNC_PATHS: &[&str] = &[
    "/work/tgoskits/target/riscv64gc-unknown-linux-musl/release/arceos-helloworld",
    "/work/tgoskits/target/riscv64gc-unknown-linux-musl/release/arceos-helloworld.bin",
];

/// 解析路径 → 校验普通文件 → `OSInode::sync` 刷该 inode 的页缓存。
pub fn shutdown_sync() -> Result<(), isize> {
    let mut first_err = Ok(());
    for path in SHUTDOWN_SYNC_PATHS {
        match sync_one(path) {
            Ok(()) => info!("[shutdown_sync] ok: {}", path),
            Err(e) => {
                error!("[shutdown_sync] failed path={} err={}", path, e);
                if first_err.is_ok() {
                    first_err = Err(e);
                }
            }
        }
    }
    first_err
}

fn sync_one(path: &str) -> Result<(), isize> {
    let dentry = match dcache::lookup_filename(
        None,
        path,
        dcache::LookupFlags::empty(),
        ROOT_DENTRY.clone(),
        Cred::root(),
    )? {
        LookupResult::Found(d) => d,
        LookupResult::Notfound(..) => {
            error!("[shutdown_sync] not found: {}", path);
            return Err(-ENOENT);
        }
    };
    let ino = match dentry.ino {
        Some(ino) => ino,
        None => {
            error!("[shutdown_sync] dentry has no ino: {}", path);
            return Err(-ENOENT);
        }
    };
    let inode = open_inode(ino)?;
    match inode.get_file_type()? {
        InodeTypes::EXT4_INODE_MODE_FILE => {}
        other => {
            error!(
                "[shutdown_sync] not regular file: {} type={:?}",
                path, other
            );
            return Err(-EINVAL);
        }
    }
    inode.sync()
}
