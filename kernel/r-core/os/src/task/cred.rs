//! Linux-style process credentials and capabilities.
//!
//! capability 编号与 Linux `include/uapi/linux/capability.h` 一致（当前 `CAP_LAST_CAP = 40`）。

use crate::syscall::errno::*;
use crate::drivers::EXT4_FS;
use alloc::ffi::CString;
use alloc::vec::Vec;
use lwext4_rust::bindings::{ext4_inode, ext4_raw_inode_fill};


/// 低 32 位掩码（cap 0–31，对应 capget v3 的 `data[0]`）。
pub const CAP_MASK_LOW: u64 = 0xFFFF_FFFF;

// ---- cap 0–31（`data[0]`）----

/// 修改文件属主（chown 等），不受进程 uid 限制。
pub const CAP_CHOWN: u32 = 0;
/// 绕过 DAC 读/写/执行权限检查（仍受部分 mount 选项约束）。
pub const CAP_DAC_OVERRIDE: u32 = 1;
/// 绕过 DAC 读/搜索目录权限检查。
pub const CAP_DAC_READ_SEARCH: u32 = 2;
/// 绕过对文件属主必须是进程 uid 的限制（如 chmod、utime）。
pub const CAP_FOWNER: u32 = 3;
/// 允许设置文件的 setuid/setgid 位及 sticky 位。
pub const CAP_FSETID: u32 = 4;
/// 向任意进程发送信号（kill 等）；不授予 ptrace 权限。
pub const CAP_KILL: u32 = 5;
/// 允许 setgid/setregid/setgroups 等修改进程 gid。
pub const CAP_SETGID: u32 = 6;
/// 允许 setuid/setreuid/setresuid 等修改进程 uid。
pub const CAP_SETUID: u32 = 7;
/// 允许修改进程自身的 capability 集合（capset、PR_SET_KEEPCAPS 等）。
pub const CAP_SETPCAP: u32 = 8;
/// 允许设置文件的 immutable / append-only 等不可变属性（ext4 等）。
pub const CAP_LINUX_IMMUTABLE: u32 = 9;
/// 允许绑定到小于 1024 的特权 TCP/UDP 端口。
pub const CAP_NET_BIND_SERVICE: u32 = 10;
/// 允许网络广播及多播。
pub const CAP_NET_BROADCAST: u32 = 11;
/// 允许网络管理操作（接口配置、路由、防火墙等）。
pub const CAP_NET_ADMIN: u32 = 12;
/// 允许使用原始套接字（RAW socket）及 PACKET 套接字。
pub const CAP_NET_RAW: u32 = 13;
/// 允许锁定共享内存（mlock）超过 ulimit 限制。
pub const CAP_IPC_LOCK: u32 = 14;
/// 允许 IPC 对象权限检查时将 euid 视为对象属主（msgctl/shmctl 等）。
pub const CAP_IPC_OWNER: u32 = 15;
/// 允许加载/卸载内核模块（init_module、delete_module）。
pub const CAP_SYS_MODULE: u32 = 16;
/// 允许 raw I/O 端口访问及 /dev/mem、/dev/kmem 等操作。
pub const CAP_SYS_RAWIO: u32 = 17;
/// 允许 chroot(2) 改变根目录。
pub const CAP_SYS_CHROOT: u32 = 18;
/// 允许 ptrace 任意进程（否则只能跟踪子进程）。
pub const CAP_SYS_PTRACE: u32 = 19;
/// 允许配置进程 accounting（acct 等）。
pub const CAP_SYS_PACCT: u32 = 20;
/// 允许执行各种系统管理操作（mount、swapon、模块加载等）。
pub const CAP_SYS_ADMIN: u32 = 21;
/// 允许 reboot(2) 及 kexec_load 等重启相关操作。
pub const CAP_SYS_BOOT: u32 = 22;
/// 允许提高进程 nice 优先级（低于 0）及修改其他进程的 nice。
pub const CAP_SYS_NICE: u32 = 23;
/// 允许调整资源限制（setrlimit、quota 等）超过普通进程上限。
pub const CAP_SYS_RESOURCE: u32 = 24;
/// 允许 settimeofday、clock_settime、adjtimex 等修改系统时钟。
pub const CAP_SYS_TIME: u32 = 25;
/// 允许配置 TTY 设备（stty、ioctl 等）。
pub const CAP_SYS_TTY_CONFIG: u32 = 26;
/// 允许 mknod 创建设备节点。
pub const CAP_MKNOD: u32 = 27;
/// 允许建立文件租约（fcntl F_SETLEASE）。
pub const CAP_LEASE: u32 = 28;
/// 允许写入审计日志。
pub const CAP_AUDIT_WRITE: u32 = 29;
/// 允许配置审计系统。
pub const CAP_AUDIT_CONTROL: u32 = 30;
/// 允许在文件 xattr 上设置 capability 扩展属性（setfcap）。
pub const CAP_SETFCAP: u32 = 31;

