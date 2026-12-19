//! /proc 伪文件系统
//!
//! 轻量级 /proc 实现，在 syscall 层面拦截路径，不依赖磁盘数据。
//! 所有内容在 read() 时动态生成。

use super::File;
use crate::fs::socket::proc_net_tcp;
use crate::mm::{frame_stats, UserBuffer};
use crate::sync::SpinLock;
use crate::syscall::errno::*;
use crate::task::{current_process, get_pid_list, PID2PCB};
use alloc::string::{String, ToString};
use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;
use alloc::format;

/// /proc 下静态条目数量
const PROC_ENTRIES_NUM: usize = 10;

/// /proc 目录条目类型
#[derive(Clone)]
enum ProcEntryType {
    File,
    Dir,
    Link,
}

struct ProcEntry {
    name: String,
    inode: u64,
    entry_type: ProcEntryType,
}

/// /proc 目录和 /proc/(num) 目录
pub struct ProcDir {
    path: String,
    /// 当前读取偏移
    offset: SpinLock<usize>,
}

/// /proc 下的普通文件（带读取位置跟踪）
pub struct ProcFile {
    /// 文件路径
    path: String,
    /// 当前读取偏移
    offset: SpinLock<usize>,
}

impl ProcDir {
    /// 创建虚拟目录文件句柄
    pub fn new(path: String) -> Self {
        Self { path, offset: SpinLock::new(0) }
    }
    /// 目录路径（如 `/proc`、`/proc/1`）
    pub fn path(&self) -> &str {
        &self.path
    }
    /// 获取偏移(第几个目录项)
    pub fn get_offset(&self) -> usize {
        *self.offset.lock()
    }
    /// 设置偏移(第几个目录项)
    pub fn set_offset(&self, offset: usize) {
        *self.offset.lock() = offset;
    }
}

impl ProcFile {
    /// 创建新的 ProcFile 实例
    pub fn new(path: String) -> Self {
        ProcFile { path, offset: SpinLock::new(0) }
    }
    /// 文件路径（如 `/proc/meminfo`）
    pub fn path(&self) -> &str {
        &self.path
    }
    /// seek 操作
    pub fn seek(&self, offset: isize, whence: u32) -> isize {
        let content_len = generate_content(self.path.as_str()).len();
        let mut cur = self.offset.lock();
        let new_offset = match whence {
            0 => offset as usize,                              // SEEK_SET
            1 => ((*cur as isize) + offset) as usize,          // SEEK_CUR
            2 => ((content_len as isize) + offset) as usize,   // SEEK_END
            _ => return -1,
        };
        *cur = new_offset.min(content_len);
        *cur as isize
    }
    /// 获取文件大小
    pub fn get_size(&self) -> usize {
        generate_content(self.path.as_str()).len()
    }
}

impl File for ProcDir {
    fn readable(&self) -> bool { true }
    fn writable(&self) -> bool { false }
    fn read(&self, mut buf: UserBuffer) -> usize {
        let mut offset = self.offset.lock();
        let (entries_data, next_offset) = get_fake_dir_dirent(&self.path, *offset, 4096);
        let mut copied = 0;
        for slice in buf.buffers.iter_mut() {
            let to_copy = core::cmp::min(slice.len(), entries_data.len() - copied);
            if to_copy == 0 {
                break;
            }
            slice[..to_copy].copy_from_slice(&entries_data[copied..copied + to_copy]);
            copied += to_copy;
        }
        *offset = next_offset;
        copied
    }
    fn write(&self, _buf: UserBuffer) -> usize { 0 }
    fn write_any(&self, buf: &[u8]) -> usize { buf.len() }
    fn as_any(&self) -> &dyn core::any::Any { self }
}

