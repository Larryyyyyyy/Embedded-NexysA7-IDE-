//! Dentry cache (dcache)
//!
//! 缓存目录项（dentry），加速路径查找。每个 dentry 对应文件系统中的一个目录项，
//! 关联一个 inode、父目录的 dentry 以及自身文件名。
//! 全局哈希表以 (父dentry指针地址, 文件名) 为 key 索引所有 dentry。

use crate::drivers::block::EXT4_FS;
use crate::fs::icache::{inode_stat, load_inode};
use crate::syscall::errno::{EBADF, EACCES, EIO, EISDIR, ELOOP, ENAMETOOLONG, ENOENT, ENOTDIR};
use crate::task::Cred;
use crate::task::X_OK;
use alloc::{
    collections::BTreeMap,
    ffi::CString,
    string::String,
    vec::Vec,
    sync::{Arc},
};
use bitflags::bitflags;
use core::sync::atomic::{AtomicU32, Ordering};
use lazy_static::lazy_static;
use lwext4_rust::bindings::{
    ext4_block, ext4_inode_ref,
    ext4_block_get, ext4_block_set,
    ext4_fs_get_inode_ref, ext4_fs_get_inode_dblk_idx, ext4_fs_put_inode_ref,
    ext4_dir_en, ext4_fsblk_t,
    EXT4_INODE_MODE_DIRECTORY, EXT4_INODE_MODE_SOFTLINK, EXT4_INODE_MODE_TYPE_MASK,
};
use spin::Mutex;

// ---- 临时 extern "C" 声明（后面迁移到 bindings.rs） ----

#[repr(C)]
struct ext4_dir_search_result {
    pub block: lwext4_rust::bindings::ext4_block,
    pub dentry: *mut ext4_dir_en,
}

extern "C" {
    /// 在已打开的目录 inode 内按名称查找子项
    fn ext4_dir_find_entry(
        result: *mut ext4_dir_search_result,
        parent: *mut ext4_inode_ref,
        name: *const core::ffi::c_char,
        name_len: u32,
    ) -> core::ffi::c_int;

    /// 释放 ext4_dir_find_entry 分配的资源
    fn ext4_dir_destroy_result(
        parent: *mut ext4_inode_ref,
        result: *mut ext4_dir_search_result,
    ) -> core::ffi::c_int;
}



/// 最大符号链接跳转深度（超过则返回 ELOOP）
const MAX_SYMLINK_DEPTH: u32 = 40;

bitflags! {
    /// 路径查找控制标志
    pub struct LookupFlags: u32 {
        /// 允许空路径（fstatat 风格，空路径表示 dfd 自身）
        const EMPTY = 1 << 0;
        /// 不跟随最后一个分量的符号链接（默认跟随），对应 `lstat` / `O_NOFOLLOW` 行为
        const NO_FOLLOW = 1 << 1;
        /// 最终分量必须是一个目录
        const DIRECTORY = 1 << 2;
        /// 最终分量不能是目录（O_WRONLY/O_RDWR 打开目录时用）
        const NOT_DIRECTORY = 1 << 3;
    }
}

/// 全局 dcache 哈希表
///
/// key = (父 dentry 指针地址, 文件名)
/// value = dentry
///
/// 使用 usize（指针地址的数字表示）而不是 Arc<Dentry> 作为 key 的一部分，
/// 避免哈希表持有强引用导致循环引用（父→子→父）无法释放。
pub type DentryKey = (usize, String);
//这里没有准备dcache的驱逐策略，内存紧张的时候他只是一小部分，还不如换页什么的


/// 伪装 dentry 使用的合成 inode 号分配器（避开真实 ext4 ino）
static FAKE_INO_NEXT: AtomicU32 = AtomicU32::new(0xF000_0001);

fn alloc_fake_ino() -> u32 {
    FAKE_INO_NEXT.fetch_add(1, Ordering::Relaxed)
}

lazy_static! {
    /// 全局 dcache 哈希表
    ///
    /// 以 `(父 dentry 指针地址, 文件名)` 为 key 索引所有 dentry，
    /// 加速路径查找。当前无 LRU 驱逐策略。
    pub static ref DCACHE: Mutex<BTreeMap<DentryKey, Arc<Dentry>>> =
        Mutex::new(BTreeMap::new());

    /// 全局根目录 dentry（inode 2），用于反推绝对路径
    pub static ref ROOT_DENTRY: Arc<Dentry> = {
        init_dentry().expect("Failed to initialize root dentry")
    };
}