// ---- cap 32–40（`data[1]` 低 9 位；cap 41–63 在 Linux 中尚未分配）----

/// 绕过 MAC（强制访问控制）策略限制（LSM 场景）。
pub const CAP_MAC_OVERRIDE: u32 = 32;
/// 允许修改 MAC 策略配置或状态（LSM 场景）。
pub const CAP_MAC_ADMIN: u32 = 33;
/// 允许配置内核 syslog（printk 行为等）。
pub const CAP_SYSLOG: u32 = 34;
/// 允许触发唤醒系统的事件（如 RTC alarm）。
pub const CAP_WAKE_ALARM: u32 = 35;
/// 允许阻止系统挂起（suspend）。
pub const CAP_BLOCK_SUSPEND: u32 = 36;
/// 允许通过多播 netlink 读取审计日志。
pub const CAP_AUDIT_READ: u32 = 37;
/// 允许 perf_events、i915_perf 等性能观测特权操作。
pub const CAP_PERFMON: u32 = 38;
/// 允许加载高级 BPF 程序、创建各类 BPF map 等。
pub const CAP_BPF: u32 = 39;
/// 允许 checkpoint/restore、clone3 PID 选择、写 ns_last_pid 等。
pub const CAP_CHECKPOINT_RESTORE: u32 = 40;

/// 当前 Linux 已定义的最高 capability 编号（`/proc/sys/kernel/cap_last_cap`）。
pub const CAP_LAST_CAP: u32 = CAP_CHECKPOINT_RESTORE;

/// 高 32 位中当前 Linux 已定义的 cap（cap 32–40，对应 capget v3 的 `data[1]` 低 9 位）。
pub const CAP_MASK_HIGH: u64 = 0x1FF;
/// 当前内核支持的全部 capability（cap 0–`CAP_LAST_CAP`）。
pub const CAP_MASK_ALL: u64 = (1u64 << (CAP_LAST_CAP + 1)) - 1;

/// 判断 cap 编号是否在 Linux 当前合法范围内（0..=CAP_LAST_CAP）。
#[inline]
pub const fn cap_valid(cap: u32) -> bool {
    cap <= CAP_LAST_CAP
}

/// cap 编号 → u64 位图中的 word 索引（0 = 低 32 位，1 = 高 32 位）。
#[inline]
pub const fn cap_to_index(cap: u32) -> u32 {
    cap >> 5
}

/// cap 编号 → 其所在 u32 word 内的 bit 掩码（`1 << (cap & 31)`）。
#[inline]
pub const fn cap_to_mask(cap: u32) -> u32 {
    1u32 << (cap & 31)
}

/// inode mode：set-user-ID 位（exec 时 euid ← 文件属主 uid）。
pub const S_ISUID: u16 = 0o4000;
/// inode mode：set-group-ID 位（exec 时 egid ← 文件属组 gid）。
pub const S_ISGID: u16 = 0o2000;
/// inode mode：group 执行位（setgid exec 生效需要此位）。
pub const S_IXGRP: u16 = 0o0010;
/// inode mode：sticky 位（目录上限制删除/改名非自有条目）。
pub const S_ISVTX: u32 = 0o1000;
/// access(2) / faccessat：读权限。
pub const R_OK: u32 = 4;
/// access(2) / faccessat：写权限。
pub const W_OK: u32 = 2;
/// access(2) / faccessat：执行权限。
pub const X_OK: u32 = 1;