impl File for ProcFile {
    fn readable(&self) -> bool { true }
    fn writable(&self) -> bool { false }
    fn read(&self, mut buf: UserBuffer) -> usize {
        let mut offset = self.offset.lock();
        let content = generate_content(self.path.as_str());
        let remaining = &content[*offset..];
        let mut copied = 0;
        if self.path.contains("group") || self.path.contains("passwd") {
            debug!("[ProcFile::read] path={} offset={} content_len={} buf_len={}", 
                self.path, *offset, content.len(), buf.len());
        }
        for slice in buf.buffers.iter_mut() {
            let to_copy = core::cmp::min(slice.len(), remaining.len() - copied);
            if to_copy == 0 { break; }
            slice[..to_copy].copy_from_slice(&remaining[copied..copied + to_copy]);
            copied += to_copy;
        }
        *offset += copied;
        if self.path.contains("group") || self.path.contains("passwd") {
            debug!("[ProcFile::read] path={} copied={} new_offset={}", self.path, copied, *offset);
        }
        copied
    }
    fn write(&self, _buf: UserBuffer) -> usize { 0 }
    fn write_any(&self, _buf: &[u8]) -> usize { 0 }
    fn as_any(&self) -> &dyn core::any::Any { self }
}

/// 获取 /proc 下的所有条目
fn proc_entries() -> Vec<ProcEntry> {
    vec![
        ProcEntry { name: String::from("."), inode: 1, entry_type: ProcEntryType::Dir },
        ProcEntry { name: String::from(".."), inode: 2, entry_type: ProcEntryType::Dir },
        ProcEntry { name: String::from("meminfo"), inode: 3, entry_type: ProcEntryType::File },
        ProcEntry { name: String::from("mounts"), inode: 4, entry_type: ProcEntryType::File },
        ProcEntry { name: String::from("cpuinfo"), inode: 5, entry_type: ProcEntryType::File },
        ProcEntry { name: String::from("config.gz"), inode: 6, entry_type: ProcEntryType::File },
        ProcEntry { name: String::from("net"), inode: 7, entry_type: ProcEntryType::Dir },
        ProcEntry { name: String::from("uptime"), inode: 8, entry_type: ProcEntryType::File },
        ProcEntry { name: String::from("version"), inode: 9, entry_type: ProcEntryType::File },
        ProcEntry { name: String::from("self"), inode: 10, entry_type: ProcEntryType::Dir },
    ]
}

fn generate_content(path: &str) -> Vec<u8> {
    match path {
        "/proc/config.gz" => return generate_config_gz(),
        "/proc/cpuinfo" => return generate_cpuinfo(),
        "/proc/meminfo" => return generate_meminfo(),
        "/proc/mounts" => return generate_mounts(),
        "/proc/self/mounts" => return generate_mounts(),
        "/proc/net/tcp" => return proc_net_tcp(),
        "/proc/uptime" => return generate_uptime(),
        "/proc/version" => return generate_version(),
        "/etc/protocols" => return generate_protocols(),
        "/etc/passwd" => return generate_passwd(),
        "/etc/group" => return generate_group(),
        "/proc/self/maps" => return generate_self_maps(),
        "/proc/self/stat" => {}, // 交给下面的通用逻辑处理（通过 parts 匹配）
        "/proc/self/status" => return generate_self_status(),
        "/proc/sys/kernel/tainted" => return vec![b'0', b'\n'],
        "/proc/sys/kernel/pid_max" => return generate_sys_kernel_pid_max(),
        _ => {},
    }
    let parts: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    if parts.len() == 3 && parts[0] == "proc" && parts[2] == "stat" {
        let pid_opt = if parts[1] == "self" {
            Some(current_process().getpid() as usize)
        } else {
            parts[1].parse::<usize>().ok()
        };
        if let Some(pid) = pid_opt {
            let process = match PID2PCB.lock().get(&pid) {
                Some(p) => p.clone(),
                None => return vec![], // PID 不存在，返回空
            };
            let inner = process.inner_exclusive_access();
            let comm = inner.name.clone();
            // 遍历所有任务，获取进程状态
            let task_state = if inner.is_zombie {
                b'Z'
            }
            else {
                inner.tasks.iter().fold('S' as u8, |state, task| {
                    let Some(task) = task.as_ref() else {
                        return state;
                    };
                    let task_inner = task.inner_exclusive_access();
                    match task_inner.task_status {
                        crate::task::TaskStatus::Running => b'R',
                        crate::task::TaskStatus::Ready => b'S',
                        crate::task::TaskStatus::Blocked => b'T',
                        crate::task::TaskStatus::Blocking => b'B',
                    }
                })
            };
            let ppid = if let Some(parent) = inner.parent.as_ref().and_then(|p| p.upgrade()) {
                parent.getpid() as isize
            } else {
                0
            };
            let pgid = pid;
            let utime = inner.utime;
            let stime = inner.stime;
            let cutime = inner.cutime;
            let cstime = inner.cstime;
            let priority = inner.tasks.iter().fold(0, |current_priority: usize, task| {
                let Some(task) = task.as_ref() else {
                    return current_priority;
                };
                let task_inner = task.inner_exclusive_access();
                match task_inner.task_status {
                    crate::task::TaskStatus::Running => task_inner.priority,
                    _ => current_priority,
                }
            });
            let num_threads = inner.tasks.len();
            let mut content = String::new();
            content.push_str(&format!(
                "{} ({}) {} {} {} 0 0 0 0 0 0 0 0 {} {} {} {} {} 0 {} 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0\n",
                pid, comm, task_state, ppid, pgid, utime, stime, cutime, cstime, priority, num_threads
            ));
            return content.into_bytes();
        }
    }
    if parts.len() == 3 && parts[0] == "proc" && parts[2] == "cmdline" {
        let pid_opt = if parts[1] == "self" {
            Some(current_process().getpid() as usize)
        } else {
            parts[1].parse::<usize>().ok()
        };
        if let Some(pid) = pid_opt {
            let process = match PID2PCB.lock().get(&pid) {
                Some(p) => p.clone(),
                None => return Vec::new(),
            };
            let inner = process.inner_exclusive_access();
            return inner.cmdline.clone().into_bytes();
        }
    }
    Vec::new()
}