/// dentry 所属文件系统种类
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DentryKind {
    /// 真实 ext4
    Ext4,
    /// 伪装目录（/proc、/dev 等）
    FakeDir,
    /// 伪装普通文件/设备节点
    FakeFile,
    /// 伪装符号链接（如 /proc/<pid>/exe → 真实可执行文件）
    FakeLink,
    /// O_TMPFILE 匿名临时文件（有 ino，无目录项）
    TempFile,
}

/// 目录项缓存
pub struct Dentry {
    /// 关联的 inode 号，None 表示 Negative Dentry（不存在的目录项）
    pub ino: Option<u32>,
    /// inode generation（版本号），用于防止 inode 复用竞态
    /// None 表示未缓存（合成 dentry，如 open_by_handle_at）
    pub generation: Option<u32>,
    /// 父目录的 dentry
    /// None 表示根目录（"/"）
    pub parent: Option<Arc<Dentry>>,
    /// 自身文件名（不含路径）
    pub name: String,
    /// Ext4 或伪装 FS
    pub kind: DentryKind,
}

impl Dentry {
    /// 是否为伪装 dentry
    pub fn is_fake(&self) -> bool {
        matches!(
            self.kind,
            DentryKind::FakeDir | DentryKind::FakeFile | DentryKind::FakeLink
        )
    }

    /// 是否为伪装符号链接
    pub fn is_fake_link(&self) -> bool {
        self.kind == DentryKind::FakeLink
    }

    /// 是否为真实 ext4 dentry
    pub fn is_ext4(&self) -> bool {
        self.kind == DentryKind::Ext4
    }

    /// 是否为 O_TMPFILE 匿名临时文件
    pub fn is_temp(&self) -> bool {
        self.kind == DentryKind::TempFile
    }

    /// 新建一个 dentry 并插入全局 dcache（lookup 语义）
    ///
    /// key 已有条目则沿用旧的（正、负都算占坑），没有才插入。
    /// 创建 / 删除 / rename 应使用 `replace` 无条件覆盖。
    pub fn new(
        ino: Option<u32>,
        generation: Option<u32>,
        parent: &Arc<Dentry>,
        name: String,
    ) -> Arc<Dentry> {
        let dentry = Arc::new(Dentry {
            ino,
            generation,
            parent: Some(parent.clone()),
            name: name.clone(),
            kind: DentryKind::Ext4,
        });
        let key = (Arc::as_ptr(parent) as usize, name);
        DCACHE.lock().entry(key).or_insert(dentry).clone()
    }

    /// 无条件覆盖 dcache 中的条目（创建 / 删除 / rename）
    ///
    /// 删除时传 `ino = None`，把正 dentry 覆盖成负 dentry，不要先 `remove()` 留空坑。
    pub fn replace(
        ino: Option<u32>,
        generation: Option<u32>,
        parent: &Arc<Dentry>,
        name: String,
    ) -> Arc<Dentry> {
        let dentry = Arc::new(Dentry {
            ino,
            generation,
            parent: Some(parent.clone()),
            name: name.clone(),
            kind: DentryKind::Ext4,
        });
        let key = (Arc::as_ptr(parent) as usize, name);
        DCACHE.lock().insert(key, dentry.clone());
        dentry
    }

    /// 新建伪装目录 dentry 并插入 dcache（lookup 语义，不覆盖）
    pub fn new_fake_dir(parent: &Arc<Dentry>, name: String) -> Arc<Dentry> {
        let dentry = Arc::new(Dentry {
            ino: Some(alloc_fake_ino()),
            generation: None,
            parent: Some(parent.clone()),
            name: name.clone(),
            kind: DentryKind::FakeDir,
        });
        let key = (Arc::as_ptr(parent) as usize, name);
        DCACHE.lock().entry(key).or_insert(dentry).clone()
    }

    /// 新建伪装文件 dentry 并插入 dcache（lookup 语义，不覆盖）
    pub fn new_fake_file(parent: &Arc<Dentry>, name: String) -> Arc<Dentry> {
        let dentry = Arc::new(Dentry {
            ino: Some(alloc_fake_ino()),
            generation: None,
            parent: Some(parent.clone()),
            name: name.clone(),
            kind: DentryKind::FakeFile,
        });
        let key = (Arc::as_ptr(parent) as usize, name);
        DCACHE.lock().entry(key).or_insert(dentry).clone()
    }