/// SECBIT_KEEP_CAPS: setuid exec 后保留 capability。
pub const SECBIT_KEEP_CAPS: u32 = 1;
/// SECBIT_NO_SETUID_FIXUP: exec 时不根据 setuid/setgid 位调整 uid/gid。
pub const SECBIT_NO_SETUID_FIXUP: u32 = 2;
/// SECBIT_NOROOT: exec 时不授予 root 的 capability。
pub const SECBIT_NOROOT: u32 = 4;
/// SECBIT_KEEP_CAPS_LOCKED: 锁定 SECBIT_KEEP_CAPS，禁止修改。
pub const SECBIT_KEEP_CAPS_LOCKED: u32 = 1 << 4;
/// SECBIT_NO_SETUID_FIXUP_LOCKED: 锁定 SECBIT_NO_SETUID_FIXUP。
pub const SECBIT_NO_SETUID_FIXUP_LOCKED: u32 = 1 << 5;
/// SECBIT_NOROOT_LOCKED: 锁定 SECBIT_NOROOT。
pub const SECBIT_NOROOT_LOCKED: u32 = 1 << 6;

/// 可执行文件 `security.capability` xattr 解析结果（VFS cap revision 2/3）。
#[derive(Clone, Debug, Default)]
pub struct FileCaps {
    /// 文件授予的 permitted 集合（cap 0–63）。
    pub permitted: u64,
    /// 文件授予的 inheritable 集合。
    pub inheritable: u64,
    /// xattr 是否带 `VFS_CAP_FLAGS_EFFECTIVE`（如 `cap_net_raw+ep` 的 `e`）。
    pub effective: bool,
}

impl FileCaps {
    /// xattr 是否存在且解析出非空 cap 集。
    pub fn is_set(&self) -> bool {
        self.permitted != 0 || self.inheritable != 0
    }
}

/// 进程凭证，同一线程组内所有线程共享（对应 Linux struct cred 的精简版）。
#[derive(Clone, Debug)]
pub struct Cred {
    /// 真实用户 ID（real uid）。
    pub uid: u32,
    /// 有效用户 ID（effective uid），多数权限检查以此为准。
    pub euid: u32,
    /// saved 用户 ID，setuid 系列 syscall 在 uid/euid/suid 之间切换时使用。
    pub suid: u32,
    /// 真实组 ID（real gid）。
    pub gid: u32,
    /// 有效组 ID（effective gid）。
    pub egid: u32,
    /// saved 组 ID，setgid 系列 syscall 使用。
    pub sgid: u32,
    /// 文件系统操作用户 ID（open/stat 等 DAC 检查，默认等于 euid）。
    pub fsuid: u32,
    /// 文件系统操作组 ID（默认等于 egid）。
    pub fsgid: u32,
    /// 附加组列表（supplementary groups），不含 egid。
    pub groups: Vec<u32>,
    /// 当前生效的 capability 位图（64 bit；cap N 对应 bit N）。
    pub cap_effective: u64,
    /// 进程允许持有的 capability 上限（capset 不能超出此集合）。
    pub cap_permitted: u64,
    /// 可通过 exec 继承给子程序的 capability 子集。
    pub cap_inheritable: u64,
    /// exec 后自动激活的 capability 集合（ambient set）。
    pub cap_ambient: u64,
    /// 安全位（securebits），控制 setuid root 后是否保留 cap 等（prctl）。
    pub securebits: u32,
    /// 创建文件时的默认权限掩码（creat/open 与 mode 按位与 ~umask）。
    pub umask: u32,
    /// PR_SET_NO_NEW_PRIVS：禁止 exec 提权（设后永久锁死）。
    pub no_new_privs: bool,
    /// 能力边界集合（bounding set）：本进程及其所有子孙的 capability 上限。
    pub cap_bset: u64,
}

impl Cred {
    /// 构造 root 默认凭证：uid/gid 均为 0，cap 0–40 全开，umask 为 022。
    pub fn root() -> Self {
        Self {
            uid: 0,
            euid: 0,
            suid: 0,
            gid: 0,
            egid: 0,
            sgid: 0,
            fsuid: 0,
            fsgid: 0,
            groups: Vec::new(),
            cap_effective: CAP_MASK_ALL,
            cap_permitted: CAP_MASK_ALL,
            cap_inheritable: CAP_MASK_ALL,
            cap_ambient: 0,
            securebits: 0,
            umask: 0o022,
            no_new_privs: false,
            cap_bset: CAP_MASK_ALL,
        }
    }

    /// 判断 effective uid 是否为 0（传统意义上的「当前是 root 身份」）。
    pub fn is_root(&self) -> bool {
        self.euid == 0
    }