/// 生成 /etc/group 内容
fn generate_group() -> Vec<u8> {
    let mut content = String::new();
    content.push_str("root:x:0:\n");
    content.push_str("bin:x:1:\n");
    content.push_str("nobody:x:65534:\n");
    let bytes = content.into_bytes();
    debug!("[proc] generate_group: len={} content={:?}", bytes.len(), core::str::from_utf8(&bytes));
    bytes
}

/// 生成 /etc/passwd 内容
fn generate_passwd() -> Vec<u8> {
    let mut content = String::new();
    content.push_str("root:x:0:0:root:/root:/bin/sh\n");
    //为了防止某处死循环加了个用户
    content.push_str("bin:x:1:1:bin:/bin:/usr/sbin/nologin\n");
    content.push_str("nobody:x:65534:65534:nobody:/nonexistent:/bin/false\n");
    content.into_bytes()
}

/// 生成 /etc/protocols 内容
fn generate_protocols() -> Vec<u8> {
    let mut content = String::new();
    content.push_str("# /etc/protocols - auto-generated by kernel\n");
    content.push_str("ip\t0\tIP\n");
    content.push_str("icmp\t1\tICMP\n");
    content.push_str("igmp\t2\tIGMP\n");
    content.push_str("ggp\t3\tGGP\n");
    content.push_str("ipencap\t4\tIP-ENCAP\n");
    content.push_str("st\t5\tST\n");
    content.push_str("tcp\t6\tTCP\n");
    content.push_str("egp\t8\tEGP\n");
    content.push_str("igp\t9\tIGP\n");
    content.push_str("pup\t12\tPUP\n");
    content.push_str("udp\t17\tUDP\n");
    content.push_str("hmp\t20\tHMP\n");
    content.push_str("xns-idp\t22\tXNS-IDP\n");
    content.push_str("rdp\t27\tRDP\n");
    content.push_str("iso-tp4\t29\tISO-TP4\n");
    content.push_str("dccp\t33\tDCCP\n");
    content.push_str("xtp\t36\tXTP\n");
    content.push_str("ddp\t37\tDDP\n");
    content.push_str("idpr-cmtp\t38\tIDPR-CMTP\n");
    content.push_str("ipv6\t41\tIPv6\n");
    content.push_str("ipv6-route\t43\tIPv6-Route\n");
    content.push_str("ipv6-frag\t44\tIPv6-Frag\n");
    content.push_str("idrp\t45\tIDRP\n");
    content.push_str("rsvp\t46\tRSVP\n");
    content.push_str("gre\t47\tGRE\n");
    content.push_str("esp\t50\tESP\n");
    content.push_str("ah\t51\tAH\n");
    content.push_str("skip\t57\tSKIP\n");
    content.push_str("ipv6-icmp\t58\tIPv6-ICMP\n");
    content.push_str("ipv6-nonxt\t59\tIPv6-NoNxt\n");
    content.push_str("ipv6-opts\t60\tIPv6-Opts\n");
    content.push_str("rspf\t73\tRSPF\n");
    content.push_str("vmtp\t81\tVMTP\n");
    content.push_str("eigrp\t88\tEIGRP\n");
    content.push_str("ospf\t89\tOSPFIGP\n");
    content.push_str("ax.25\t93\tAX.25\n");
    content.push_str("ipip\t94\tIPIP\n");
    content.push_str("etherip\t97\tETHERIP\n");
    content.push_str("encap\t98\tENCAP\n");
    content.push_str("pim\t103\tPIM\n");
    content.push_str("ipcomp\t108\tIPCOMP\n");
    content.push_str("vrrp\t112\tVRRP\n");
    content.push_str("l2tp\t115\tL2TP\n");
    content.push_str("isis\t124\tISIS\n");
    content.push_str("sctp\t132\tSCTP\n");
    content.push_str("fc\t133\tFC\n");
    content.push_str("mobility-header\t135\tMobility-Header\n");
    content.push_str("udplite\t136\tUDPLite\n");
    content.push_str("mpls-in-ip\t137\tMPLS-in-IP\n");
    content.push_str("manet\t138\tMANET\n");
    content.push_str("hip\t139\tHIP\n");
    content.push_str("shim6\t140\tShim6\n");
    content.push_str("wesp\t141\tWESP\n");
    content.push_str("rohc\t142\tROHC\n");
    content.push_str("hopopt\t0\tHOPOPT\n");
    content.into_bytes()
}