    /// 新建伪装符号链接 dentry 并插入 dcache（lookup 语义，不覆盖）
    pub fn new_fake_link(parent: &Arc<Dentry>, name: String) -> Arc<Dentry> {
        let dentry = Arc::new(Dentry {
            ino: Some(alloc_fake_ino()),
            generation: None,
            parent: Some(parent.clone()),
            name: name.clone(),
            kind: DentryKind::FakeLink,
        });
        let key = (Arc::as_ptr(parent) as usize, name);
        DCACHE.lock().entry(key).or_insert(dentry).clone()
    }

    /// 新建 O_TMPFILE dentry：挂 parent 仅作归属，不插入 dcache（目录中不可见）
    pub fn new_temp(parent: &Arc<Dentry>, ino: u32, generation: Option<u32>) -> Arc<Dentry> {
        Arc::new(Dentry {
            ino: Some(ino),
            generation,
            parent: Some(parent.clone()),
            name: alloc::format!(".tmpfile#{}", ino),
            kind: DentryKind::TempFile,
        })
    }

    /// 新建根目录 dentry（无父目录），不插入 dcache（没有父 dentry 作为 key）
    pub fn new_root(ino: Option<u32>, generation: Option<u32>) -> Arc<Dentry> {
        Arc::new(Dentry {
            ino,
            generation,
            parent: None,
            name: String::from("/"),
            kind: DentryKind::Ext4,
        })
    }

    /// 新建纯内存根目录 dentry（无底层块设备时使用，避免触发 ext4 I/O）
    #[allow(dead_code)]
    pub fn new_fake_root() -> Arc<Dentry> {
        Arc::new(Dentry {
            ino: None,
            generation: None,
            parent: None,
            name: String::from("/"),
            kind: DentryKind::FakeDir,
        })
    }

    /// 在 dcache 中查找：给定父 dentry + 名字，返回子 dentry，这个Dcache可能会有
    /// 频繁的持有锁和放锁，我们先不管这个
    pub fn lookup(parent: &Arc<Dentry>, name: &str) -> Option<Arc<Dentry>> {
        let key = (Arc::as_ptr(parent) as usize, String::from(name));
        DCACHE.lock().get(&key).cloned()
    }

    /// 从 dcache 中移除自身。删除路径应改用 `replace(None, ...)` 覆盖为负 dentry，
    /// 避免留下空坑让并发 lookup 把过期正条目插回来。
    #[allow(dead_code)]
    pub fn remove(&self) {
        if let Some(ref parent) = self.parent {
            let key = (Arc::as_ptr(parent) as usize, self.name.clone());
            DCACHE.lock().remove(&key);
        }
    }
}

/// 链接栈条目：记录一次符号链接跳转时保存的上下文
#[derive(Clone)]
pub struct LinkStackEntry {
    /// 链接发生前正在解析的路径剩余部分
    pub remaining: String,
    /// 链接发生前剩余部分已解析到的位置
    pub pos: usize,
}

/// `lookup_filename` 的返回结果
pub enum LookupResult {
    /// 找到了，返回对应 dentry
    Found(Arc<Dentry>),
    /// 磁盘上不存在，返回父目录 dentry + 未找到的分量名（供 O_CREAT 等使用）
    Notfound(Arc<Dentry>, String),
}

/// `walk_path` 的返回结果
#[derive(Debug)]
pub enum WalkResult {
    /// 路径已完全走完，`current_dentry` 已经是最终结果
    /// （如 `/`、`/home/user/`、`./` 等末尾斜杠或空路径）
    Done,
    /// 还剩最后一个分量未解析，调用方自行决定是否跟随符号链接等
    LastComponent(String),
}

/// 从磁盘加载 dentry：在指定父目录 inode 中按名称查找子项，返回子 inode 号
///
/// 内部处理 fs 锁、inode ref 的获取和释放
fn load_dentry(parent_ino: u32, name: &str) -> Result<Option<u32>, isize> {
    let fs_guard = EXT4_FS.lock();
    let fs_ptr = fs_guard.0.get_ext4_fs_ptr();

    // 获取父目录 inode ref
    let mut parent_ref: ext4_inode_ref = unsafe { core::mem::zeroed() };
    let rc = unsafe { ext4_fs_get_inode_ref(fs_ptr, parent_ino, &mut parent_ref) };
    if rc != 0 {
        drop(fs_guard);
        return Err(-(rc as isize));
    }

    // 在目录内按名称查找（调用方保证 name 不含 \0）
    let c_name = CString::new(name).unwrap();
    let mut result: ext4_dir_search_result = unsafe { core::mem::zeroed() };
    let rc = unsafe {
        ext4_dir_find_entry(&mut result, &mut parent_ref, c_name.as_ptr(), name.len() as u32)
    };

    let found = rc == 0;
    let child_ino = if found && !result.dentry.is_null() {
        let de = unsafe { &*result.dentry };
        if de.inode != 0 { Some(de.inode) } else { None }
    } else {
        None
    };

    // 清理
    unsafe {
        ext4_dir_destroy_result(&mut parent_ref, &mut result);
        ext4_fs_put_inode_ref(&mut parent_ref);
    }
    drop(fs_guard);

    Ok(child_ino)
}