    /// 检查 cap 是否在 effective 集合中（仅看当前生效位，不做 permitted 校验）。
    pub fn has_cap(&self, cap: u32) -> bool {
        if cap >= 64 {
            return false;
        }
        (self.cap_effective >> cap) & 1 != 0
    }

    /// 检查进程是否具备某项 capability（effective 与 permitted 均须置位，供 syscall 权限判断）。
    pub fn capable(&self, cap: u32) -> bool {
        self.has_cap(cap) && (self.cap_permitted >> cap) & 1 != 0
    }

    /// kill/tkill/tgkill 权限：CAP_KILL，或 uid/euid 与目标四向匹配。
    pub fn may_send_signal(&self, target_uid: u32, target_euid: u32) -> bool {
        self.capable(CAP_KILL)
            || self.uid == target_uid
            || self.uid == target_euid
            || self.euid == target_uid
            || self.euid == target_euid
    }

    /// setpriority：CAP_SYS_NICE；否则仅能对同 uid 进程降低优先级（增大 nice 值）。
    pub fn may_set_nice(
        &self,
        target_uid: u32,
        target_euid: u32,
        current_nice: i32,
        new_nice: i32,
    ) -> isize {
        if self.capable(CAP_SYS_NICE) {
            return 0;
        }
        let same_user = self.uid == target_uid
            || self.uid == target_euid
            || self.euid == target_uid
            || self.euid == target_euid;
        if !same_user {
            return -EPERM;
        }
        if new_nice < current_nice {
            return -EACCES;
        }
        0
    }

    /// 判断 gid 是否为进程的有效组或附加组之一（文件 group 权限检查用）。
    pub fn in_group(&self, gid: u32) -> bool {
        gid == self.egid || self.groups.contains(&gid)
    }

    /// 文件系统 DAC 组匹配：fsgid 或附加组（同 Linux inode_permission）。
    pub fn in_fs_group(&self, gid: u32) -> bool {
        gid == self.fsgid || self.groups.contains(&gid)
    }

    /// Linux chown(2)/fchown(2) 权限：无 CAP_CHOWN 时文件须归 fsuid 所有；
    /// 改 owner 只能设为 fsuid；改 group 只能设为 fsgid 或附加组（`-1` 表示不变）。
    pub fn may_chown(
        &self,
        file_uid: u32,
        file_gid: u32,
        new_owner: u32,
        new_group: u32,
    ) -> bool {
        if self.capable(CAP_CHOWN) {
            return true;
        }
        if file_uid != self.fsuid {
            return false;
        }
        if (new_owner as i32) != -1 && new_owner != file_uid && new_owner != self.fsuid {
            return false;
        }
        if (new_group as i32) != -1
            && new_group != file_gid
            && new_group != self.fsgid
            && !self.in_fs_group(new_group)
        {
            return false;
        }
        true
    }

    /// 检查对文件的 DAC 权限（用 fsuid/fsgid，供 open/exec/faccessat 等）。
    pub fn may_access_file(
        &self,
        file_uid: u32,
        file_gid: u32,
        file_mode: u32,
        want: u32,
    ) -> bool {
        if self.capable(CAP_DAC_OVERRIDE) {
            // root 可绕过所有 DAC
            // 唯一例外：普通文件无任何 x 位时不可执行（Linux 安全策略）
            if want & X_OK != 0 {
                let ftype = file_mode & 0xF000;
                let perm = file_mode & 0o777;
                // 仅普通文件（或类型未知）才拦截无 x 位的情况
                // 目录（0x4000）即使无 x 位也放行
                let is_reg = ftype == 0x8000 || ftype == 0;
                if is_reg && (perm & 0o111) == 0 {
                    return false;
                }
            }
            return true;
        }
        let perm = file_mode & 0o777;
        let shift = if self.fsuid == file_uid {
            6
        } else if self.in_fs_group(file_gid) {
            3
        } else {
            0
        };
        if want & R_OK != 0 && (perm & (0o4 << shift)) == 0 {
            return false;
        }
        if want & W_OK != 0 && (perm & (0o2 << shift)) == 0 {
            return false;
        }
        if want & X_OK != 0 && (perm & (0o1 << shift)) == 0 {
            return false;
        }
        true
    }