/// 生成 /proc/self/maps 内容
fn generate_self_maps() -> Vec<u8> {
    let process = current_process();
    let inner = process.inner_exclusive_access();
    let mut content = String::new();
    for area in &inner.memory_set.areas {
        let start: usize = area.vpn_range.get_start().into();
        let end: usize = area.vpn_range.get_end().into();
        let start_va = start << 12;
        let end_va = end << 12;
        let perm = area.map_perm;
        let mut perm_str = String::new();
        perm_str.push(if perm.contains(crate::mm::MapPermission::R) { 'r' } else { '-' });
        perm_str.push(if perm.contains(crate::mm::MapPermission::W) { 'w' } else { '-' });
        perm_str.push(if perm.contains(crate::mm::MapPermission::X) { 'x' } else { '-' });
        perm_str.push('p');
        content.push_str(&format!("{:016x}-{:016x} {} 00000000 00:00 0\n", start_va, end_va, perm_str));
    }
    drop(inner);
    content.into_bytes()
}

/// 生成 /proc/meminfo 内容
fn generate_meminfo() -> Vec<u8> {
    let stats = frame_stats();
    let page_size_kb = 4;
    let total_kb = stats.total_pages * page_size_kb;
    let free_kb = stats.free_pages * page_size_kb;
    let used_kb = total_kb - free_kb;
    let mut content = String::new();
    content.push_str(&format!("MemTotal:      {:8} kB\n", total_kb));
    content.push_str(&format!("MemFree:       {:8} kB\n", free_kb));
    content.push_str(&format!("MemAvailable:  {:8} kB\n", free_kb));
    content.push_str(&format!("Buffers:       {:8} kB\n", 0u32));
    content.push_str(&format!("Cached:        {:8} kB\n", 0u32));
    content.push_str(&format!("SwapCached:    {:8} kB\n", 0u32));
    content.push_str(&format!("Active:        {:8} kB\n", used_kb / 2));
    content.push_str(&format!("Inactive:      {:8} kB\n", used_kb / 2));
    content.push_str(&format!("SwapTotal:     {:8} kB\n", 0u32));
    content.push_str(&format!("SwapFree:      {:8} kB\n", 0u32));
    content.push_str(&format!("Dirty:         {:8} kB\n", 0u32));
    content.push_str(&format!("Writeback:     {:8} kB\n", 0u32));
    content.push_str(&format!("Mapped:        {:8} kB\n", used_kb / 4));
    content.push_str(&format!("Slab:          {:8} kB\n", 0u32));
    content.into_bytes()
}

