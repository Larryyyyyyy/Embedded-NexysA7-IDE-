//! 读取并解析可执行文件 `security.capability` xattr（Linux VFS cap revision 2/3）。

use crate::drivers::EXT4_FS;
use crate::task::{CAP_MASK_ALL, CAP_MASK_HIGH, CAP_MASK_LOW, FileCaps};
use alloc::ffi::CString;
use lwext4_rust::bindings::ext4_getxattr;

const XATTR_NAME: &str = "security.capability";

const VFS_CAP_REVISION_MASK: u32 = 0xFF00_0000;
const VFS_CAP_REVISION_2: u32 = 0x0200_0000;
const VFS_CAP_REVISION_3: u32 = 0x0300_0000;
const VFS_CAP_FLAGS_EFFECTIVE: u32 = 0x0000_0100;

/// Linux capability 版本常量
pub const LINUX_CAPABILITY_VERSION_1: u32 = 0x19980330;
/// Linux capability 版本常量
pub const LINUX_CAPABILITY_VERSION_2: u32 = 0x20071026;
/// Linux capability 版本常量
pub const LINUX_CAPABILITY_VERSION_3: u32 = 0x20080522;

/// Linux __user_cap_header_struct
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct CapUserHeader {
    /// 版本
    pub version: u32,
    /// 进程 ID
    pub pid: i32,
}

/// Linux __user_cap_data_struct
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct CapUserData {
    /// 有效的 capability 位掩码
    pub effective: u32,
    /// 允许的 capability 位掩码
    pub permitted: u32,
    /// 可继承的 capability 位掩码
    pub inheritable: u32,
}

/// 从 ext4 路径读取 `security.capability` xattr；不存在或解析失败返回 `None`。
pub fn read_file_caps(path: &str) -> Option<FileCaps> {
    let cpath = CString::new(path).ok()?;
    let name = CString::new(XATTR_NAME).ok()?;
    let mut buf = [0u8; 40];
    let mut data_size = 0usize;
    let rc = unsafe {
        let _fs_guard = EXT4_FS.lock();
        ext4_getxattr(
            cpath.as_ptr(),
            name.as_ptr(),
            XATTR_NAME.len(),
            buf.as_mut_ptr().cast(),
            buf.len(),
            &mut data_size,
        )
    };
    if rc != 0 || data_size == 0 || data_size > buf.len() {
        return None;
    }
    parse_vfs_cap(&buf[..data_size])
}

/// 解析 `struct vfs_cap_data`（revision 2/3，见 Linux `include/uapi/linux/capability.h`）。
pub fn parse_vfs_cap(data: &[u8]) -> Option<FileCaps> {
    if data.len() < 20 {
        return None;
    }
    let magic = u32::from_le_bytes([data[0], data[1], data[2], data[3]]);
    let revision = magic & VFS_CAP_REVISION_MASK;
    if revision != VFS_CAP_REVISION_2 && revision != VFS_CAP_REVISION_3 {
        return None;
    }
    let effective = magic & VFS_CAP_FLAGS_EFFECTIVE != 0;
    let p0 = u32::from_le_bytes([data[4], data[5], data[6], data[7]]);
    let i0 = u32::from_le_bytes([data[8], data[9], data[10], data[11]]);
    let p1 = u32::from_le_bytes([data[12], data[13], data[14], data[15]]);
    let i1 = u32::from_le_bytes([data[16], data[17], data[18], data[19]]);
    let permitted = (p0 as u64 & CAP_MASK_LOW) | ((p1 as u64 & CAP_MASK_HIGH) << 32);
    let inheritable = (i0 as u64 & CAP_MASK_LOW) | ((i1 as u64 & CAP_MASK_HIGH) << 32);
    let caps = FileCaps {
        permitted: permitted & CAP_MASK_ALL,
        inheritable: inheritable & CAP_MASK_ALL,
        effective,
    };
    if caps.is_set() {
        Some(caps)
    } else {
        None
    }
}