    /// faccessat/faccessat2 专用权限检查（不修改 cred，直接内联判断）：
    /// - `use_effective=true`  → 用有效身份（euid/egid + capable(CAP_DAC_OVERRIDE)）
    /// - `use_effective=false` → 用真实身份（uid/gid），capability 不参与绕过
    pub fn may_access_for_faccess(
        &self,
        use_effective: bool,
        file_uid: u32,
        file_gid: u32,
        file_mode: u32,
        want: u32,
    ) -> bool {
        // 有效身份 + root → 绕过 DAC
        if use_effective && self.capable(CAP_DAC_OVERRIDE) {
            if want & X_OK != 0 {
                let ftype = file_mode & 0xF000;
                let perm = file_mode & 0o777;
                let is_reg = ftype == 0x8000 || ftype == 0;
                if is_reg && (perm & 0o111) == 0 {
                    return false;
                }
            }
            return true;
        }

        let (uid, gid) = if use_effective {
            (self.euid, self.egid)
        } else {
            (self.uid, self.gid)
        };

        let perm = file_mode & 0o777;
        let shift = if uid == file_uid {
            6
        } else if file_gid == gid || self.groups.contains(&file_gid) {
            3
        } else {
            0
        };

        if want & R_OK != 0 && (perm & (0o4 << shift)) == 0 { return false; }
        if want & W_OK != 0 && (perm & (0o2 << shift)) == 0 { return false; }
        if want & X_OK != 0 && (perm & (0o1 << shift)) == 0 { return false; }
        true
    }

    /// O_NOATIME 权限：调用者必须持有 CAP_FOWNER，或 fsuid == file_uid（即文件 owner）。
    pub fn may_noatime(&self, file_uid: u32) -> bool {
        self.capable(CAP_FOWNER) || self.fsuid == file_uid
    }

    /// sticky 目录中删除/改名已有条目：须为条目 owner、目录 owner，或 `CAP_FOWNER`。
    pub fn may_delete_in_sticky_dir(
        &self,
        dir_uid: u32,
        _dir_gid: u32,
        dir_mode: u32,
        entry_uid: u32,
    ) -> bool {
        if dir_mode & S_ISVTX == 0 {
            return true;
        }
        if self.capable(CAP_FOWNER) {
            return true;
        }
        self.fsuid == entry_uid || self.fsuid == dir_uid
    }
    ///这是我拿AI写的我真没招了，他太难了
    /// exec 后更新 cred。
    /// - S_ISUID → euid=file_uid；S_ISGID+S_IXGRP → egid=file_gid（不改 real uid/gid）
    /// - file caps 存在 → pP'=(pI&fI)|fP, pE'=fE?pP':0, pA'=0
    /// - 无 file caps：permitted 清零；euid==0||uid==0 && !NOROOT → permitted=全开
    ///   euid==0 && !NOROOT → effective=permitted；否则 effective=ambient
    ///   id 变更 → ambient=0
    /// - exec 后自动清除 KEEP_CAPS
    /// - no_new_privs → 直接返回 old clone
    pub fn on_exec(
        old: &Self,
        file_uid: u32,
        file_gid: u32,
        file_mode: u16,
        file_caps: Option<&FileCaps>,
    ) -> Self {
        let mut c = old.clone();

        if old.no_new_privs {
            return c;
        }

        let setuid = file_mode & S_ISUID != 0;
        let setgid = file_mode & (S_ISGID | S_IXGRP) == S_ISGID | S_IXGRP;

        if setuid {
            c.euid = file_uid;
        }
        if setgid {
            c.egid = file_gid;
        }

        Self::apply_caps_on_exec(&mut c, old, file_caps);

        c.suid = c.euid;
        c.sgid = c.egid;
        c.securebits &= !SECBIT_KEEP_CAPS;
        c.fsuid = c.euid;
        c.fsgid = c.egid;
        c
    }