/// 生成 /proc/mounts 内容（从全局挂载表动态读取）
fn generate_mounts() -> Vec<u8> {
    let mut content = String::new();
    let table = super::MOUNT_TABLE.lock();
    for mp in table.iter() {
        let opts = if mp.flags & 1 != 0 { "ro,relatime" } else { "rw,relatime" };
        content.push_str(&alloc::format!("{} {} {} {} 0 0\n", mp.source, mp.target, mp.fstype, opts));
    }
    content.into_bytes()
}

/// 生成 /proc/cpuinfo 内容（多核）
fn generate_cpuinfo() -> Vec<u8> {
    let mut content = String::new();
    #[cfg(target_arch = "loongarch64")]
    let cpu_count = 12;
    #[cfg(target_arch = "riscv64")]
    let cpu_count = 8;
    for i in 0..cpu_count {
        content.push_str(&format!("processor\t: {}\n", i));
        content.push_str(&format!("hart\t\t: {}\n", i));
        #[cfg(target_arch = "riscv64")]
        {
            content.push_str("isa\t\t: rv64imafdc\n");
            content.push_str("mmu\t\t: sv39\n");
            content.push_str("uarch\t\t: sifive,u74-mc\n");
        }
        #[cfg(target_arch = "loongarch64")]
        {
            content.push_str("isa\t\t: loongarch64\n");
            content.push_str("mmu\t\t: la64\n");
            content.push_str("uarch\t\t: la464\n");
        }
        if i < cpu_count - 1 {
            content.push('\n');
        }
    }
    content.into_bytes()
}

/// 生成 /proc/config.gz 内容（gzip 压缩的内核配置）
fn generate_config_gz() -> Vec<u8> {
    vec![
        0x1f, 0x8b, 0x08, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x03,
        0x7d, 0x90, 0x41, 0x0e, 0x83, 0x30, 0x0c, 0x04, 0xef, 0xfc,
        0xa9, 0x87, 0x60, 0x6c, 0xb0, 0x1a, 0x92, 0x28, 0x4e, 0x22,
        0x38, 0xf9, 0x1d, 0xfd, 0x7d, 0x41, 0x55, 0x15, 0x43, 0xa5,
        0x1e, 0x3d, 0xde, 0x5d, 0xad, 0x0d, 0x31, 0x10, 0xcf, 0x3a,
        0xca, 0xa4, 0x29, 0x47, 0x40, 0x11, 0x75, 0x00, 0xe5, 0xf1,
        0x1a, 0xe0, 0xb3, 0xe1, 0x10, 0x0b, 0xd3, 0xde, 0x81, 0xf0,
        0x1c, 0x9c, 0xa7, 0xa9, 0x93, 0xc2, 0x2b, 0x66, 0x0b, 0xb0,
        0x61, 0x28, 0x17, 0x90, 0xa2, 0xf7, 0x7d, 0x24, 0x77, 0x0f,
        0xad, 0x72, 0x24, 0xb8, 0xea, 0x2f, 0xae, 0x31, 0xd1, 0x65,
        0x50, 0xd9, 0x05, 0x9c, 0x0d, 0x3a, 0x2b, 0x2b, 0x49, 0x07,
        0x13, 0x36, 0x06, 0x54, 0x62, 0x8f, 0x37, 0xd5, 0xe9, 0x2d,
        0xc6, 0x7a, 0xcc, 0x8d, 0x13, 0x58, 0x15, 0x87, 0xf2, 0x34,
        0x9d, 0xb7, 0x84, 0xd9, 0x3c, 0x82, 0x6a, 0xc1, 0xed, 0xcf,
        0xd1, 0x8e, 0xa3, 0xf9, 0x5a, 0xd4, 0x7a, 0xe4, 0xcd, 0x66,
        0x3d, 0x35, 0x16, 0xfc, 0x9e, 0x60, 0x2a, 0x2f, 0xae, 0xa1,
        0xba, 0x0c, 0x8b, 0x0a, 0x02, 0xc4, 0x35, 0x9d, 0xed, 0x0b,
        0x66, 0x53, 0xf5, 0xc3, 0x7f, 0x40, 0x17, 0x0e, 0x6f, 0x1c,
        0x94, 0x3d, 0x77, 0xc7, 0x01, 0x00, 0x00,
    ]
}

