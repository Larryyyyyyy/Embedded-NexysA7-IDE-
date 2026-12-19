//! virtio_blk device driver

#[cfg(all(target_arch = "loongarch64", board = "qemu"))]
mod pci_virtio_blk;
#[cfg(all(target_arch = "riscv64", feature = "board-vf2"))]
mod vf2_sd;
#[cfg(all(target_arch = "riscv64", feature = "board-nexys"))]
mod axi_sd;
#[cfg(all(target_arch = "riscv64", feature = "board-nexys"))]
mod nexys_blk;
#[cfg(all(target_arch = "riscv64", not(feature = "board-vf2")))]
mod virtio_blk;
#[cfg(all(target_arch = "loongarch64", board = "2k1000"))]
mod sata_blk;

#[cfg(all(target_arch = "loongarch64", board = "qemu"))]
use pci_virtio_blk::VirtIOBlock;
#[cfg(all(target_arch = "riscv64", feature = "board-vf2"))]
use vf2_sd::Vf2SdBlock as PlatformBlock;
#[cfg(all(target_arch = "riscv64", feature = "board-nexys"))]
use nexys_blk::NexysBlock as PlatformBlock;
#[cfg(all(target_arch = "riscv64", not(feature = "board-vf2"), not(feature = "board-nexys")))]
use virtio_blk::VirtIOBlock;
#[cfg(any(
    all(target_arch = "riscv64", not(feature = "board-vf2"), not(feature = "board-nexys")),
    all(target_arch = "loongarch64", board = "qemu")
))]
use VirtIOBlock as PlatformBlock;
#[cfg(board = "2k1000")]
use sata_blk::SataBlock;

use alloc::sync::Arc;
use core::sync::atomic::{AtomicBool, Ordering};
use lazy_static::*;
use log::{error, info};
use lwext4_rust::{bindings::ext4_inode, Ext4BlockWrapper};
use spin::Mutex;

static EXT4_MOUNTED: AtomicBool = AtomicBool::new(false);

/// Return whether a block device is available to back the root ext4 filesystem.
pub fn has_block_device() -> bool {
    #[cfg(all(target_arch = "riscv64", feature = "board-nexys"))]
    {
        nexys_blk::has_block_device()
    }
    #[cfg(not(all(target_arch = "riscv64", feature = "board-nexys")))]
    {
        true
    }
}

/// Thread-safe ext4 filesystem wrapper.
#[cfg(any(
    board = "qemu",
    all(target_arch = "riscv64", any(feature = "board-vf2", feature = "board-nexys"))
))]
pub struct SafeExt4FS(pub Ext4BlockWrapper<PlatformBlock>);
/// Thread-safe ext4 filesystem wrapper.
#[cfg(board = "2k1000")]
pub struct SafeExt4FS(pub Ext4BlockWrapper<SataBlock>);
unsafe impl Send for SafeExt4FS {}
unsafe impl Sync for SafeExt4FS {}

#[cfg(any(
    board = "qemu",
    all(target_arch = "riscv64", any(feature = "board-vf2", feature = "board-nexys"))
))]
lazy_static! {
    /// EXT4 file system backed by the platform block device.
    pub static ref EXT4_FS: Arc<Mutex<SafeExt4FS>> = {
        let fs = Ext4BlockWrapper::new(PlatformBlock::new()).expect("Failed to init lwext4");
        EXT4_MOUNTED.store(true, Ordering::Release);
        Arc::new(Mutex::new(SafeExt4FS(fs)))
    };
}
#[cfg(board = "2k1000")]
lazy_static! {
    /// EXT4 file system backed by the Sata block device.
    pub static ref EXT4_FS: Arc<Mutex<SafeExt4FS>> = {
        let fs = Ext4BlockWrapper::new(SataBlock::new()).expect("Failed to init lwext4");
        EXT4_MOUNTED.store(true, Ordering::Release);
        Arc::new(Mutex::new(SafeExt4FS(fs)))
    };
}

/// Flush dirty ext4 buffers and umount before QEMU poweroff.
/// Best-effort: log failures but do not panic (we are already shutting down).
pub fn ext4_flush_and_umount() {
    if !EXT4_MOUNTED.load(Ordering::Acquire) {
        info!("[shutdown] ext4 not mounted, skipping flush+umount");
        return;
    }
    let mut fs = EXT4_FS.lock();
    match fs.0.lwext4_umount() {
        Ok(_) => info!("[shutdown] ext4 flush+umount ok"),
        Err(e) => error!("[shutdown] ext4 flush+umount failed: {}", e),
    }
}

#[allow(unused)]
/// Test the block device via ext4 wrapper.
pub fn block_device_test() {
    let _fs = EXT4_FS.lock();
    println!("block device init ok (see ext4 mount)");
}

use alloc::ffi::CString;
use lwext4_rust::bindings::*;

#[allow(unused)]
/// Test the basic file read & write
pub fn file_test() {
    let _fs = EXT4_FS.lock();
    let path = CString::new("/test_file.txt").unwrap();
    let write_flags = CString::new("wb+").unwrap();
    let read_flags = CString::new("rb").unwrap();
    unsafe {
        let mut file: ext4_file = core::mem::zeroed();
        let rc = ext4_fopen(&mut file, path.as_ptr(), write_flags.as_ptr());
        if rc != 0 {
            println!("Failed to open file for writing, rc: {}", rc);
            return;
        }
        let test_data = b"Hello, r-core with ext4!";
        let mut written: usize = 0;
        let rc = ext4_fwrite(
            &mut file,
            test_data.as_ptr() as *const _,
            test_data.len(),
            &mut written,
        );
        if rc != 0 {
            println!("Failed to write file, rc: {}", rc);
        } else {
            println!("Successfully wrote {} bytes", written);
        }
        ext4_fclose(&mut file);
        let mut file_read: ext4_file = core::mem::zeroed();
        let rc = ext4_fopen(&mut file_read, path.as_ptr(), read_flags.as_ptr());
        if rc != 0 {
            println!("Failed to open file for reading, rc: {}", rc);
            return;
        }
        let mut read_buf = [0u8; 32];
        let mut read_len: usize = 0;
        let rc = ext4_fread(
            &mut file_read,
            read_buf.as_mut_ptr() as *mut _,
            test_data.len(),
            &mut read_len,
        );
        if rc == 0 {
            println!(
                "Read back: {:?}",
                core::str::from_utf8(&read_buf[..read_len]).unwrap()
            );
            assert_eq!(&read_buf[..read_len], test_data);
        }
        ext4_fclose(&mut file_read);
        // 这部分注释是关于文件属性的
        let mut ret_ino = 32;
        let mut ino: ext4_inode = core::mem::zeroed();
        let _ = ext4_raw_inode_fill(path.as_ptr(), &mut ret_ino, &mut ino);
        let t = ino.links_count;
        debug!("{}", t);
    }
    println!("Ext4 file test passed!");
}