    /// exec 时 capability 变换（`on_exec` 内部使用）。
    /// 这是我拿AI写的我真没招了，他太难了
    fn apply_caps_on_exec(
        c: &mut Self,
        old: &Self,
        file_caps: Option<&FileCaps>,
    ) {
        let noroot = (old.securebits & SECBIT_NOROOT) != 0;

        if let Some(fc) = file_caps.filter(|fc| fc.is_set()) {
            let new_permitted = ((old.cap_inheritable & fc.inheritable)
                | fc.permitted)
                & old.cap_bset;
            c.cap_permitted = new_permitted;
            c.cap_inheritable = old.cap_inheritable & new_permitted;
            c.cap_effective = if fc.effective { new_permitted } else { 0 };
            c.cap_ambient = 0;
            return;
        }
        let id_changed = c.euid != old.euid || c.egid != old.egid;
        c.cap_permitted = 0;
        if (c.euid == 0 || c.uid == 0) && !noroot {
            c.cap_permitted = (CAP_MASK_ALL & old.cap_bset) | old.cap_inheritable;
        }
        c.cap_ambient = if id_changed { 0 } else { old.cap_ambient };
        c.cap_permitted |= c.cap_ambient;
        c.cap_effective = if c.euid == 0 && !noroot {
            c.cap_permitted
        } else {
            c.cap_ambient
        };
    }

    /// 取 cap_effective 低 32 位（capget v3 `data[0].effective`）。
    pub fn cap_effective_lo(&self) -> u32 {
        self.cap_effective as u32
    }

    /// 取 cap_effective 高 32 位（capget v3 `data[1].effective`）。
    pub fn cap_effective_hi(&self) -> u32 {
        (self.cap_effective >> 32) as u32
    }

    /// 取 cap_permitted 低 32 位。
    pub fn cap_permitted_lo(&self) -> u32 {
        self.cap_permitted as u32
    }

    /// 取 cap_permitted 高 32 位。
    pub fn cap_permitted_hi(&self) -> u32 {
        (self.cap_permitted >> 32) as u32
    }

    /// 取 cap_inheritable 低 32 位。
    pub fn cap_inheritable_lo(&self) -> u32 {
        self.cap_inheritable as u32
    }

    /// 取 cap_inheritable 高 32 位。
    pub fn cap_inheritable_hi(&self) -> u32 {
        (self.cap_inheritable >> 32) as u32
    }

    /// 更新 cap_effective 低 32 位，保留高 32 位不变。
    pub fn set_cap_effective_lo(&mut self, lo: u32) {
        self.cap_effective = (self.cap_effective & !CAP_MASK_LOW) | lo as u64;
    }

    /// 更新 cap_effective 高 32 位，保留低 32 位不变。
    pub fn set_cap_effective_hi(&mut self, hi: u32) {
        self.cap_effective = (self.cap_effective & CAP_MASK_LOW) | ((hi as u64) << 32);
    }

    /// 更新 cap_permitted 低 32 位，保留高 32 位不变。
    pub fn set_cap_permitted_lo(&mut self, lo: u32) {
        self.cap_permitted = (self.cap_permitted & !CAP_MASK_LOW) | lo as u64;
    }

    /// 更新 cap_permitted 高 32 位，保留低 32 位不变。
    pub fn set_cap_permitted_hi(&mut self, hi: u32) {
        self.cap_permitted = (self.cap_permitted & CAP_MASK_LOW) | ((hi as u64) << 32);
    }

    /// 更新 cap_inheritable 低 32 位，保留高 32 位不变。
    pub fn set_cap_inheritable_lo(&mut self, lo: u32) {
        self.cap_inheritable = (self.cap_inheritable & !CAP_MASK_LOW) | lo as u64;
    }

    /// 更新 cap_inheritable 高 32 位，保留低 32 位不变。
    pub fn set_cap_inheritable_hi(&mut self, hi: u32) {
        self.cap_inheritable = (self.cap_inheritable & CAP_MASK_LOW) | ((hi as u64) << 32);
    }

    /// 将 faccessat(2) 的 mode 转为 `may_access_file` 的 want 掩码，这是AI生成的他说这样结构清晰，但其实没必要
    pub fn faccessat_mode_to_want(mode: usize) -> u32 {
        let mut want = 0u32;
        if mode & 4 != 0 {
            want |= R_OK;
        }
        if mode & 2 != 0 {
            want |= W_OK;
        }
        if mode & 1 != 0 {
            want |= X_OK;
        }
        want
    }

    fn uid_in_set(&self, id: u32) -> bool {
        id == self.uid || id == self.euid || id == self.suid
    }

    fn gid_in_set(&self, id: u32) -> bool {
        id == self.gid || id == self.egid || id == self.sgid
    }

    fn uid_in_fs_set(&self, id: u32) -> bool {
        self.uid_in_set(id) || id == self.fsuid
    }