/// 生成 /proc/self/status 内容
fn generate_self_status() -> Vec<u8> {
    let pid = current_process().getpid();
    let mut content = String::new();
    content.push_str(&format!("Name:\tcyclictest\n"));
    content.push_str(&format!("State:\tR (running)\n"));
    content.push_str(&format!("Pid:\t{}\n", pid));
    content.push_str(&format!("Uid:\t0 0 0 0\n"));
    content.push_str(&format!("Gid:\t0 0 0 0\n"));
    content.into_bytes()
}

/// 生成 /proc/sys/kernel/pid_max 内容
fn generate_sys_kernel_pid_max() -> Vec<u8> {
    let mut content = String::new();
    content.push_str(&format!("99999\n"));
    content.into_bytes()
}

/// 将一组虚拟目录条目按 linux_dirent64 格式序列化
fn serialize_dirents(entries: &[ProcEntry], offset: usize, size: usize) -> (Vec<u8>, usize) {
    let mut buffer = Vec::new();
    let mut last_offset = 0usize;
    for entry in entries {
        let head_size = 19;
        let reclen = ((head_size + entry.name.len() + 1 + 7) & !7) as u16;
        let next_offset = last_offset + reclen as usize;
        if last_offset < offset {
            last_offset = next_offset;
            continue;
        }
        if buffer.len() + (reclen as usize) > size {
            break;
        }
        let d_type = match entry.entry_type {
            ProcEntryType::Dir => 4u8,
            ProcEntryType::File => 8u8,
            ProcEntryType::Link => 10u8,
        };
        buffer.extend_from_slice(&entry.inode.to_ne_bytes());
        buffer.extend_from_slice(&(next_offset as u64).to_ne_bytes());
        buffer.extend_from_slice(&reclen.to_ne_bytes());
        buffer.push(d_type);
        buffer.extend_from_slice(entry.name.as_bytes());
        buffer.push(0);
        let padding = reclen as usize - (head_size + entry.name.len() + 1);
        buffer.extend_from_slice(&vec![0u8; padding]);
        last_offset = next_offset;
    }
    (buffer, last_offset)
}

/// 生成 /proc 目录的 getdents 数据
pub fn get_proc_dirent(offset: usize, size: usize) -> (Vec<u8>, usize) {
    let mut entries = proc_entries();
    let pids: Vec<usize> = {
        let all_pids = get_pid_list();
        let map = PID2PCB.lock();
        all_pids
            .into_iter()
            .filter(|pid| map.contains_key(pid))
            .collect()
    };
    for (index, pid) in pids.iter().enumerate() {
        let pid_str = format!("{}", pid);
        entries.push(ProcEntry { name: pid_str, inode: (PROC_ENTRIES_NUM + index + 1) as u64, entry_type: ProcEntryType::Dir });
    }
    serialize_dirents(&entries, offset, size)
}

/// 生成 /proc/(num) 目录的 getdents 数据
pub fn get_proc_num_dirent(offset: usize, size: usize, num: usize) -> (Vec<u8>, usize) {
    let entries = vec![
        ProcEntry { name: String::from("stat"), inode: (PROC_ENTRIES_NUM + get_pid_list().len() + num) as u64, entry_type: ProcEntryType::File },
        ProcEntry { name: String::from("cmdline"), inode: (PROC_ENTRIES_NUM + get_pid_list().len() * 2 + num) as u64, entry_type: ProcEntryType::File },
        ProcEntry { name: String::from("exe"), inode: (PROC_ENTRIES_NUM + get_pid_list().len() * 3 + num) as u64, entry_type: ProcEntryType::Link },
    ];
    serialize_dirents(&entries, offset, size)
}