/// 通过 inode 号读取符号链接的目标路径内容
pub fn read_symlink_content(ino: u32) -> Result<String, isize> {
    let fs_guard = EXT4_FS.lock();
    let fs_ptr = fs_guard.0.get_ext4_fs_ptr();

    let mut ref_: ext4_inode_ref = unsafe { core::mem::zeroed() };
    let rc = unsafe { ext4_fs_get_inode_ref(fs_ptr, ino, &mut ref_) };
    if rc != 0 {
        drop(fs_guard);
        return Err(-(rc as isize));
    }

    let inode = unsafe { &*ref_.inode };
    let size = (inode.size_hi as u64) << 32 | inode.size_lo as u64;

    let target = if size < 60 {
        // 快速符号链接：目标直接存在 inode.blocks[15] 数组中（60 字节空间）
        // blocks 在 packed struct 内可能不对齐，用 copy_nonoverlapping 读到栈上
        let mut aligned_buf = [0u8; 60];
        let src = core::ptr::addr_of!(inode.blocks) as *const u8;
        unsafe { core::ptr::copy_nonoverlapping(src, aligned_buf.as_mut_ptr(), 60) };
        aligned_buf[..size as usize].to_vec()
    } else {
        // 长符号链接：目标存在数据块中
        let mut fblock: ext4_fsblk_t = 0;
        let rc = unsafe { ext4_fs_get_inode_dblk_idx(&mut ref_, 0, &mut fblock, false) };
        if rc != 0 {
            unsafe { ext4_fs_put_inode_ref(&mut ref_); }
            drop(fs_guard);
            return Err(-(rc as isize));
        }

        let bdev = unsafe { (*ref_.fs).bdev };
        let mut block: ext4_block = unsafe { core::mem::zeroed() };
        let rc = unsafe { ext4_block_get(bdev, &mut block, fblock) };
        if rc != 0 {
            unsafe { ext4_fs_put_inode_ref(&mut ref_); }
            drop(fs_guard);
            return Err(-(rc as isize));
        }

        let data = unsafe { core::slice::from_raw_parts(block.data, size as usize) };
        let result = data.to_vec();
        unsafe { ext4_block_set(bdev, &mut block); }
        result
    };

    unsafe { ext4_fs_put_inode_ref(&mut ref_); }
    drop(fs_guard);

    core::str::from_utf8(&target).map(String::from).map_err(|_| -EIO)
}

/// 路径名解析的中间状态，对应 Linux 内核的 `nameidata`
///
/// 在逐步解析路径的每个分量时维护上下文。
pub struct Nameidata {
    /// 正在解析的完整路径字符串
    pub path: String,
    /// 当前解析到的位置（`path` 中的字节偏移）
    pub pos: usize,
    /// 当前所在的目录 dentry（下一次分量查找的起点）
    pub current_dentry: Arc<Dentry>,
    /// 链接栈：符号链接跳转时压入，`..` 时弹出，模拟文件系统路径穿越
    pub link_stack: Vec<LinkStackEntry>,
    /// 链接跳转深度计数，超过 `MAX_SYMLINK_DEPTH` 则返回 ELOOP
    pub link_depth: u32,
    /// 根目录：所有查找以此为根（类似 chroot，没有 chroot 时就是文件系统根 `/`）
    pub root: Arc<Dentry>,
}

impl Nameidata {
    /// 创建新的路径解析状态，失败返回错误码
    ///
    /// - 绝对路径（以 `/` 开头）：从 `root` 开始
    /// - 相对路径：需要 `starting_dir`，否则返回 `-EBADF`
    pub fn try_new(
        path: String,
        starting_dir: Option<Arc<Dentry>>,
        root: Arc<Dentry>,
    ) -> Result<Self, isize> {
        let current_dentry = if path.starts_with('/') {
            root.clone()
        } else {
            starting_dir.ok_or(-EBADF)?
        };
        
        Ok(Self {
            path,
            pos:0,
            current_dentry,
            link_stack: Vec::new(),
            link_depth: 0,
            root,
        })
    }