    fn gid_in_fs_set(&self, id: u32) -> bool {
        self.gid_in_set(id) || id == self.fsgid
    }

    /// set*uid/set*gid 成功后：fsuid/fsgid 跟随 effective id（同 Linux setuid(2) 等）。
    #[inline]
    fn sync_fs_ids_from_effective(&mut self) {
        self.fsuid = self.euid;
        self.fsgid = self.egid;
    }

    /// Linux cap_emulate_setxuid：set*uid 后根据 uid 变化调整 capability。
    /// 规则（三个独立 if）：
    /// 1. old 任一 uid 为 0 且 new 全部非 0：KEEP_CAPS 保 permitted，否则全清
    /// 2. euid 变化且新 euid≠0：清 effective
    /// 3. euid 从非 0 变为 0：effective = permitted
    #[inline]
    fn cap_emulate_setxuid(&mut self, old: &Self) {
        let old_any_root = old.uid == 0 || old.euid == 0 || old.suid == 0;
        let new_all_non_root = self.uid != 0 && self.euid != 0 && self.suid != 0;

        // Rule 1: 完全失去 root 身份（old 有任一 root uid，new 三者全部非 0）
        if old_any_root && new_all_non_root {
            if (old.securebits & SECBIT_KEEP_CAPS) != 0 {
                self.cap_effective = self.cap_permitted;
            } else {
                self.cap_effective = 0;
                self.cap_permitted = 0;
            }
        }
        // Rule 2: euid 变化且新 euid ≠ 0 → 清 effective
        if old.euid != self.euid && self.euid != 0 {
            self.cap_effective = 0;
        }
        // Rule 3: euid 变为 0 → effective = permitted
        if old.euid != 0 && self.euid == 0 {
            self.cap_effective = self.cap_permitted;
        }
    }

    /// `setuid(2)`：privileged 设 uid=euid=suid；否则 uid 等于 ruid/euid/suid 任一即放行，设 euid=suid=uid。
    pub fn apply_setuid(&mut self, uid: u32) -> Result<(), isize> {
        let old = self.clone();
        if self.capable(CAP_SETUID) {
            self.uid = uid;
            self.euid = uid;
            self.suid = uid;
        } else if self.uid_in_set(uid) {
            self.euid = uid;
            self.suid = uid;
        } else {
            return Err(-EPERM);
        }
        self.cap_emulate_setxuid(&old);
        self.sync_fs_ids_from_effective();
        Ok(())
    }

    /// `setgid(2)`：与 setuid 对称。
    pub fn apply_setgid(&mut self, gid: u32) -> Result<(), isize> {
        if self.capable(CAP_SETGID) {
            self.gid = gid;
            self.egid = gid;
            self.sgid = gid;
        } else if self.gid_in_set(gid) {
            self.egid = gid;
            self.sgid = gid;
        } else {
            return Err(-EPERM);
        }
        self.sync_fs_ids_from_effective();
        Ok(())
    }

    /// `setresuid(2)`：`None` 表示该参数为 -1 不改；显式传了 suid 则不再隐式对齐。
    pub fn apply_setresuid(
        &mut self,
        ruid: Option<u32>,
        euid: Option<u32>,
        suid: Option<u32>,
    ) -> Result<(), isize> {
        if ruid.is_none() && euid.is_none() && suid.is_none() {
            return Ok(());
        }
        let old = self.clone();
        if !self.capable(CAP_SETUID) {
            if let Some(r) = ruid {
                if !self.uid_in_set(r) {
                    return Err(-EPERM);
                }
            }
            if let Some(e) = euid {
                if !self.uid_in_set(e) {
                    return Err(-EPERM);
                }
            }
            if let Some(s) = suid {
                if !self.uid_in_set(s) {
                    return Err(-EPERM);
                }
            }
        }
        if let Some(r) = ruid {
            self.uid = r;
        }
        if let Some(e) = euid {
            self.euid = e;
        }
        if let Some(s) = suid {
            self.suid = s;
        }
        self.cap_emulate_setxuid(&old);
        self.sync_fs_ids_from_effective();
        Ok(())
    }