/// 尝试打开 /proc 路径。如果不是 /proc 路径则返回 None。
pub fn open_proc(path: &str) -> Result<Arc<dyn File + Send + Sync>, isize> {
    if !path.starts_with("/proc") {
        return Err(-ENOENT);
    }
    let normalized = if path.len() > 1 && path.ends_with('/') {
        &path[..path.len() - 1]
    } else {
        path
    };
    match normalized {
        "/proc" => return Ok(super::arc_file(ProcDir { path: String::from("/proc"), offset: SpinLock::new(0) })),
        "/proc/meminfo" => return Ok(super::arc_file(ProcFile::new(String::from("/proc/meminfo")))),
        "/proc/mounts" => return Ok(super::arc_file(ProcFile::new(String::from("/proc/mounts")))),
        "/proc/self/mounts" => return Ok(super::arc_file(ProcFile::new(String::from("/proc/self/mounts")))),
        "/proc/cpuinfo" => return Ok(super::arc_file(ProcFile::new(String::from("/proc/cpuinfo")))),
        "/proc/config.gz" => return Ok(super::arc_file(ProcFile::new(String::from("/proc/config.gz")))),
        "/proc/self/maps" => return Ok(super::arc_file(ProcFile::new(String::from("/proc/self/maps")))),
        "/proc/self/stat" => return Ok(super::arc_file(ProcFile::new(String::from("/proc/self/stat")))),
        "/proc/self/status" => return Ok(super::arc_file(ProcFile::new(String::from("/proc/self/status")))),
        "/proc/sys/kernel/tainted" => return Ok(super::arc_file(ProcFile::new(String::from("/proc/sys/kernel/tainted")))),
        "/proc/sys/kernel/pid_max" => return Ok(super::arc_file(ProcFile::new(String::from("/proc/sys/kernel/pid_max")))),
        "/proc/net" => return Ok(super::arc_file(ProcDir { path: String::from("/proc/net"), offset: SpinLock::new(0) })),
        "/proc/net/tcp" => return Ok(super::arc_file(ProcFile::new(String::from("/proc/net/tcp")))),
        "/proc/uptime" => return Ok(super::arc_file(ProcFile::new(String::from("/proc/uptime")))),
        "/proc/version" => return Ok(super::arc_file(ProcFile::new(String::from("/proc/version")))),

        _ => {
            debug!("[proc] unknown path: {}", path);
        }
    }
    let parts: Vec<&str> = normalized.split('/').filter(|s| !s.is_empty()).collect();
    if parts.len() == 2 && parts[0] == "proc" && parts[1].chars().all(|c| c.is_ascii_digit()) {
        return Ok(super::arc_file(ProcDir { path: normalized.to_string(), offset: SpinLock::new(0) }));
    }
    if parts.len() == 3 && parts[0] == "proc" && (parts[2] == "stat" || parts[2] == "cmdline") {
        if parts[1] == "self" || parts[1].chars().all(|c| c.is_ascii_digit()) {
            return Ok(super::arc_file(ProcFile::new(String::from(normalized))));
        }
    }
    Err(-ENOENT)
}

/// 生成 /proc/net 目录的 getdents 数据
pub fn get_proc_net_dirent(offset: usize, size: usize) -> (Vec<u8>, usize) {
    let entries = vec![
        ProcEntry { name: String::from("."), inode: 1001, entry_type: ProcEntryType::Dir },
        ProcEntry { name: String::from(".."), inode: 1002, entry_type: ProcEntryType::Dir },
        ProcEntry { name: String::from("tcp"), inode: 1003, entry_type: ProcEntryType::File },
    ];
    serialize_dirents(&entries, offset, size)
}