    /// 提取并消费下一个路径分量，内部跳过 '/'、检查长度。
    ///
    /// 当当前路径耗尽时自动尝试弹链接栈，透明处理符号链接剩余的路径。
    /// 只有路径和链接栈都为空时，才返回空分量表示真正结束。
    ///
    /// 返回 `Ok((name, is_last))`：
    /// - `name` 为空 + `is_last = true` 表示路径和栈都已耗尽
    /// - `is_last` 为当前路径段的最后一个分量（栈可能仍有内容，下次调用会弹栈）
    /// - 分量名超过 255 字节返回 `Err(-ENAMETOOLONG)`
    fn next_component(&mut self) -> Result<(&str, bool), isize> {
        loop {
            let bytes = self.path.as_bytes();
            let len = bytes.len();

            // 跳过当前 pos 处的所有 '/'
            while self.pos < len && bytes[self.pos] == b'/' {
                self.pos += 1;
            }

            // 当前路径耗尽，尝试弹栈
            if self.pos >= len {
                if self.try_pop_stack() {
                    continue; // 弹出栈中路径，重新解析
                }
                return Ok(("", true)); // 路径和栈都空，真正结束
            }

            let start = self.pos;

            // 找到分量结束位置（下一个 '/' 或字符串末尾）
            let end = (start..len).find(|&i| bytes[i] == b'/').unwrap_or(len);
            let name = &self.path[start..end];

            // 检查名称长度
            if name.len() > 255 {
                return Err(-ENAMETOOLONG);
            }

            // 判断之后是否还有非 '/' 字符
            let mut after = end;
            while after < len && bytes[after] == b'/' {
                after += 1;
            }
            let is_last = after >= len && self.link_stack.is_empty();
            self.pos = after;

            return Ok((name, is_last));
        }
    }

    /// 推进路径解析，走完所有中间和最后一个分量，停在最后一个分量找不到或结束的位置
    ///
    /// - 中间分量：查 dcache/磁盘，失败报错；检查目录搜索权限
    /// - 最后一个分量：先尝试查找，找到且不是需跟随的符号链接 → advance，继续循环（next_component 会弹栈）
    ///                 找到且是符号链接 + follow → 跟进去继续循环
    ///                 找不到 → 返回 LastComponent(name) 给调用方（O_CREAT 等）
    /// - next_component 内部处理链接栈弹出，walk_path 不再关心栈
    pub fn walk_path(&mut self, flags: LookupFlags, cred: &Cred) -> Result<WalkResult, isize> {
        loop {
            let (name, is_last) = self.next_component()?;
            if name.is_empty() {
                return Ok(WalkResult::Done);
            }

            let name = String::from(name);

            match name.as_str() {
                "." => {
                    if is_last { return Ok(WalkResult::Done); }
                }
                ".." => {
                    self.follow_dotdot()?;
                    if is_last { return Ok(WalkResult::Done); }
                }
                _ => {
                    // 对 current_dentry 检查：必须是目录且有搜索权限（X_OK）
                    match self.current_dentry.kind {
                        DentryKind::FakeDir => {
                            // 伪装目录：固定允许搜索
                        }
                        DentryKind::FakeFile | DentryKind::FakeLink | DentryKind::TempFile => {
                            return Err(-ENOTDIR);
                        }
                        DentryKind::Ext4 => {
                            if let Some(ino) = self.current_dentry.ino {
                                let (mode, uid, gid) = inode_stat(ino)?;
                                if mode as u32 & EXT4_INODE_MODE_TYPE_MASK != EXT4_INODE_MODE_DIRECTORY {
                                    return Err(-ENOTDIR);
                                }
                                if !cred.may_access_file(uid as u32, gid as u32, mode as u32, X_OK) {
                                    return Err(-EACCES);
                                }
                            }
                        }
                    }

                    let dentry = self.lookup_dentry(&name)?;
                    if dentry.ino.is_some() || dentry.is_fake() {
                        if is_last {
                            let follow = !flags.contains(LookupFlags::NO_FOLLOW);
                            if self.dentry_is_symlink(&dentry) && follow {
                                self.follow_symlink(&dentry, is_last)?;
                                continue;
                            }
                            // 不是符号链接或不跟随 → 前进，继续循环（next_component 会弹栈/结束）
                            self.current_dentry = dentry;
                            return Ok(WalkResult::Done);
                        }
                        else {
                            // 中间分量 → 符号链接就跟随，不是就前进
                            if self.dentry_is_symlink(&dentry) {
                                self.follow_symlink(&dentry, is_last)?;
                            } else {
                                self.current_dentry = dentry;
                            }
                        }
                    } else {
                        // dentry 存在但 inode 无效（negative dentry）
                        if is_last {
                            return Ok(WalkResult::LastComponent(name));
                        } else {
                            return Err(-ENOENT);
                        }
                    }
                }
            }
        }
    }