    /// `setresgid(2)`：显式传了 sgid 则不再隐式对齐。
    pub fn apply_setresgid(
        &mut self,
        rgid: Option<u32>,
        egid: Option<u32>,
        sgid: Option<u32>,
    ) -> Result<(), isize> {
        if rgid.is_none() && egid.is_none() && sgid.is_none() {
            return Ok(());
        }
        if !self.capable(CAP_SETGID) {
            if let Some(r) = rgid {
                if !self.gid_in_set(r) {
                    return Err(-EPERM);
                }
            }
            if let Some(e) = egid {
                if !self.gid_in_set(e) {
                    return Err(-EPERM);
                }
            }
            if let Some(s) = sgid {
                if !self.gid_in_set(s) {
                    return Err(-EPERM);
                }
            }
        }
        if let Some(r) = rgid {
            self.gid = r;
        }
        if let Some(e) = egid {
            self.egid = e;
        }
        if let Some(s) = sgid {
            self.sgid = s;
        }
        self.sync_fs_ids_from_effective();
        Ok(())
    }

    /// `setreuid(2)`：先走 setresuid(ruid, euid, -1)；未显式传 suid 时再按 Linux 隐式对齐 saved uid。
    pub fn apply_setreuid(&mut self, ruid: Option<u32>, euid: Option<u32>) -> Result<(), isize> {
        let old_uid = self.uid;
        self.apply_setresuid(ruid, euid, None)?;
        if ruid.is_some() || euid.is_some_and(|e| e != old_uid) {
            self.suid = self.euid;
        }
        Ok(())
    }

    /// `setregid(2)`。
    pub fn apply_setregid(&mut self, rgid: Option<u32>, egid: Option<u32>) -> Result<(), isize> {
        let old_gid = self.gid;
        self.apply_setresgid(rgid, egid, None)?;
        if rgid.is_some() || egid.is_some_and(|e| e != old_gid) {
            self.sgid = self.egid;
        }
        Ok(())
    }

    /// `setfsuid(2)`：返回旧 fsuid；`uid == -1` 仅查询；其余负值按 uid_t 转换（同 Linux）。
    pub fn apply_setfsuid(&mut self, uid: i32) -> u32 {
        let old = self.fsuid;
        if uid == -1 {
            return old;
        }
        let uid = uid as u32;
        if self.capable(CAP_SETUID) || self.uid_in_fs_set(uid) {
            self.fsuid = uid;
        }
        old
    }

    /// `setfsgid(2)`：与 setfsuid 对称。
    pub fn apply_setfsgid(&mut self, gid: i32) -> u32 {
        let old = self.fsgid;
        if gid == -1 {
            return old;
        }
        let gid = gid as u32;
        if self.capable(CAP_SETGID) || self.gid_in_fs_set(gid) {
            self.fsgid = gid;
        }
        old
    }

    /// 附加组数量上限（`NGROUPS_MAX` 精简）。
    pub const NGROUPS_MAX: usize = 65536;

    /// `setgroups(2)`：仅 root 或 CAP_SETGID；不含 egid。
    pub fn apply_setgroups(&mut self, groups: Vec<u32>) -> Result<(), isize> {
        if !self.capable(CAP_SETGID) {
            return Err(-EPERM);
        }
        if groups.len() > Self::NGROUPS_MAX {
            return Err(-EINVAL);
        }
        self.groups = groups;
        Ok(())
    }
}

/// 解析 uid/gid syscall 参数：-1 → None，负值 → EINVAL。
pub fn parse_id_arg(id: i32) -> Result<Option<u32>, isize> {
    if id == -1 {
        Ok(None)
    } else if id < 0 {
        Err(-EINVAL)
    } else {
        Ok(Some(id as u32))
    }
}

/// Check if the parent directory of `path` has the setgid bit set.
/// If so, return `Some(parent_gid)`; otherwise `None`.
pub fn check_parent_setgid(path: &str) -> Option<u32> {
    let parent = match path.rfind('/') {
        Some(0) => "/",
        Some(pos) => &path[..pos],
        None => return None,
    };
    let cp = match CString::new(parent) { Ok(c) => c, Err(_) => return None };
    let mut ri = 0u32;
    let _fs_guard = EXT4_FS.lock();
    let mut ino: ext4_inode = unsafe { core::mem::zeroed() };
    if unsafe { ext4_raw_inode_fill(cp.as_ptr(), &mut ri, &mut ino) } == 0 {
        if ino.mode as u32 & (S_ISGID as u32) != 0 {
            return Some(ino.gid as u32);
        }
    }
    None
}