/// 生成任意 FakeDir（如 `/`, `/dev`, `/etc`, `/proc`, `/proc/<pid>`）的 getdents 数据
pub fn get_fake_dir_dirent(path: &str, offset: usize, size: usize) -> (Vec<u8>, usize) {
    let normalized = if path.len() > 1 && path.ends_with('/') {
        &path[..path.len() - 1]
    } else {
        path
    };
    if normalized == "/proc" {
        return get_proc_dirent(offset, size);
    }
    if normalized == "/proc/net" {
        return get_proc_net_dirent(offset, size);
    }
    if let Some(pid) = normalized.strip_prefix("/proc/").and_then(|s| s.parse::<usize>().ok()) {
        return get_proc_num_dirent(offset, size, pid);
    }
    let static_items: &[(&str, ProcEntryType)] = match normalized {
        "/" => &[
            (".", ProcEntryType::Dir),
            ("..", ProcEntryType::Dir),
            ("proc", ProcEntryType::Dir),
            ("dev", ProcEntryType::Dir),
            ("etc", ProcEntryType::Dir),
        ],
        "/dev" => &[
            (".", ProcEntryType::Dir),
            ("..", ProcEntryType::Dir),
            ("null", ProcEntryType::File),
            ("zero", ProcEntryType::File),
            ("urandom", ProcEntryType::File),
            ("ttyS0", ProcEntryType::File),
            ("netctl", ProcEntryType::File),
            ("shm", ProcEntryType::Dir),
        ],
        "/dev/shm" => &[
            (".", ProcEntryType::Dir),
            ("..", ProcEntryType::Dir),
        ],
        "/etc" => &[
            (".", ProcEntryType::Dir),
            ("..", ProcEntryType::Dir),
            ("passwd", ProcEntryType::File),
            ("group", ProcEntryType::File),
            ("protocols", ProcEntryType::File),
        ],
        "/proc/self" => &[
            (".", ProcEntryType::Dir),
            ("..", ProcEntryType::Dir),
            ("maps", ProcEntryType::File),
            ("stat", ProcEntryType::File),
            ("status", ProcEntryType::File),
            ("mounts", ProcEntryType::File),
            ("exe", ProcEntryType::Link),
        ],
        "/proc/sys" => &[
            (".", ProcEntryType::Dir),
            ("..", ProcEntryType::Dir),
            ("kernel", ProcEntryType::Dir),
        ],
        "/proc/sys/kernel" => &[
            (".", ProcEntryType::Dir),
            ("..", ProcEntryType::Dir),
            ("tainted", ProcEntryType::File),
            ("pid_max", ProcEntryType::File),
        ],
        _ => return (Vec::new(), offset),
    };
    let entries: Vec<ProcEntry> = static_items
        .iter()
        .enumerate()
        .map(|(idx, (name, kind))| ProcEntry {
            name: String::from(*name),
            inode: (2000 + idx) as u64,
            entry_type: kind.clone(),
        })
        .collect();
    serialize_dirents(&entries, offset, size)
}

/// 生成 /proc/uptime 内容（秒.百分秒 格式）
fn generate_uptime() -> Vec<u8> {
    let total_us = crate::timer::get_time_us();
    let total_sec = total_us / 1_000_000;
    let total_frac = (total_us % 1_000_000) / 10_000;
    let idle_us = crate::timer::get_idle_us();
    let idle_sec = idle_us / 1_000_000;
    let idle_frac = (idle_us % 1_000_000) / 10_000;
    format!("{}.{:02} {}.{:02}\n", total_sec, total_frac, idle_sec, idle_frac).into_bytes()
}

/// 生成 /proc/version 内容
fn generate_version() -> Vec<u8> {
    let uts = crate::task::GLOBAL_UTS.lock();
    let sysname = core::str::from_utf8(&uts.sysname).unwrap_or("Linux").trim_matches('\0');
    let release = core::str::from_utf8(&uts.release).unwrap_or("5.10.0").trim_matches('\0');
    let version = core::str::from_utf8(&uts.version).unwrap_or("#1 SMP").trim_matches('\0');
    let machine = core::str::from_utf8(&uts.machine).unwrap_or("riscv64").trim_matches('\0');
    format!("{} version {} ({}) {} {}\n", sysname, version, release, machine, "#1 SMP")
        .into_bytes()
}

/// 解析 /proc/<pid>/exe 路径，返回实际可执行文件路径
pub fn resolve_proc_exe(path: &str) -> Option<String> {
    let parts: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    if parts.len() == 3 && parts[0] == "proc" && parts[2] == "exe" {
        let exe = if parts[1] == "self" {
            current_process().inner_exclusive_access().exe_path.clone()
        } else if let Ok(pid) = parts[1].parse::<usize>() {
            PID2PCB.lock().get(&pid)
                .map(|p| p.inner_exclusive_access().exe_path.clone())
                .unwrap_or_default()
        } else {
            return None;
        };
        if !exe.is_empty() && exe != "/" {
            Some(exe)
        } else {
            None
        }
    } else {
        None
    }
}

/// 检查路径是否是 /proc 目录
pub fn is_proc_dir(path: &str) -> bool {
    path == "/proc" || path == "/proc/" || path == "/proc/net" || path == "/proc/net/"
}