    /// 处理 `..`：回退到父目录。
    /// 如果当前 dentry 就是根目录（root），则不往上跳。
    fn follow_dotdot(&mut self) -> Result<(), isize> {
        // 已经是传入的根目录，不再往上
        if Arc::as_ptr(&self.current_dentry) == Arc::as_ptr(&self.root) {
            return Ok(());
        }
        if let Some(ref parent) = self.current_dentry.parent {
            self.current_dentry = parent.clone();
        }
        Ok(())
    }

    /// 尝试从链接栈弹出剩余路径。返回 `true` 表示有内容弹出（调用方应 `continue`），
    /// `false` 表示栈空，路径彻底走完。
    fn try_pop_stack(&mut self) -> bool {
        if let Some(entry) = self.link_stack.pop() {
            self.path = entry.remaining;
            self.pos = entry.pos;
            true
        } else {
            false
        }
    }

    /// 在当前目录中查找一个普通文件名，返回对应的 dentry（不修改 self.current_dentry）
    ///
    /// 始终返回一个 dentry：ino 不为 None 表示找到，None 表示 negative dentry。
    /// 这是纯查找函数，不做权限检查——由调用方 `walk_path` 负责。
    fn lookup_dentry(&self, name: &str) -> Result<Arc<Dentry>, isize> {
        // 1. 查 dcache
        if let Some(cached) = Dentry::lookup(&self.current_dentry, name) {
            return Ok(cached);
        }

        // 2. 伪装父目录：禁止落盘；按需合成动态子项，否则 negative
        if self.current_dentry.is_fake() {
            if let Some(d) = try_create_dynamic_fake(&self.current_dentry, name, &self.root) {
                return Ok(d);
            }
            return Ok(Dentry::new(None, None, &self.current_dentry, String::from(name)));
        }

        // 3. dcache 未命中 → 磁盘查找
        let parent_ino = match self.current_dentry.ino {
            Some(ino) => ino,
            None => panic!("lookup_dentry: current_dentry has no inode"),
        };

        let child_ino = load_dentry(parent_ino, name)?;
        let gen = child_ino.and_then(|ino| {
            load_inode(ino).ok().map(|c| c.disk.generation as u32)
        });
        let dentry = Dentry::new(child_ino, gen, &self.current_dentry, String::from(name));
        Ok(dentry)
    }

    /// 判断一个 dentry 是否是符号链接
    fn dentry_is_symlink(&self, dentry: &Arc<Dentry>) -> bool {
        if dentry.kind == DentryKind::FakeLink {
            return true;
        }
        if dentry.is_fake() {
            return false;
        }
        match dentry.ino {
            Some(ino) => inode_stat(ino).map_or(false, |(mode, _, _)| {
                mode as u32 & EXT4_INODE_MODE_TYPE_MASK == EXT4_INODE_MODE_SOFTLINK
            }),
            None => false,
        }
    }

    /// 判断一个 dentry 是否是目录
    fn dentry_is_dir(&self, dentry: &Arc<Dentry>) -> bool {
        match dentry.kind {
            DentryKind::FakeDir => true,
            DentryKind::FakeFile | DentryKind::FakeLink | DentryKind::TempFile => false,
            DentryKind::Ext4 => match dentry.ino {
                Some(ino) => inode_stat(ino).map_or(false, |(mode, _, _)| {
                    mode as u32 & EXT4_INODE_MODE_TYPE_MASK == EXT4_INODE_MODE_DIRECTORY
                }),
                None => false,
            },
        }
    }

    /// 当前 dentry 是否是目录
    fn is_dir(&self) -> bool {
        self.dentry_is_dir(&self.current_dentry)
    }

    /// 跟随符号链接：读取链接目标，必要时压栈剩余路径，更新 path/pos
    ///
    /// * `symlink` - 符号链接的 dentry
    /// * `is_last` - 当前分量是否是原始路径的最后一个分量
    fn follow_symlink(&mut self, symlink: &Arc<Dentry>, is_last: bool) -> Result<(), isize> {
        self.link_depth += 1;
        if self.link_depth > MAX_SYMLINK_DEPTH {
            return Err(-ELOOP);
        }

        // 如果不是最后一个分量，把剩余路径压栈
        if !is_last {
            self.link_stack.push(LinkStackEntry {
                remaining: String::from(&self.path[self.pos..]),
                pos: 0,
            });
        }

        // 读取符号链接内容（FakeLink：/proc/*/exe → 进程 exe_path）
        let target = if symlink.kind == DentryKind::FakeLink {
            let full = get_dentry_full_path(symlink, &self.root);
            crate::fs::proc::resolve_proc_exe(&full).ok_or(-ENOENT)?
        } else {
            read_symlink_content(symlink.ino.unwrap())?
        };

        if target.starts_with('/') {
            // 绝对链接：切回根目录
            self.current_dentry = self.root.clone();
        }
        // 相对链接：current_dentry 保持为符号链接的父目录

        self.path = target;
        self.pos = 0;

        Ok(())
    }
}

/// 路径名查找：解析路径，逐分量遍历目录，返回对应的 dentry
///
/// * `starting_dir` - 起始目录 dentry（绝对路径时传 `None`，相对路径传 cwd/dirfd 对应的 dentry）
/// * `name`         - 要解析的路径名（绝对或相对）
/// * `flags`        - 控制行为：`EMPTY`（允许空路径）、`NO_FOLLOW`（不跟随最后一个符号链接，默认跟随）、`DIRECTORY`（末尾必须是目录）
/// * `root`         - 根目录（所有查找以此为根，没有 chroot 时就是文件系统根 `/`）
/// * `cred`         - 调用进程的凭证（用于路径遍历的目录搜索权限检查）
///
/// 返回 `LookupResult::Found` 表示找到，`LookupResult::Notfound` 表示最后分量不存在
pub fn lookup_filename(
    starting_dir: Option<Arc<Dentry>>,
    name: &str,
    flags: LookupFlags,
    root: Arc<Dentry>,
    cred: Cred,
) -> Result<LookupResult, isize> {
    // 空路径 → ENOENT
    if name.is_empty() && !flags.contains(LookupFlags::EMPTY) {
        return Err(-ENOENT);
    }
  
    let mut nd = Nameidata::try_new(name.into(), starting_dir, root)?;

    match nd.walk_path(flags, &cred)? {
        WalkResult::Done => {
            // 已走完，检查 DIRECTORY 约束
            let  is_directory = nd.is_dir();
            if flags.contains(LookupFlags::DIRECTORY) && !is_directory {
                return Err(-ENOTDIR);
            }
            // 检查 NOT_DIRECTORY 约束（O_WRONLY/O_RDWR 打开目录时用）
            if flags.contains(LookupFlags::NOT_DIRECTORY) && is_directory {
                return Err(-EISDIR);
            }
            Ok(LookupResult::Found(nd.current_dentry.clone()))
        }
        WalkResult::LastComponent(name) => {
            // 最后一个分量在缓存/磁盘中不存在
            // current_dentry 是其父目录
            Ok(LookupResult::Notfound(nd.current_dentry.clone(), name))
        }
    }
}

/// 初始化 dcache：加载文件系统根目录 dentry（inode 2）
///
/// 根目录的父 dentry 为空（`None`），且不插入 `DCACHE`（无父 dentry 作为 key）。
/// 调用方应将返回的 `Arc<Dentry>` 作为 `lookup_filename` 等函数的 `root` 参数。
pub fn init_dentry() -> Result<Arc<Dentry>, isize> {
    if !crate::drivers::block::has_block_device() {
        let root = Dentry::new_fake_root();
        install_fake_fs(&root);
        return Ok(root);
    }
    let fs_guard = EXT4_FS.lock();
    let fs_ptr = fs_guard.0.get_ext4_fs_ptr();

    // 验证根 inode 存在
    let mut root_ref: ext4_inode_ref = unsafe { core::mem::zeroed() };
    let rc = unsafe { ext4_fs_get_inode_ref(fs_ptr, 2, &mut root_ref) };
    drop(fs_guard);
    if rc != 0 {
        return Err(-(rc as isize));
    }
    let gen = unsafe { (*root_ref.inode).generation as u32 };
    unsafe { ext4_fs_put_inode_ref(&mut root_ref) };

    let root = Dentry::new_root(Some(2), Some(gen));
    install_fake_fs(&root);
    Ok(root)
}

/// 启动时预挂伪装 FS 静态树（插入 dcache，lookup 直接命中）
fn install_fake_fs(root: &Arc<Dentry>) {
    let proc = Dentry::new_fake_dir(root, String::from("proc"));
    for name in ["meminfo", "mounts", "cpuinfo", "config.gz", "uptime", "version"] {
        Dentry::new_fake_file(&proc, String::from(name));
    }
    let proc_self = Dentry::new_fake_dir(&proc, String::from("self"));
    for name in ["maps", "stat", "status", "mounts"] {
        Dentry::new_fake_file(&proc_self, String::from(name));
    }
    Dentry::new_fake_link(&proc_self, String::from("exe"));
    let proc_net = Dentry::new_fake_dir(&proc, String::from("net"));
    Dentry::new_fake_file(&proc_net, String::from("tcp"));
    let sys = Dentry::new_fake_dir(&proc, String::from("sys"));
    let kernel = Dentry::new_fake_dir(&sys, String::from("kernel"));
    for name in ["tainted", "pid_max"] {
        Dentry::new_fake_file(&kernel, String::from(name));
    }

    let dev = Dentry::new_fake_dir(root, String::from("dev"));
    for name in ["null", "zero", "urandom", "ttyS0", "netctl"] {
        Dentry::new_fake_file(&dev, String::from(name));
    }
    // /dev/shm/<name> 按需 new_fake；此处只挂目录
    let _shm = Dentry::new_fake_dir(&dev, String::from("shm"));

    // /etc/{passwd,group,protocols}：有磁盘 /etc 则挂其下，否则自建假 /etc（与 main 一样始终可开）
    let etc = if root.is_ext4() {
        if let Ok(Some(etc_ino)) = load_dentry(2, "etc") {
            let etc_gen = load_inode(etc_ino).ok().map(|c| c.disk.generation as u32);
            match Dentry::lookup(root, "etc") {
                Some(d) => d,
                None => Dentry::new(Some(etc_ino), etc_gen, root, String::from("etc")),
            }
        } else {
            Dentry::new_fake_dir(root, String::from("etc"))
        }
    } else {
        Dentry::new_fake_dir(root, String::from("etc"))
    };
    for name in ["passwd", "group", "protocols"] {
        Dentry::new_fake_file(&etc, String::from(name));
    }
}

/// 伪装目录下动态子项（/proc/<pid>、/proc/<pid>/stat|cmdline、/dev/shm/<name>）
fn try_create_dynamic_fake(
    parent: &Arc<Dentry>,
    name: &str,
    root: &Arc<Dentry>,
) -> Option<Arc<Dentry>> {
    let parent_path = get_dentry_full_path(parent, root);
    if parent_path == "/proc" && !name.is_empty() && name.chars().all(|c| c.is_ascii_digit()) {
        return Some(Dentry::new_fake_dir(parent, String::from(name)));
    }
    if parent_path.starts_with("/proc/") {
        let rest = &parent_path["/proc/".len()..];
        if rest.chars().all(|c| c.is_ascii_digit()) {
            if name == "stat" || name == "cmdline" {
                return Some(Dentry::new_fake_file(parent, String::from(name)));
            }
            if name == "exe" {
                return Some(Dentry::new_fake_link(parent, String::from(name)));
            }
        }
    }
    //这个地方有点问题，就是他会自己莫名奇妙的创建shm
     if parent_path == "/dev/shm" && !name.is_empty() && name != "." && name != ".." {
        return Some(Dentry::new_fake_file(parent, String::from(name)));
    }
    


    None
}

/// 从给定 dentry 向上追溯直到根目录，返回完整路径字符串。
///
/// 例如 dentry 名字为 `file`，父为 `home`，父为 `/`（即为 `root`），
/// 则返回 `"/home/file"`。
pub fn get_dentry_full_path(dentry: &Arc<Dentry>, root: &Arc<Dentry>) -> String {
    let mut components: Vec<String> = Vec::new();
    let mut current = dentry.clone();

    loop {
        if Arc::as_ptr(&current) == Arc::as_ptr(root) {
            break;
        }
        components.push(current.name.clone());
        match current.parent.clone() {
            Some(parent) => current = parent,
            None => break,
        }
    }

    if components.is_empty() {
        String::from("/")
    } else {
        components.reverse();
        let mut path = String::new();
        for name in &components {
            path.push('/');
            path.push_str(name);
        }
        path
    }
}

/// dcache 内核自测：
/// - 查找 `/musl/ltp`（目录）→ 验证 FOUND + 类型为 DIR
/// - 查找 `/musl/ltp/ltx`（普通文件）→ 验证 FOUND + 类型非 DIR
/// - 查找 `/musl/ltp/nothing`（不存在）→ 验证 NOTFOUND
/// - `get_dentry_full_path` 对 `/musl/ltp/ltx` 反向拼路径

impl Drop for Dentry {
    fn drop(&mut self) {
        // dcache 不再持有本 dentry 时，说明它已被 replace 覆盖（正↔负），
        // 不要在 Drop 里 remove，否则会误删同名 key 上的新 dentry。
    }
}
