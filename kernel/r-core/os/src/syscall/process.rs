//! process 相关系统调用

#![allow(unused_mut)]
use crate::config::clock_freq;
use crate::fs::{DummyFile, File, OSFile, OpenFlags, Pipe, PollFd, TimerFd, dcache, open_file, resolve_user_path};
use crate::mm::{PageTable, PhysAddr, UserBuffer, VirtAddr, translated_ref, translated_refmut};
use crate::syscall::{analyse_path, errno::*, fdset_check_local, fdset_write_back};
use crate::task::{
    ACCT_FILE,  CloneArgs, Cred, InterpMemCache, ProcessControlBlock, RLimit, RUsage, SchedParam,
    TaskStatus,
    CAP_SETPCAP, CAP_SYS_BOOT, CAP_SYS_CHROOT, CAP_SYS_PACCT, SECBIT_KEEP_CAPS, R_OK, W_OK, X_OK, 
    SECBIT_KEEP_CAPS_LOCKED, SECBIT_NO_SETUID_FIXUP, SECBIT_NO_SETUID_FIXUP_LOCKED,
    SECBIT_NOROOT, SECBIT_NOROOT_LOCKED,
    add_task, block_current_and_run_next_if_blocking, current_process, current_task,
    current_task_has_interrupting_signal, current_user_token, exit_current_and_run_next,
    exit_group_current_and_run_next, pgid2processes, pid2process,
    resolve_elf_cache, resolve_interp_cache, suspend_current_and_run_next, tid2task,
    uid2processes, wakeup_task,
};
use crate::timer::{
    FUTEX_QUEUE, FutexKey, FutexWaiter, TimeSpec, TimeVal, add_timer, get_real_time_us, get_time,
    get_time_us, remove_timer,
};
use crate::alloc::string::ToString;
use alloc::{format, string::String, vec::Vec, vec, sync::Arc};
use lwext4_rust::file::InodeTypes;

/// exit syscall
///
/// exit the current task and run the next task in task list
pub fn sys_exit(exit_code: i32) -> ! {
    info!("sys_exit: Process {} exit with code {}", current_process().getpid(), exit_code);
    exit_current_and_run_next(exit_code);
    panic!("Unreachable in sys_exit!");
}
/// exit group syscall
pub fn sys_exit_group(exit_code: i32) -> ! {
    info!("sys_exit_group: Process {} exit group with code {}", current_process().getpid(), exit_code);
    exit_group_current_and_run_next(exit_code);
    panic!("Unreachable in sys_exit_group!");
}
/// yield syscall
pub fn sys_yield() -> isize {
    // trace!("sys_yield: Process {} yield", current_process().getpid());
    suspend_current_and_run_next();
    0
}
/// getpid syscall — 返回 tgid（线程组 ID），同进程所有线程共享
pub fn sys_getpid() -> isize {
    let process = current_process();
    let inner = process.inner_exclusive_access();
    let tgid = inner.tgid as isize;
    info!("sys_getpid: process {} tgid={}", process.getpid(), tgid);
    tgid
}
/// getppid syscall — 返回父进程的 tgid
pub fn sys_getppid() -> isize {
    info!("sys_getppid: Process {} get ppid", current_process().getpid());
    let process = current_process();
    let inner = process.inner_exclusive_access();
    if let Some(parent) = inner.parent.as_ref().and_then(|p| p.upgrade()) {
        parent.inner_exclusive_access().tgid as isize
    } else {
        0
    }
}
/// fork child process syscall
pub fn sys_clone(flags: usize, stack: usize, parent_tid: usize, tls: usize, child_tid: usize) -> isize {
    // 神秘的交换仪式：LoongArch 内核 ABI 中 child_tid 和 tls 位置与 musl 的寄存器约定相反
    info!("sys_clone: Process {} clone a child process with flags {:#x} stack {} parent_tid {} tls {} child_tid {}", current_process().getpid(), flags, stack, parent_tid, tls, child_tid);
    let cur_process = current_process();
    const CLONE_THREAD: usize = 0x00010000;
    if flags & CLONE_THREAD != 0 {
        // 创建线程
        return cur_process.clone_thread(flags, stack, parent_tid, tls, child_tid)
    }
    let (new_process, new_task) = cur_process.fork(stack, flags);
    // fork 后子进程标记：exec 前所有 FUTEX_WAIT 直接返回 -EAGAIN，
    // 防止多线程 fork 后子进程在 libc 清理代码中死锁。
    new_process.inner_exclusive_access().forked_child = true;
    let new_pid = new_process.getpid();
    // modify trap context of new_task, because it returns immediately after switching
    let trap_cx = new_task.inner_exclusive_access().get_trap_cx();
    // we do not have to move to next instruction since we have done it before
    // for child process, fork returns 0
    #[cfg(target_arch = "riscv64")]
    {
        trap_cx.x[10] = 0;
    }
    #[cfg(target_arch = "loongarch64")]
    {
        trap_cx.x[4] = 0;
    }
    const CLONE_PARENT_SETTID: usize = 0x00100000;
    const CLONE_CHILD_SETTID: usize = 0x01000000;
    const CLONE_CHILD_CLEARTID: usize = 0x00200000;
    if flags & CLONE_PARENT_SETTID != 0 && parent_tid != 0 {
        let token = current_user_token();
        if cur_process
            .inner_exclusive_access()
            .memory_set
            .translated_byte_buffer(parent_tid as *const u8, core::mem::size_of::<i32>(), 1)
            .is_empty()
        {
            return -EFAULT;
        }
        *translated_refmut(token, parent_tid as *mut i32) = new_pid as i32;
    }
    if flags & CLONE_CHILD_SETTID != 0 && child_tid != 0 {
        let child_token = new_process.inner_exclusive_access().memory_set.token();
        if new_process
            .inner_exclusive_access()
            .memory_set
            .translated_byte_buffer(child_tid as *const u8, core::mem::size_of::<i32>(), 1)
            .is_empty()
        {
            return -EFAULT;
        }
        *translated_refmut(child_token, child_tid as *mut i32) = new_pid as i32;
    }
    if flags & CLONE_CHILD_CLEARTID != 0 && child_tid != 0 {
        new_task.inner_exclusive_access().tid_clear_address = Some(child_tid);
    }
    add_task(new_task);
    debug!("[sys_clone] parent={} new_pid={}", cur_process.getpid(), new_pid);
    new_pid as isize
}

/// clone3 syscall (435) — modern clone with struct-based arguments
///
/// glibc >= 2.34 uses clone3 internally. This minimal implementation reads
/// the clone_args struct from userspace and delegates to the existing sys_clone.
pub fn sys_clone3(args_ptr: *const u8, size: usize) -> isize {
    trace!("sys_clone3: Process {} clone3 with size {}", current_process().getpid(), size);
    let struct_size = core::mem::size_of::<CloneArgs>();
    let read_size = size.min(struct_size);
    let mut kernel_buf = [0u8; core::mem::size_of::<CloneArgs>()];
    let process = current_process();
    let mut inner = process.inner_exclusive_access();
    let bufs = inner.memory_set.translated_byte_buffer(args_ptr, read_size, 0);
    drop(inner);
    if bufs.is_empty() {
        return -EFAULT;
    }
    let mut offset = 0;
    for sub_buf in bufs {
        let copy_len = sub_buf.len().min(read_size - offset);
        if copy_len == 0 { break; }
        kernel_buf[offset..offset + copy_len].copy_from_slice(&sub_buf[..copy_len]);
        offset += copy_len;
    }
    let args: CloneArgs = unsafe { 
        core::ptr::read_unaligned(kernel_buf.as_ptr() as *const CloneArgs) 
    };
    let child_stack = match args.stack.checked_add(args.stack_size) {
        Some(sp) => sp as usize,
        None => return -EINVAL,
    };
    let flags = ((args.flags & !0xFF) | (args.exit_signal & 0xFF)) as usize;
    let ret = sys_clone(
        flags,
        child_stack,
        args.parent_tid as usize,
        args.tls as usize,
        args.child_tid as usize,
    );
    // info!("[syscall clone] id=220 a0=0x{:x} a1=0x{:x} a2=0x{:x} a3=0x{:x} a4=0x{:x} a5=0x{:x} ret=0x{:x}",
    //       flags, child_stack, args.parent_tid as usize, args.tls as usize, args.child_tid as usize, 0, ret);
    ret
}

/// Find the first valid busybox binary on the mounted filesystem.
fn find_busybox_binary(prefer_glibc: bool) -> Option<(Arc<OSFile>, &'static str)> {
    let candidates: [&str; 3] = if prefer_glibc {
        ["/glibc/busybox", "/musl/busybox", "/busybox"]
    } else {
        ["/busybox", "/musl/busybox", "/glibc/busybox"]
    };
    for &bb_path in &candidates {
        if let Ok(dcache::LookupResult::Found(dentry)) =
            resolve_user_path(bb_path, -100, dcache::LookupFlags::empty())
        {
            if let Ok(f) = open_file(dentry, OpenFlags::RDONLY.bits()) {
                return Some((f, bb_path));
            }
        }
    }
    None
}

/// Under `board-nexys`, map missing `/bin/*`, `/usr/bin/*`, `/sbin/*`, `/sh`, `/bash` paths to `/busybox`.
#[cfg(feature = "board-nexys")]
fn nexys_busybox_applet_for(path: &str) -> Option<&'static str> {
    if matches!(path, "/sh" | "/bash" | "/bin/sh" | "/bin/bash" | "/usr/bin/sh" | "/usr/bin/bash") {
        return Some("sh");
    }
    if path == "/busybox"
        || path.starts_with("/bin/")
        || path.starts_with("/usr/bin/")
        || path.starts_with("/sbin/")
        || path.starts_with("/usr/sbin/")
    {
        return Some("");
    }
    None
}

#[cfg(feature = "board-nexys")]
fn resolve_missing_exec_fallback(path: &mut String, args_vec: &mut Vec<String>) -> Option<Arc<OSFile>> {
    let forced_applet = nexys_busybox_applet_for(path)?;
    let (bb_file, bb_path) = find_busybox_binary(false)?;
    let basename = path.rsplit('/').next().unwrap_or("");
    let applet = if !forced_applet.is_empty() {
        forced_applet
    } else if basename == "bash" {
        "sh"
    } else {
        basename
    };
    if !applet.is_empty() && applet != "busybox" {
        if args_vec.is_empty() {
            args_vec.push(applet.to_string());
        } else if args_vec[0].ends_with("bash") || args_vec[0].contains('/') {
            args_vec[0] = applet.to_string();
        }
    } else if args_vec.is_empty() {
        args_vec.push(String::from("busybox"));
    }
    *path = bb_path.to_string();
    Some(bb_file)
}

#[cfg(not(feature = "board-nexys"))]
fn resolve_missing_exec_fallback(_path: &mut String, _args_vec: &mut Vec<String>) -> Option<Arc<OSFile>> {
    None
}

/// exec syscall
pub fn sys_exec(path: *const u8, mut args: *const usize, mut envp: *const usize) -> isize {
    current_process().inner_exclusive_access().forked_child = false;
    let exec_pid = current_process().getpid();
    trace!("sys_exec: Process {} exec a new program", exec_pid);
    let token = current_user_token();
    let mut path = match current_process().inner_exclusive_access().memory_set.translated_str(path) {
        Ok(s) => s,
        Err(e) => return e,
    };
    let exec_path = path.clone();
    // cwd 已是 dentry：拼成字符串再走 analyse_path，供后续 busybox 启发式使用
    {
        let process = current_process();
        let inner = process.inner_exclusive_access();
        let cwd_str = dcache::get_dentry_full_path(&inner.cwd, &inner.root);
        path = analyse_path(path, cwd_str);
    }
    let mut args_vec: Vec<String> = Vec::new();
    if !args.is_null() {
        loop {
            {
                let process = current_process();
                let mut inner = process.inner_exclusive_access();
                if inner.memory_set.translated_byte_buffer(args as *const u8, core::mem::size_of::<usize>(), 0).is_empty() {
                    return -EFAULT;
                }
            }
            let arg_str_ptr = *translated_ref(token, args);
            if arg_str_ptr == 0 {
                break;
            }
            args_vec.push(match current_process().inner_exclusive_access().memory_set.translated_str(arg_str_ptr as *const u8) {
                Ok(s) => s,
                Err(e) => return e,
            });
            unsafe {
                args = args.add(1);
            }
        }
    }
    let mut env_vec: Vec<String> = Vec::new();
    if !envp.is_null() {
        loop {
            let process = current_process();
            let mut  inner = process.inner_exclusive_access();
            if inner
                .memory_set
                .translated_byte_buffer(envp as *const u8, core::mem::size_of::<usize>(), 0)
                .is_empty()
            {
                return -EFAULT;
            }
            drop(inner);
            let env_str_ptr = *translated_ref(token, envp);
            if env_str_ptr == 0 {
                break;
            }
            let env = match current_process()
                .inner_exclusive_access()
                .memory_set
                .translated_str(env_str_ptr as *const u8)
            {
                Ok(env) => env,
                Err(e) => return e,
            };
            env_vec.push(env);
            if env_vec.len() > 4096 {
                return -E2BIG;
            }
            unsafe {
                envp = envp.add(1);
            }
        }
    }
    for arg in &args_vec {
        info!("sys_exec: Process {} exec with arg {}", current_process().getpid(), arg);
    }
    for env in &env_vec {
        if env.starts_with("RUSTFLAGS=")
            || env.starts_with("RUSTC_LOG=")
            || env.starts_with("PATH=")
        {
            info!("[exec-env] pid={} {}", exec_pid, env);
        }
    }
    // 打开可执行文件；board-nexys 下缺省 /bin/* /bin/bash 等可路由到 /busybox
    let mut app_file = match resolve_user_path(&path, -100, dcache::LookupFlags::empty()) {
        Ok(dcache::LookupResult::Found(dentry)) => match open_file(dentry, OpenFlags::RDONLY.bits()) {
            Ok(f) => f,
            Err(e) => return e,
        },
        Ok(dcache::LookupResult::Notfound(..)) | Err(_) => {
            match resolve_missing_exec_fallback(&mut path, &mut args_vec) {
                Some(f) => f,
                None => return -ENOENT,
            }
        }
    };

    let app_path = dcache::get_dentry_full_path(&app_file.dentry, &dcache::ROOT_DENTRY);
    // 目录 / 符号链接 / 设备等不能 exec；先拦掉，避免对 zeroed 句柄 read_at
    match app_file.inode.get_file_type() {
        Ok(InodeTypes::EXT4_INODE_MODE_FILE) => {}
        Ok(_) => return -EACCES,
        Err(e) => return e,
    }
    let mut head = [0u8; 128];
    let nhead = app_file.inode.read_at(0, &mut UserBuffer::from_kernel(&mut head));
    let (mut all_data, mut exe_mem_cache) = if nhead >= 4 && head[0..4] == [0x7f, b'E', b'L', b'F'] {
        let image = match app_file.read_all() {
            Some(img) => img,
            None => return -ENOMEM,
        };
        let exe_mem_cache = if app_path == "/musl/busybox" || app_path == "/glibc/busybox" || app_path == "/busybox" {
            resolve_elf_cache(Some(&app_path))
        } else {
            None
        };
        (image, exe_mem_cache)
    } else {
        if nhead < 2 || head[0..2] != [b'#', b'!'] {
            return -ENOEXEC;
        }
        let (interp, env_target) = {
            let shebang_end = head[..nhead].iter().position(|&b| b == b'\n').unwrap_or(nhead.min(128));
            let Ok(shebang) = core::str::from_utf8(&head[2..shebang_end]) else {
                return -ENOEXEC;
            };
            let trimmed = shebang.trim();
            let mut parts = trimmed.split_whitespace();
            (
                parts.next().unwrap_or("").to_string(),
                parts.next().unwrap_or("").to_string(),
            )
        };
        let mut handled = false;
        let mut image = None;
        let mut exe_mem_cache = None;
        // 模式 1：#!/usr/bin/env <target>（如 #!/usr/bin/env bash）
        if (interp.ends_with("/env") || interp == "env") && !env_target.is_empty() {
            for dir in &["/usr/bin", "/bin"] {
                let target_path = alloc::format!("{}/{}", dir, env_target);
                if let Ok(dcache::LookupResult::Found(dentry)) = resolve_user_path(&target_path, -100, dcache::LookupFlags::empty()) {
                    if let Ok(f) = open_file(dentry, OpenFlags::RDONLY.bits()) {
                        if let Some(data) = f.read_all() {
                            if data.len() >= 4 && data[0..4] == [0x7f, b'E', b'L', b'F'] {
                                app_file = f;
                                exe_mem_cache = resolve_elf_cache(Some(&target_path));
                                let mut new_args = vec![env_target.clone(), path.clone()];
                                new_args.extend(args_vec.iter().skip(1).cloned());
                                args_vec = new_args;
                                path = target_path;
                                image = Some(data);
                                handled = true;
                                break;
                            }
                        }
                    }
                }
            }
        }
        // 模式 2：#!/bin/sh 或 #!/xxx/busybox 或 env 寻找失败后的降级回退 -> 用 busybox 执行
        if !handled && (interp.contains("sh") || interp.contains("busybox") || env_target.contains("sh") || env_target.contains("busybox")) {
            let Some((bb_file, bb_path)) = find_busybox_binary(path.starts_with("/glibc/")) else {
                return -ENOEXEC;
            };

            let data = match bb_file.read_all() {
                Some(d) => d,
                None => return -ENOMEM,
            };
            if data.len() < 4 || data[0..4] != [0x7f, b'E', b'L', b'F'] {
                return -ENOEXEC;
            }
            app_file = bb_file;
            exe_mem_cache = resolve_elf_cache(Some(bb_path));
            let mut new_args = vec!["sh".to_string(), path.clone()];
            new_args.extend(args_vec.iter().skip(1).cloned());
            args_vec = new_args;
            path = bb_path.to_string();
            image = Some(data);
            handled = true;
        }
        if !handled {
            return -ENOEXEC;
        }
        (image.unwrap(), exe_mem_cache)
    };

    let process = current_process();
    let interp_mem_cache: Option<Arc<InterpMemCache>> = if let Some(interp_path) = process.parse_interp_info(&all_data) {
        let mut candidates = alloc::vec::Vec::new();
        if let Some(last_slash) = path.rfind('/') {
            let dir = &path[..last_slash];
            let name = interp_path.rsplit('/').next().unwrap_or(&interp_path);
            candidates.push(format!("{}/{}", dir, name));
        }
        candidates.push(interp_path.clone());
        if interp_path.contains("ld-linux") {
            let name = interp_path.rsplit('/').next().unwrap_or(&interp_path);
            // 系统 ld 优先（/lib 是 symlink，open_inode 的父目录检查会失败，
            // 所以补上真实路径，防止系统二进制错误 fallback 到 contest glibc）
            candidates.push(format!("/usr/lib/{}", name));
            #[cfg(target_arch = "loongarch64")]
            candidates.push(format!("/usr/lib/loongarch64-linux-gnu/{}", name));
            #[cfg(target_arch = "riscv64")]
            candidates.push(format!("/usr/lib/riscv64-linux-gnu/{}", name));
            // contest glibc 兜底
            candidates.push(format!("/glibc/lib/{}", name));
        }
        if interp_path.contains("ld-musl") {
            candidates.push("/musl/lib/libc.so".to_string());
        }
        match resolve_interp_cache(&candidates) {
            Some((cache, resolved)) => {
                trace!("[exec] using interpreter file: {}", resolved);
                Some(cache)
            }
            None => {
                error!("[exec] interpreter not found: {} or fallback", interp_path);
                return -ENOENT;
            }
        }
    } else {
        None
    };

    // exec 前：DAC 检查 + cred 变换（中间目录 X 已在 resolve_user_path 中检查）
    let file_uid = app_file.inode.get_uid().unwrap_or(0);
    let file_gid = app_file.inode.get_gid().unwrap_or(0);
    let file_mode = app_file.inode.get_file_mode().unwrap_or(0) as u16;
    let file_caps = crate::fs::read_file_caps(path.as_str());
    {
        let cred = process.inner_exclusive_access().cred.clone();
        if !cred.may_access_file(file_uid, file_gid, file_mode as u32, R_OK | X_OK) {
            return -EACCES;
        }
        process.inner_exclusive_access().cred = Cred::on_exec(
            &cred,
            file_uid,
            file_gid,
            file_mode,
            file_caps.as_ref(),
        );
    }
    let argc = args_vec.len();
    let cmdline = args_vec.join("\0");
    process.exec(&all_data, args_vec, env_vec, exec_path, interp_mem_cache, exe_mem_cache);
    process.inner_exclusive_access().cmdline = cmdline;
    process.inner_exclusive_access().exe_path = path;
    #[cfg(target_arch = "riscv64")]
    unsafe { core::arch::asm!("fence.i"); }
    #[cfg(target_arch = "loongarch64")]
    unsafe { core::arch::asm!("ibar 0"); }
    argc as isize
}
static mut _REAMEMBER_TO_DELETE: usize = 0;
/// waitpid syscall
///
/// If there is not a child process whose pid is same as given, return -1.
/// Else if there is a child process but it is still running, return -2.
pub fn sys_waitpid(pid: isize, exit_code_ptr: *mut i32, options: usize) -> isize {
    let process = current_process();
    let inner = process.inner_exclusive_access();
    info!("sys_waitpid: Process {} name={} exe={} target={}", process.getpid(), inner.name, inner.exe_path, pid);
    drop(inner);
    const WNOHANG: usize = 0x00000001; // 非阻塞挂起
    const _WUNTRACED: usize = 0x00000002; // 报告因信号而停止的子进程
    const _WCONTINUED: usize = 0x00000008; // 报告从停止状态恢复运行的子进程
    loop {
        let candidate = {
            let inner = process.inner_exclusive_access();
            inner
                .children
                .iter()
                .filter(|child| pid == -1 || pid as usize == child.getpid())
                .cloned()
                .collect::<Vec<_>>()
        };


        

        if candidate.is_empty() {
            trace!(
                "sys_waitpid: Process {} has no child process with pid {}",
                current_process().getpid(),
                pid
            );
            return -ECHILD;
        }

        let mut zombie_child = None;
        for child in candidate {
            let (is_zombie, found_pid, exit_code, utime, cutime, stime, cstime, change_time) = {
                let child_inner = child.inner_exclusive_access();
                (
                    child_inner.is_zombie,
                    child.getpid(),
                    child_inner.exit_code,
                    child_inner.utime,
                    child_inner.cutime,
                    child_inner.stime,
                    child_inner.cstime,
                    child_inner.change_time,
                )
            };
            if is_zombie {
                zombie_child = Some((child, found_pid, exit_code, utime, cutime, stime, cstime, change_time));
                break;
            }
        }

        if let Some((child, found_pid, exit_code, utime, cutime, stime, cstime, change_time)) = zombie_child {
            let now = get_time();
            let mut inner = process.inner_exclusive_access();
            let child_index = match inner.children.iter().position(|p| Arc::ptr_eq(p, &child)) {
                Some(idx) => idx,
                None => continue,
            };
            let child = inner.children.remove(child_index);
            inner.cutime += utime + cutime;
            inner.cstime += stime + cstime + now - change_time;
            drop(inner);
            debug!("[waitpid] pid={} found child pid={} exit_code={:#x}", current_process().getpid(), found_pid, exit_code);
            if !exit_code_ptr.is_null() {
                let status: i32 = if exit_code < 0 {
                    if -exit_code == 3 || -exit_code == 4 || -exit_code == 5 || -exit_code == 6 || -exit_code == 7 || -exit_code == 8 || -exit_code == 11 || -exit_code == 24 || -exit_code == 25 || -exit_code == 31 {
                        ((-exit_code) & 0x7F) | 0x80
                    } else {
                        (-exit_code) & 0x7F
                    }
                } else {
                    (exit_code & 0xFF) << 8
                };
                let mut inner = process.inner_exclusive_access();
                let mut bufs = inner.memory_set.translated_byte_buffer(exit_code_ptr as *const u8, core::mem::size_of::<i32>(), 1);
                if bufs.is_empty() {
                    return -EFAULT;
                }
                unsafe { *(bufs[0].as_mut_ptr() as *mut i32) = status; }
            }
            drop(child);
            return found_pid as isize;
        }

        let task = current_task().unwrap();
        if options & WNOHANG != 0 {
            return 0;
        }
        if current_task_has_interrupting_signal() {
            return -ERESTARTSYS;
        }
     
        // 置 Blocking 后阻塞，避免子进程在"扫描-阻塞"窗口退出导致丢唤醒；
        // 另加 50ms 定时器兜底，即使 SIGCHLD 唤醒在任意窗口丢失也会定期醒来重扫。
        {
            let mut task_inner = task.inner_exclusive_access();
            task_inner.task_status = TaskStatus::Blocking;
            task_inner.needs_enqueue = false;
        }
        add_timer(get_time_us() + 50_000, task.clone());
        block_current_and_run_next_if_blocking();
        remove_timer(task.clone());
        // 回到 loop 顶部重新扫描 children（SIGCHLD 或定时器唤醒都走这里）
    }
}

/// Implement spawn.
/// HINT: fork + exec =/= spawn
pub fn sys_spawn(path: *const u8) -> isize {
    trace!("sys_spawn: Process {} spawn a new process with path {:?}", current_process().getpid(), current_process().inner_exclusive_access().memory_set.translated_str(path).unwrap_or_default());
    let mut path = match current_process().inner_exclusive_access().memory_set.translated_str(path) {
        Ok(s) => s,
        Err(e) => return e,
    };
    let file = match resolve_user_path(&path, -100, dcache::LookupFlags::empty()) {
        Ok(dcache::LookupResult::Found(dentry)) => match open_file(dentry, OpenFlags::RDONLY.bits()) {
            Ok(f) => f,
            Err(_) => return -1,
        },
        Ok(dcache::LookupResult::Notfound(..)) | Err(_) => return -1,
    };
    let data = match file.read_all() {
        Some(d) => d,
        None => return -ENOMEM,
    };
    // 检查 ELF magic，防止非 ELF 文件导致 panic
    if data.len() < 4 || data[0..4] != [0x7f, b'E', b'L', b'F'] {
        return -ENOEXEC;
    }
    let file_uid = file.inode.get_uid().unwrap_or(0);
    let file_gid = file.inode.get_gid().unwrap_or(0);
    let file_mode = file.inode.get_file_mode().unwrap_or(0) as u16;
    let path_str = dcache::get_dentry_full_path(&file.dentry, &dcache::ROOT_DENTRY);
    let file_caps = crate::fs::read_file_caps(&path_str);
    let process = current_process();
    let cred = process.inner_exclusive_access().cred.clone();
    // 中间目录 X 已在 resolve_user_path 中检查
    if !cred.may_access_file(file_uid, file_gid, file_mode as u32, R_OK | X_OK) {
        return -EACCES;
    }
    let new_process = process.spawn(&data);
    new_process.inner_exclusive_access().cred = Cred::on_exec(
        &cred, file_uid, file_gid, file_mode, file_caps.as_ref(),
    );
    process.inner_exclusive_access().children.push(new_process.clone());
    #[cfg(target_arch = "riscv64")]
    unsafe { core::arch::asm!("fence.i"); }
    #[cfg(target_arch = "loongarch64")]
    unsafe { core::arch::asm!("ibar 0"); }
    new_process.getpid() as isize
}

/// Set task priority.
/// setpriority：用户态 nice -20..19，PCB 存内核尺度 prio+20（1..40）
pub fn sys_setpriority(which: isize, who: isize, prio: isize) -> isize {
    trace!("sys_set_priority: Process {} which {} who {} prio {}", current_process().getpid(), which, who, prio);
    const PRIO_PROCESS: isize = 0;
    const PRIO_PGRP: isize = 1;
    const PRIO_USER: isize = 2;
    const PRIO_MIN: isize = -20;
    const PRIO_MAX: isize = 19;
    if which < PRIO_PROCESS || which > PRIO_USER {
        return -EINVAL;
    }
    if who < 0 {
        return -ESRCH;
    }
    let prio = prio.clamp(PRIO_MIN, PRIO_MAX);
    let new_nice = (prio + 20) as i32;
    let caller = current_process();
    let cred = caller.inner_exclusive_access().cred.clone();
    let caller_pid = caller.getpid();
    let caller_pgid = caller.inner_exclusive_access().pgid as usize;
    let caller_uid = caller.inner_exclusive_access().cred.uid as usize;

    let targets: Vec<Arc<ProcessControlBlock>> = match which {
        PRIO_PROCESS => {
            let target_pid = if who == 0 { caller_pid } else { who as usize };
            pid2process(target_pid).into_iter().collect()
        }
        PRIO_PGRP => {
            let pgid = if who == 0 { caller_pgid } else { who as usize };
            match pgid2processes(pgid) {
                Some(procs) => procs,
                None => return -ESRCH,
            }
        }
        PRIO_USER => {
            let uid = if who == 0 { caller_uid } else { who as usize };
            match uid2processes(uid) {
                Some(procs) => procs,
                None => return -ESRCH,
            }
        }
        _ => return -EINVAL,
    };
    if targets.is_empty() {
        return -ESRCH;
    }
    for target in &targets {
        let mut inner = target.inner_exclusive_access();
        let target_uid = inner.cred.uid;
        let target_euid = inner.cred.euid;
        let current_nice = inner.nice;
        let rc = cred.may_set_nice(target_uid, target_euid, current_nice, new_nice);
        if rc != 0 {
            return rc;
        }
        inner.nice = new_nice;
    }
    0
}
/// getpriority：返回用户态 nice -20..19（取目标中最小值 = 最高优先级）
pub fn sys_getpriority(which: isize, who: usize) -> isize {
    trace!("sys_getpriority: Process {} which {} who {}", current_process().getpid(), which, who);
    let process = current_process();
    let pid = process.getpid();
    let uid = process.inner_exclusive_access().cred.uid;
    let mut target_nices: Vec<i32> = Vec::new();
    let who_signed = who as isize; 
    const PRIO_PROCESS: isize = 0;
    const PRIO_PGRP: isize = 1;
    const PRIO_USER: isize = 2;
    match which {
        PRIO_PROCESS => { // 查特定 PID
            let target_pid = if who_signed == 0 { pid } else { who };
            if let Some(process) = pid2process(target_pid) {
                target_nices.push(process.inner_exclusive_access().nice);
            }
        }
        PRIO_PGRP => { // 查特定进程组 PGID
            let pgid = if who_signed == 0 {
                process.inner_exclusive_access().pgid as usize
            } else {
                who
            };
            if let Some(procs) = pgid2processes(pgid) {
                for proc in procs {
                    target_nices.push(proc.inner_exclusive_access().nice);
                }
            }
        }
        PRIO_USER => { // 查特定 UID
            let target_uid = if who_signed == 0 { uid as usize } else { who };
            if let Some(procs) = uid2processes(target_uid) {
                for proc in procs {
                    target_nices.push(proc.inner_exclusive_access().nice);
                }
            }
        }
        _ => return -EINVAL,
    }
    if target_nices.is_empty() {
        return -ESRCH;
    }
    let min_nice = *target_nices.iter().min().unwrap();
    let ret = (40-min_nice) as isize;
    debug!("[GETPRIORITY-DEBUG] which={} who={} min_nice={} ret={}", which, who, min_nice, ret);
    ret
}
/// Change the current working path of the process
pub fn sys_chdir(path: *const u8) -> isize {
    let process = current_process();
    // 一把锁同时取出 path 和 cred
    let (path, cred) = {
        let mut inner = process.inner_exclusive_access();
        let path = match inner.memory_set.translated_str(path) {
            Ok(s) => s,
            Err(e) => return e,
        };
        (path, inner.cred.clone())
    };

    info!("sys_chdir: Process {} change working directory to {:?}", process.getpid(), path);

    // AT_FDCWD = -100；DIRECTORY 要求最终分量必须是目录
    match resolve_user_path(&path, -100, dcache::LookupFlags::DIRECTORY) {
        Ok(dcache::LookupResult::Found(dentry)) => {
            if dentry.is_fake() {
                let mut inner = process.inner_exclusive_access();
                inner.cwd = dentry;
                return 0;
            }
            // walk_path 只检查中间目录的 X，末级目录需额外检查搜索权限
            let file = match open_file(dentry.clone(), 0) {
                Ok(f) => f,
                Err(e) => return e,
            };
            let uid = match file.inode.get_uid() { Ok(u) => u, Err(e) => return e };
            let gid = match file.inode.get_gid() { Ok(g) => g, Err(e) => return e };
            let mode = match file.inode.get_file_mode() { Ok(m) => m, Err(e) => return e };
            if !cred.may_access_file(uid, gid, mode, X_OK) {
                return -EACCES;
            }
            let mut inner = process.inner_exclusive_access();
            inner.cwd = dentry;
            0
        }
        Ok(dcache::LookupResult::Notfound(..)) => -ENOENT,
        Err(e) => e,
    }
}
/// fchdir：通过 fd 切换工作目录
pub fn sys_fchdir(fd: usize) -> isize {
    trace!("sys_fchdir: Process {} change working directory to fd {}", current_process().getpid(), fd);
    let process = current_process();
    // 一把锁同时取出 file 和 cred
    let (file, cred) = {
        let inner = process.inner_exclusive_access();
        if fd >= inner.fd_table.len() || inner.fd_table[fd].is_none() {
            return -EBADF;
        }
        (inner.fd_table[fd].clone().unwrap(), inner.cred.clone())
    };
    let osfile = match file.as_any().downcast_ref::<OSFile>() {
        Some(f) => f,
        None => return -ENOTDIR,
    };
    if osfile.inode.get_file_type().unwrap_or(InodeTypes::EXT4_INODE_MODE_FILE)
        != InodeTypes::EXT4_INODE_MODE_DIRECTORY
    {
        return -ENOTDIR;
    }
    let uid = match osfile.inode.get_uid() { Ok(u) => u, Err(e) => return e };
    let gid = match osfile.inode.get_gid() { Ok(g) => g, Err(e) => return e };
    let mode = match osfile.inode.get_file_mode() { Ok(m) => m, Err(e) => return e };
    if !cred.may_access_file(uid, gid, mode, X_OK) {
        return -EACCES;
    }
    let mut inner = process.inner_exclusive_access();
    inner.cwd = osfile.dentry.clone();
    0
}
/// Get the cwd of current process
pub fn sys_getcwd(buf: *mut u8, size: u32) -> isize {
    trace!("sys_getcwd: Process {} get current working directory with buf = {:#x}, size = {}", current_process().getpid(), buf as isize, size);
    let process = current_process();
    let (cwd, root) = {
        let inner = process.inner_exclusive_access();
        (inner.cwd.clone(), inner.root.clone())
    };
    let path_str = dcache::get_dentry_full_path(&cwd, &root);
    let need = path_str.len() + 1; // 含结尾 '\0'

    // 大小不够 → 不写
    if (size as usize) < need {
        return -ERANGE;
    }


    // 缓冲区不可写 → 不写
    let mut inner = process.inner_exclusive_access();
    let buffer = inner.memory_set.translated_byte_buffer(buf, need, 1);
    if buffer.is_empty() {
        return -EFAULT;
    }
    drop(inner);

    let user_buf = UserBuffer::new(buffer);
    let mut user_buf_iter = user_buf.into_iter();
    for &byte in path_str.as_bytes() {
        if let Some(ptr) = user_buf_iter.next() {
            unsafe { *ptr = byte; }
        }
    }
    if let Some(ptr) = user_buf_iter.next() {
        unsafe { *ptr = 0; }
    }
    need as isize
}

/// chroot：需要 CAP_SYS_CHROOT
pub fn sys_chroot() -> isize {
    trace!("sys_chroot: Process {}", current_process().getpid());
    let process = current_process();
    let mut inner = process.inner_exclusive_access();
    if !inner.cred.capable(CAP_SYS_CHROOT) {
        return -EPERM;
    }
    0
}
/// reboot stub：需要 CAP_SYS_BOOT
pub fn sys_reboot(_magic: i32, _magic2: i32, _cmd: u32) -> isize {
    trace!("sys_reboot: Process {} magic {} magic2 {} cmd {}", current_process().getpid(), _magic, _magic2, _cmd);
    if !current_process().inner_exclusive_access().cred.capable(CAP_SYS_BOOT) {
        return -EPERM;
    }
    0
}
/// setpgid
pub fn sys_setpgid(pid: isize, mut pgid: usize) -> isize {
    trace!("sys_setpgid: Process {} set pid {}, pgid {}", current_process().getpid(), pid, pgid);
    let process = if pid == 0 {
        current_process()
    } else {
        match pid2process(pid as usize) {
            Some(process) => process,
            None => return -ESRCH,
        }
    };
    // 改变自己或自己的子进程
    let is_self = Arc::ptr_eq(&process, &current_process());
    if !is_self {
        let mut inner = process.inner_exclusive_access();
        let ppid = if let Some(parent) = inner.parent.as_ref().and_then(|p| p.upgrade()) {
            parent.inner_exclusive_access().tgid
        } else {
            return -ESRCH;
        };
        if ppid != current_process().getpid() {
            return -ESRCH;
        }
    }
    if pgid == 0 {
        pgid = process.getpid();
    }
    process.inner_exclusive_access().pgid = pgid as u32;
    0
}
/// getpgid stub
pub fn sys_getpgid(pid: isize) -> isize {
    trace!("sys_getpgid: Process {} get pid {}", current_process().getpid(), pid);
    if pid == 0 {
        current_process().inner_exclusive_access().pgid as isize
    } else {
        match pid2process(pid as usize) {
            Some(process) => process.inner_exclusive_access().pgid as isize,
            None => -ESRCH
        }
    }
}
/// getsid syscall
pub fn sys_getsid(pid: isize) -> isize {
    trace!("sys_getsid: process {}", current_process().getpid());
    match pid2process(pid as usize) {
        Some(process) => process.getpid() as isize,
        None => -ESRCH,
    }
}
/// setsid syscall
pub fn sys_setsid() -> isize {
    trace!("sys_setsid: process {}", current_process().getpid());
    current_process().getpid() as isize
}
/// acct 系统调用：开启/关闭进程记账（粗糙实现）
/// acct(NULL) → 关闭记账，返回 0
/// acct(path) → 验证路径合法性，挂到 ACCT_FILE
pub fn sys_acct(path: *const u8) -> isize {
    trace!("sys_acct: Process {} path {}", current_process().getpid(), path as usize);
    let process = current_process();
    let cred = process.inner_exclusive_access().cred.clone();
    if !cred.capable(CAP_SYS_PACCT) {
        return -EPERM;
    }
    if path.is_null() {
        *ACCT_FILE.lock() = None;
        return 0;
    }
    let path_str = match process.inner_exclusive_access().memory_set.translated_str(path) {
        Ok(s) => s,
        Err(e) => return e,
    };
    if path_str.is_empty() {
        return -ENOENT;
    }
    // NOT_DIRECTORY：目录 → EISDIR；路径以 '/' 结尾 → ENOTDIR
    let file = match resolve_user_path(&path_str, -100, dcache::LookupFlags::NOT_DIRECTORY) {
        Ok(dcache::LookupResult::Found(dentry)) => match open_file(dentry, OpenFlags::RDONLY.bits()) {
            Ok(f) => f,
            Err(e) => return e,
        },
        Ok(dcache::LookupResult::Notfound(..)) => return -ENOENT,
        Err(e) => return e,
    };
    let f_mode = file.inode.get_file_mode().unwrap_or(0);
    if f_mode & 0xF000 != 0x8000 {
        return -EACCES; // 非普通文件
    }
    let file_uid = file.inode.get_uid().unwrap_or(0);
    let file_gid = file.inode.get_gid().unwrap_or(0);
    if !cred.may_access_file(file_uid, file_gid, f_mode, W_OK) {
        return -EACCES;
    }
    *ACCT_FILE.lock() = Some(file);
    0
}
/// resource limit syscall
/// getrlimit syscall：获取当前进程的资源限制
pub fn sys_getrlimit(resource: usize, rlim: *mut RLimit) -> isize {
    trace!("sys_getrlimit: Process {} resource {} rlim {}", current_process().getpid(), resource, rlim as usize);
    if rlim.is_null() {
        return -EINVAL;
    }
    if resource >= 16 {
        return -EINVAL;
    }
    let process = current_process();
    let mut inner = process.inner_exclusive_access();
    let limit = inner.rlimits[resource];
    let mut bufs = inner.memory_set.translated_byte_buffer(rlim as *mut u8, core::mem::size_of::<RLimit>(), 1);
    drop(inner);
    if bufs.is_empty() {
        return -EFAULT;
    }
    let src = &limit as *const RLimit as *const u8;
    let mut offset = 0;
    for buf in bufs.iter_mut() {
        let end = (offset + buf.len()).min(core::mem::size_of::<RLimit>());
        buf.copy_from_slice(unsafe { core::slice::from_raw_parts(src.add(offset), end - offset) });
        offset = end;
    }
    0
}
/// setrlimit syscall：设置当前进程的资源限制
pub fn sys_setrlimit(resource: usize, rlim: *const RLimit) -> isize {
    trace!("sys_setrlimit: Process {} resource {} rlim {}", current_process().getpid(), resource, rlim as usize);
    if rlim.is_null() {
        return -EINVAL;
    }
    if resource >= 16 {
        return -EINVAL;
    }
    let token = current_user_token();
    {
        let process_rl = current_process();
        let mut inner_rl = process_rl.inner_exclusive_access();
        if inner_rl.memory_set.translated_byte_buffer(rlim as *const u8, core::mem::size_of::<RLimit>(), 0).is_empty() {
            return -EFAULT;
        }
    }
    let new_limit = *translated_ref(token, rlim);
    let process = current_process();
    let mut inner = process.inner_exclusive_access();
    inner.rlimits[resource] = new_limit;
    drop(inner);
    0
}
/// prlimit64 syscall
pub fn sys_prlimit64(pid: usize, resource: usize, new_limit: *const RLimit, old_limit: *mut RLimit) -> isize {
    info!("sys_prlimit64: Process {} set resource limit for process {} with resource {}, new_limit: {}, old_limit: {}", current_process().getpid(), pid, resource, new_limit as usize, old_limit as usize);
    if (old_limit as isize) < 0 {
        return -EFAULT;
    }
    let token = current_user_token();
    let process = if pid == 0 {
        current_process()
    }
    else {
        pid2process(pid).unwrap()
    };
    let mut inner = process.inner_exclusive_access();
    if resource >= inner.rlimits.len() {
        return -EINVAL;
    }
    if !old_limit.is_null() {
        if inner.memory_set.translated_byte_buffer(old_limit as *const u8, core::mem::size_of::<RLimit>(), 1).is_empty() {
            return -EFAULT;
        }
        *translated_refmut(token, old_limit) = inner.rlimits[resource].clone();
    }
    if !new_limit.is_null() {
        if inner.memory_set.translated_byte_buffer(new_limit as *const u8, core::mem::size_of::<RLimit>(), 0).is_empty() {
            return -EFAULT;
        }
        inner.rlimits[resource] = *translated_ref(token, new_limit);
    }
    0
}
/// sched_setaffinity syscall：设置进程 CPU 亲和性
pub fn sys_sched_setaffinity(pid: usize, len: usize, user_mask_ptr: *const u64) -> isize {
    trace!("sys_sched_setaffinity: ppid {} pid {} len {}", current_process().getpid(), pid, len);
    if user_mask_ptr.is_null() || len < core::mem::size_of::<u64>() {
        return -EINVAL;
    }
    // 检查 mask 指针是否可读
    let token = current_user_token();
    if PageTable::from_token(token).translate_va(VirtAddr::from(user_mask_ptr as usize)).is_none() {
        return -EFAULT;
    }
    // 验证 pid：0 表示当前进程
    if pid == 0 || pid == current_process().getpid() {
        return 0;
    }
    // 查找指定 pid 的进程
    match pid2process(pid) {
        Some(_) => 0,
        None => -3, // ESRCH
    }
}
/// sched_getaffinity syscall
pub fn sys_sched_getaffinity(_pid: usize, len: usize, user_mask_ptr: *mut u64) -> isize {
    info!("sys_sched_getaffinity: Process {} get affinity with pid {}, len {}, user_mask_ptr {:?}", current_process().getpid(), _pid, len, user_mask_ptr);
    if user_mask_ptr.is_null() || len < core::mem::size_of::<u64>() {
        return -EINVAL;
    }
    let cpu_mask: u64 = 1;
    let mask_ptr = &cpu_mask as *const u64 as *const u8;
    let mask_size = core::mem::size_of::<u64>();
    let process = current_process();
    let mut inner = process.inner_exclusive_access();
    let user_buf = inner.memory_set.translated_byte_buffer(user_mask_ptr as *const u8, len, 1);
    drop(inner);
    let mut current_offset = 0;
    for byte_slice in user_buf.into_iter() {
        let chunk_len = byte_slice.len();
        for i in 0..chunk_len {
            let global_idx = current_offset + i;
            if global_idx < mask_size {
                unsafe {
                    byte_slice[i] = *mask_ptr.add(global_idx);
                }
            } else {
                byte_slice[i] = 0;
            }
        }
        current_offset += chunk_len;
    }
    cpu_mask as isize
}
/// set schedu scheduler policy
pub fn sys_sched_setscheduler(pid: usize, policy: usize, param: *const SchedParam) -> isize {
    trace!("sys_sched_setscheduler: Process {} set scheduler policy as {}", current_process().getpid(), policy);
    if param.is_null() {
        return -EINVAL;
    }
    {
        let process_sc = current_process();
        let mut inner_sc = process_sc.inner_exclusive_access();
        if inner_sc.memory_set.translated_byte_buffer(param as *const u8, core::mem::size_of::<SchedParam>(), 0).is_empty() {
            return -EFAULT;
        }
    }
    let schedparam = translated_ref(current_user_token(), param);
    if pid == 0 {
        let task = current_task().unwrap();
        let mut inner = task.inner_exclusive_access();
        inner.policy = policy;
        inner.priority = schedparam.sched_priority as usize;
        0
    }
    else {
        match tid2task(pid) {
            Some(task) => {
                let mut inner = task.inner_exclusive_access();
                inner.policy = policy;
                inner.priority = schedparam.sched_priority as usize;
                0
            }
            None => -3
        }
    }
}
/// get schedu scheduler policy
pub fn sys_sched_getscheduler(pid: usize) -> isize {
    trace!("sys_sched_getscheduler: Process {} get scheduler policy", current_process().getpid());
    if pid == 0 {
        let task = current_task().unwrap();
        let inner = task.inner_exclusive_access();
        inner.policy as isize
    }
    else {
        match tid2task(pid) {
            Some(task) => {
                let inner = task.inner_exclusive_access();
                inner.policy as isize
            }
            None => -3
        }
    }
}
/// set schedu param
pub fn sys_sched_setparam(pid: usize, param: *const SchedParam) -> isize {
    trace!("sys_sched_setparam: Process {} sets priority", current_process().getpid());
    if param.is_null() {
        return -EINVAL;
    }
    {
        let process_sp = current_process();
        let mut inner_sp = process_sp.inner_exclusive_access();
        if inner_sp.memory_set.translated_byte_buffer(param as *const u8, core::mem::size_of::<SchedParam>(), 0).is_empty() {
            return -EFAULT;
        }
    }
    let schedparam = translated_ref(current_user_token(), param);
    if pid == 0 {
        let task = current_task().unwrap();
        let mut inner = task.inner_exclusive_access();
        inner.priority = schedparam.sched_priority as usize;
        0
    }
    else {
        match tid2task(pid) {
            Some(task) => {
                let mut inner = task.inner_exclusive_access();
                inner.priority = schedparam.sched_priority as usize;
                0
            }
            None => -3
        }
    }
}
/// get schedu param
pub fn sys_sched_getparam(pid: usize, param: *mut SchedParam) -> isize {
    trace!("sys_sched_getparam: Process {} gets priority", current_process().getpid());
    if param.is_null() {
        return -EINVAL;
    }
    if pid == 0 {
        {
            let process_sg = current_process();
            let mut inner_sg = process_sg.inner_exclusive_access();
            if inner_sg.memory_set.translated_byte_buffer(param as *const u8, core::mem::size_of::<SchedParam>(), 1).is_empty() {
                return -EFAULT;
            }
        }
        let task = current_task().unwrap();
        let inner = task.inner_exclusive_access();
        *translated_refmut(current_user_token(), param) = SchedParam { sched_priority: inner.priority as i32 };
        0
    }
    else {
        match tid2task(pid) {
            Some(task) => {
                {
                    let process_sg2 = current_process();
                    let mut inner_sg2 = process_sg2.inner_exclusive_access();
                    if inner_sg2.memory_set.translated_byte_buffer(param as *const u8, core::mem::size_of::<SchedParam>(), 1).is_empty() {
                        return -EFAULT;
                    }
                }
                let inner = task.inner_exclusive_access();
                *translated_refmut(current_user_token(), param) = SchedParam { sched_priority: inner.priority as i32 };
                0
            }
            None => -3
        }
    }
}

fn collect_poll_files(fds: &[(usize, i16)]) -> Vec<(Arc<dyn File + Send + Sync>, i16)> {
    let process = current_process();
    let inner = process.inner_exclusive_access();
    fds.iter().filter_map(|(fd, events)| {
        inner.fd_table.get(*fd).and_then(|file| file.clone()).map(|file| (file, *events))
    }).collect()
}

fn register_poll_socket_waiters(files: &[(Arc<dyn File + Send + Sync>, i16)], task: &Arc<crate::task::TaskControlBlock>) -> bool {
    let mut all_sockets = true;
    for (file, _) in files {
        if let Some(socket) = file.as_any().downcast_ref::<crate::fs::Socket>() {
            socket.inner.lock().register_poll_waiter(task);
        } else {
            all_sockets = false;
        }
    }
    all_sockets
}

fn unregister_poll_socket_waiters(files: &[(Arc<dyn File + Send + Sync>, i16)], task: &Arc<crate::task::TaskControlBlock>) {
    for (file, _) in files {
        if let Some(socket) = file.as_any().downcast_ref::<crate::fs::Socket>() {
            socket.inner.lock().unregister_poll_waiter(task);
        }
    }
}

fn socket_poll_event_pending(files: &[(Arc<dyn File + Send + Sync>, i16)]) -> bool {
    const POLLIN: i16 = 0x0001;
    const POLLOUT: i16 = 0x0004;
    files.iter().any(|(file, events)| {
        file.as_any().downcast_ref::<crate::fs::Socket>().map_or(false, |socket| {
            events & POLLIN != 0 && socket.have_sth_to_read()
                || events & POLLOUT != 0 && socket.have_sth_to_write()
        })
    })
}

/// ppoll syscall
pub fn sys_ppoll(fds_ptr: *mut PollFd, nfds: usize, timeout: *const TimeSpec, sigmask: *const u64) -> isize {
    info!("sys_ppoll: Process {} poll with nfds {} timeout {} sigmask {}", current_process().getpid(), nfds, timeout as usize, sigmask as usize);
    const POLLIN: i16  = 0x0001;
    const POLLOUT: i16 = 0x0004;
    const POLLNVAL: i16 = 0x0020;
    if nfds != 0 && fds_ptr.is_null() {
        return -EFAULT;
    }
    let total_size = nfds * core::mem::size_of::<PollFd>();
    let token = current_user_token();
    let mut raw_data = if total_size == 0 {
        Vec::new()
    } else {
        let binding = current_process();
        let mut inner = binding.inner_exclusive_access();
        let bufs = inner.memory_set.translated_byte_buffer(fds_ptr as *const u8, total_size, 0);
        if bufs.is_empty() {
            return -EFAULT;
        }
        let mut byte_data = Vec::with_capacity(total_size);
        for buf in bufs {
            byte_data.extend_from_slice(buf);
        }
        if byte_data.len() < total_size {
            return -EFAULT;
        }
        let mut fds_vec = vec![PollFd::default(); nfds];
        unsafe {
            core::ptr::copy_nonoverlapping(
                byte_data.as_ptr(),
                fds_vec.as_mut_ptr() as *mut u8,
                total_size,
            );
        }
        fds_vec
    };
    let deadline_us: Option<usize> = if timeout.is_null() {
        None
    } else {
        {
            let process_t = current_process();
            let mut inner_t = process_t.inner_exclusive_access();
            if inner_t.memory_set.translated_byte_buffer(timeout as *const u8, core::mem::size_of::<TimeSpec>(), 0).is_empty() {
                return -EFAULT;
            }
        }
        let ts = translated_ref(token, timeout);
        if ts.nsec >= 1_000_000_000 {
            return -EINVAL;
        }
        let timeout_us = match ts.sec.checked_mul(1_000_000)
            .and_then(|v| v.checked_add(ts.nsec / 1_000)) {
            Some(v) => v,
            None => return -EINVAL,
        };
        Some(get_time_us().saturating_add(timeout_us))
    };
    loop {
        let mut ready_count = 0usize;
        {
            let process = current_process();
            let mut inner = process.inner_exclusive_access();
            for poll_fd in raw_data.iter_mut() {
                poll_fd.revents = 0;
                if poll_fd.fd < 0 {
                    continue;
                }
                let fd = poll_fd.fd as usize;
                if fd >= inner.fd_table.len() || inner.fd_table[fd].is_none() {
                    poll_fd.revents = POLLNVAL;
                    ready_count += 1;
                    continue;
                }
                let mut revents: i16 = 0;
                if let Some(file) = &inner.fd_table[fd] {
                    if let Some(pipe) = file.as_any().downcast_ref::<Pipe>() {
                        if poll_fd.events & POLLIN != 0 && pipe.have_sth_to_read() {
                            revents |= POLLIN;
                        }
                        if poll_fd.events & POLLOUT != 0 && pipe.have_sth_to_write() {
                            revents |= POLLOUT;
                        }
                    } else if let Some(timerfd) = file.as_any().downcast_ref::<TimerFd>() {
                        if poll_fd.events & POLLIN != 0 && timerfd.readable() {
                            revents |= POLLIN;
                        }
                    } else if let Some(socket) = file.as_any().downcast_ref::<crate::fs::Socket>() {
                        if poll_fd.events & POLLIN != 0 && socket.have_sth_to_read() {
                            revents |= POLLIN;
                        }
                        if poll_fd.events & POLLOUT != 0 && socket.have_sth_to_write() {
                            revents |= POLLOUT;
                        }
                    } else {
                        if poll_fd.events & POLLIN != 0 {
                            revents |= POLLIN;
                        }
                        if poll_fd.events & POLLOUT != 0 {
                            revents |= POLLOUT;
                        }
                    }
                }
                if revents != 0 {
                    poll_fd.revents = revents;
                    ready_count += 1;
                }
            }
        }
        let write_back_to_user = |data: &Vec<PollFd>| -> bool {
            let binding = current_process();
            let mut inner = binding.inner_exclusive_access();
            let total_size = nfds * core::mem::size_of::<PollFd>();
            let out_bufs = inner.memory_set.translated_byte_buffer(fds_ptr as *const u8, total_size, 1);
            if out_bufs.is_empty() { return false; }
            let src_ptr = data.as_ptr() as *const u8;
            let mut offset = 0;
            for buf in out_bufs {
                let len = buf.len();
                unsafe {
                    core::ptr::copy_nonoverlapping(src_ptr.add(offset), buf.as_mut_ptr(), len);
                }
                offset += len;
            }
            true
        };
        if ready_count != 0 {
            if !write_back_to_user(&raw_data) { return -EFAULT; }
            return ready_count as isize;
        }
        if let Some(deadline_us) = deadline_us {
            if get_time_us() >= deadline_us {
                if !write_back_to_user(&raw_data) { return -EFAULT; }
                return 0;
            }
        }
        let task = current_task().unwrap();
        let watched_fds = raw_data.iter().filter(|poll_fd| poll_fd.fd >= 0)
            .map(|poll_fd| (poll_fd.fd as usize, poll_fd.events)).collect::<Vec<_>>();
        let files = collect_poll_files(&watched_fds);
        {
            let mut task_inner = task.inner_exclusive_access();
            task_inner.task_status = TaskStatus::Blocking;
            task_inner.needs_enqueue = false;
        }
        let all_sockets = register_poll_socket_waiters(&files, &task);
        if socket_poll_event_pending(&files) {
            wakeup_task(task.clone());
        }
        let expire = match deadline_us {
            Some(deadline) if all_sockets => Some(deadline),
            Some(deadline) => Some(core::cmp::min(deadline, get_time_us() + 50_000)),
            None if all_sockets => None,
            None => Some(get_time_us() + 50_000),
        };
        if let Some(expire) = expire {
            add_timer(expire, task.clone());
        }
        block_current_and_run_next_if_blocking();
        if expire.is_some() {
            remove_timer(task.clone());
        }
        unregister_poll_socket_waiters(&files, &task);
        // 记录每次 ppoll 唤醒（仅在没有就绪 fd 时打印，有 fd 就绪时会通过正常 syscall trace 打印）
        if current_task().unwrap().has_pending_signals() {
            if !write_back_to_user(&raw_data) { return -EFAULT; }
            return -EINTR;
        }
    }
}
/// getrusage 系统调用：返回进程资源使用统计
pub fn sys_getrusage(who: i32, r_usage: *mut u8) -> isize {
    trace!("sys_getrusage: Process {} who {}", current_process().getpid(), who);
    // who 只能是 RUSAGE_SELF(0)、RUSAGE_CHILDREN(-1)、RUSAGE_THREAD(1)
    if who != 0 && who != -1 && who != 1 {
        return -EINVAL;
    }
    if r_usage.is_null() {
        return -EINVAL;
    }
    // 返回零填充的 rusage 结构体（144 bytes）
    let process = current_process();
    let mut inner = process.inner_exclusive_access();
    let mut bufs = inner.memory_set.translated_byte_buffer(r_usage, core::mem::size_of::<RUsage>(), 1);
    if bufs.is_empty() {
        return -EFAULT;
    }
    for buf in &mut bufs {
        buf.fill(0);
    }
    let ticks = get_time();
    let total_us = (ticks as u128 * 1_000_000) / clock_freq() as u128;
    let utime_us = total_us / 2;
    let stime_us = total_us - utime_us;
    let usage = RUsage {
        ru_utime: TimeVal {
            sec: (utime_us / 1_000_000) as usize,
            usec: (utime_us % 1_000_000) as usize,
        },
        ru_stime: TimeVal {
            sec: (stime_us / 1_000_000) as usize,
            usec: (stime_us % 1_000_000) as usize,
        },
        padding: [0; 112],
    };
    let src_bytes = unsafe {
        core::slice::from_raw_parts(
            &usage as *const RUsage as *const u8, 
            core::mem::size_of::<RUsage>()
        )
    };
    let mut copied = 0;
    for buf in bufs {
        let len = buf.len().min(src_bytes.len() - copied);
        buf[..len].copy_from_slice(&src_bytes[copied..copied + len]);
        copied += len;
        if copied >= src_bytes.len() { break; }
    }
    0
}
/// prctl 系统调用：进程控制操作
pub fn sys_prctl(option: usize, arg2: usize, arg3: usize, arg4: usize, arg5: usize) -> isize {
    info!("sys_prctl: Process {} option {} arg2 {} arg3 {} arg4 {} arg5 {}", current_process().getpid(), option, arg2, arg3, arg4, arg5);
    // ---- prctl option constants ----
    /// 设置能力集
    const PR_SET_KEEPCAPS: usize = 8;
    /// 获取能力集
    const PR_GET_KEEPCAPS: usize = 7;
    /// 设置当前进程名字
    const PR_SET_NAME: usize = 15;
    /// 获取当前线程的名字
    const PR_GET_NAME: usize = 16;
    /// 检查当前进程是否还拥有某项特定能力
    const PR_CAPBSET_READ: usize = 23;
    /// 将某项能力从边界集中移除
    const PR_CAPBSET_DROP: usize = 24;
    /// 获取安全位
    const PR_GET_SECUREBITS: usize = 27;
    /// 设置安全位
    const PR_SET_SECUREBITS: usize = 28;
    /// 设置不赋予新特权标志
    const PR_SET_NO_NEW_PRIVS: usize = 36;
    /// 获取不赋予新特权标志
    const PR_GET_NO_NEW_PRIVS: usize = 37;
    let token = current_user_token();
    match option {
        PR_GET_KEEPCAPS => {
            if current_process().inner_exclusive_access().memory_set.translated_byte_buffer(arg2 as *const u8, core::mem::size_of::<i32>(), 1).is_empty() {
                return -EFAULT;
            }
            let process = current_process();
            let mut inner = process.inner_exclusive_access();
            *translated_refmut(token, arg2 as *mut i32) = ((inner.cred.securebits & SECBIT_KEEP_CAPS) != 0) as i32;
            0
        }
        PR_SET_KEEPCAPS => {
            let process = current_process();
            let mut inner = process.inner_exclusive_access();
            if (inner.cred.securebits & SECBIT_KEEP_CAPS_LOCKED) != 0 {
                return -EPERM;
            }
            if !inner.cred.capable(CAP_SETPCAP) {
                return -EPERM;
            }
            if arg2 != 0 {
                inner.cred.securebits |= SECBIT_KEEP_CAPS;
            } else {
                inner.cred.securebits &= !SECBIT_KEEP_CAPS;
            }
            0
        }
        PR_GET_SECUREBITS => {
            if current_process().inner_exclusive_access().memory_set.translated_byte_buffer(arg2 as *const u8, core::mem::size_of::<i32>(), 1).is_empty() {
                return -EFAULT;
            }
            let process = current_process();
            let mut inner = process.inner_exclusive_access();
            *translated_refmut(token, arg2 as *mut i32) = inner.cred.securebits as i32;
            0
        }
        PR_SET_SECUREBITS => {
            let process = current_process();
            let mut inner = process.inner_exclusive_access();
            if !inner.cred.capable(CAP_SETPCAP) {
                return -EPERM;
            }
            let new_sec = arg2 as u32;
            let locks = [SECBIT_KEEP_CAPS_LOCKED, SECBIT_NO_SETUID_FIXUP_LOCKED, SECBIT_NOROOT_LOCKED];
            let vals  = [SECBIT_KEEP_CAPS, SECBIT_NO_SETUID_FIXUP, SECBIT_NOROOT];
            for i in 0..3 {
                if (inner.cred.securebits & locks[i]) != 0
                    && ((new_sec ^ inner.cred.securebits) & vals[i]) != 0
                {
                    return -EPERM;
                }
            }
            inner.cred.securebits = new_sec;
            0
        }
        PR_SET_NO_NEW_PRIVS => {
            let process = current_process();
            let mut inner = process.inner_exclusive_access();
            if arg2 != 1 {
                return -EINVAL;
            }
            inner.cred.no_new_privs = true;
            0
        }
        PR_GET_NO_NEW_PRIVS => {
            if current_process().inner_exclusive_access().memory_set.translated_byte_buffer(arg2 as *const u8, core::mem::size_of::<i32>(), 1).is_empty() {
                return -EFAULT;
            }
            let process = current_process();
            let mut inner = process.inner_exclusive_access();
            *translated_refmut(token, arg2 as *mut i32) = inner.cred.no_new_privs as i32;
            0
        }
        PR_CAPBSET_READ => {
            if current_process().inner_exclusive_access().memory_set.translated_byte_buffer(arg2 as *const u8, core::mem::size_of::<i32>(), 1).is_empty() {
                return -EFAULT;
            }
            let process = current_process();
            let mut inner = process.inner_exclusive_access();
            *translated_refmut(token, arg2 as *mut i32) = inner.cred.cap_bset as i32;
            0
        }
        PR_CAPBSET_DROP => {
            let process = current_process();
            let mut inner = process.inner_exclusive_access();
            if !inner.cred.capable(CAP_SETPCAP) {
                return -EPERM;
            }
            let cap = arg2 as u32;
            if cap > 63 {
                return -EINVAL;
            }
            inner.cred.cap_bset &= !(1u64 << cap);
            0
        }
        PR_SET_NAME => {
            let name_ptr = arg2 as *const u8;
            if name_ptr.is_null() {
                return -EFAULT;
            }
            const NAME_MAX_LEN: usize = 15;
            let process = current_process();
            let mut inner = process.inner_exclusive_access();
            let bufs = inner.memory_set.translated_byte_buffer(name_ptr, NAME_MAX_LEN, 0);
            if bufs.is_empty() {
                return -EFAULT;
            }
            let mut name_bytes: Vec<u8> = Vec::new();
            let mut found_nul = false;
            for buf in bufs {
                for &b in buf.iter() {
                    if b == 0 {
                        found_nul = true;
                        break;
                    }
                    name_bytes.push(b);
                    if name_bytes.len() == NAME_MAX_LEN {
                        break;
                    }
                }
                if found_nul || name_bytes.len() == NAME_MAX_LEN {
                    break;
                }
            }
            if !found_nul && name_bytes.len() < NAME_MAX_LEN {
                return -EFAULT;
            }
            let k_name = String::from_utf8_lossy(&name_bytes).into_owned();
           
           
            inner.name = k_name;
            0
        }
        PR_GET_NAME => {
            let name_ptr = arg2 as *mut u8;
            if name_ptr.is_null() {
                return -EFAULT;
            }
            let process = current_process();
            let mut inner = process.inner_exclusive_access();
            let k_name = inner.name.clone();
            drop(inner);
            const NAME_MAX_LEN: usize = 16;
            let process = current_process();
            let mut inner = process.inner_exclusive_access();
            let mut bufs = inner.memory_set.translated_byte_buffer(name_ptr, NAME_MAX_LEN, 1);
            if bufs.is_empty() {
                return -EFAULT;
            }
            let name_bytes = k_name.as_bytes();
            let mut copied = 0;
            for buf in &mut bufs {
                let len = core::cmp::min(buf.len(), name_bytes.len().saturating_sub(copied));
                if len > 0 {
                    buf[..len].copy_from_slice(&name_bytes[copied..copied + len]);
                    copied += len;
                }
                if copied >= name_bytes.len() {
                    break;
                }
            }
            if copied < NAME_MAX_LEN {
                let mut offset = copied;
                for buf in &mut bufs {
                    if offset < buf.len() {
                        buf[offset] = 0;
                        break;
                    }
                    offset -= buf.len();
                }
            }
            0
        }
        _ => -EINVAL,
    }
}
/// lookup_dcookie 系统调用（stub）
pub fn sys_lookup_dcookie() -> isize {
    trace!("sys_lookup_dcookie: Process {}", current_process().getpid());
    0
}
/// 进程改变自己的执行域，从而改变该进程对某些系统调用的行为方式、内存布局甚至是系统返回值的感知
pub fn sys_personality(personality: usize) -> isize {
    trace!("sys_personality: Process {} personality {}", current_process().getpid(), personality);
    0
}

/// futex 系统调用：快速用户态互斥锁
pub fn sys_futex(uaddr: *mut u32, op: usize, val: u32, timeout: *const u8, uaddr2: *mut u32, val3: u32) -> isize {
    trace!(
        "sys_futex: Process {} futex at {:?} op {} val {} timeout {} uaddr2 {} val3 {} global tid {}",
        current_process().getpid(),
        uaddr,
        op,
        val,
        timeout as usize,
        uaddr2 as usize,
        val3,
        current_task().unwrap().tid
    );

    const FUTEX_WAIT: usize = 0;
    const FUTEX_WAKE: usize = 1;
    const FUTEX_REQUEUE: usize = 3;
    const FUTEX_CMP_REQUEUE: usize = 4;
    const FUTEX_WAKE_OP: usize = 5;
    const FUTEX_WAIT_BITSET: usize = 9;
    const FUTEX_WAKE_BITSET: usize = 10;
    const FUTEX_PRIVATE_FLAG: usize = 128;
    const FUTEX_CLOCK_REALTIME: usize = 256;
    const FUTEX_BITSET_MATCH_ANY: u32 = !0;
    const FUTEX_POLL_US: usize = 50_000;//这个是兜底机制

    let cmd = op & !(FUTEX_PRIVATE_FLAG | FUTEX_CLOCK_REALTIME);
    let is_private = (op & FUTEX_PRIVATE_FLAG) != 0;
    let use_realtime = (op & FUTEX_CLOCK_REALTIME) != 0;

    if uaddr.is_null() {
        return -EFAULT;
    }
    if (uaddr as usize) % 4 != 0 {
        return -EINVAL;
    }
    if current_process()
        .inner_exclusive_access()
        .memory_set
        .translated_byte_buffer(uaddr as *const u8, 4, 0)
        .is_empty()
    {
        return -EFAULT;
    }
    if cmd == FUTEX_REQUEUE || cmd == FUTEX_CMP_REQUEUE {
        if uaddr2.is_null() {
            return -EFAULT;
        }
        if (uaddr2 as usize) % 4 != 0 {
            return -EINVAL;
        }
        if current_process()
            .inner_exclusive_access()
            .memory_set
            .translated_byte_buffer(uaddr2 as *const u8, 4, 0)
            .is_empty()
        {
            return -EFAULT;
        }
    }
    if (cmd == FUTEX_WAIT || cmd == FUTEX_WAIT_BITSET) && !timeout.is_null() {
        if (timeout as usize) % core::mem::align_of::<TimeSpec>() != 0 {
            return -EINVAL;
        }
        if current_process()
            .inner_exclusive_access()
            .memory_set
            .translated_byte_buffer(timeout, core::mem::size_of::<TimeSpec>(), 0)
            .is_empty()
        {
            return -EFAULT;
        }
    }

    let token = current_user_token();

    let make_key = |token: usize, addr: *mut u32, private: bool| -> Option<FutexKey> {
        let va = addr as usize;
        if private {
            Some(FutexKey {
                private: true,
                space: token,
                addr: va,
            })
        } else {
            let pa: PhysAddr = PageTable::from_token(token).translate_va(VirtAddr::from(va))?;
            Some(FutexKey {
                private: false,
                space: 0,
                addr: usize::from(pa),
            })
        }
    };

    let remove_waiter = |task: &Arc<crate::task::TaskControlBlock>, key: FutexKey| {
        let mut queue = FUTEX_QUEUE.lock();
        if let Some(waiters) = queue.get_mut(&key) {
            if let Some(pos) = waiters.iter().position(|w| Arc::ptr_eq(&w.task, task)) {
                waiters.remove(pos);
                if waiters.is_empty() {
                    queue.remove(&key);
                }
            }
        }
        *task.inner_exclusive_access().futex_key.lock() = None;
    };

    // 已退出或已在跑：从队列清掉，不占 wake 名额、不计返回值
    fn waiter_skip(task: &Arc<crate::task::TaskControlBlock>) -> bool {
        let inner = task.inner_exclusive_access();
        inner.exit_code.is_some() || inner.task_status == TaskStatus::Running
    }

    // 从队列摘出并唤醒
    let wake_matching = |key: FutexKey, max_wake: usize, wake_bitset: u32| -> isize {
        if max_wake == 0 || wake_bitset == 0 {
            return 0;
        }
        let mut queue = FUTEX_QUEUE.lock();
        let waiters = match queue.get_mut(&key) {
            Some(w) => w,
            None => return 0,
        };
        let mut to_wake = Vec::new();
        let mut i = 0;
        while i < waiters.len() && to_wake.len() < max_wake {
            if waiters[i].bitset & wake_bitset == 0 {
                i += 1;
                continue;
            }
            if waiter_skip(&waiters[i].task) {
                let w = waiters.remove(i);
                *w.task.inner_exclusive_access().futex_key.lock() = None;
                continue;
            }
            to_wake.push(waiters.remove(i));
        }
        if waiters.is_empty() {
            queue.remove(&key);
        }
        drop(queue);

        let mut woken = 0isize;
        for w in to_wake {
            *w.task.inner_exclusive_access().futex_key.lock() = None;
            wakeup_task(w.task);
            woken += 1;
        }
        woken
    };

    match cmd {
        FUTEX_WAIT | FUTEX_WAIT_BITSET => {
            if cmd == FUTEX_WAIT_BITSET && val3 == 0 {
                return -EINVAL;
            }
            let bitset = if cmd == FUTEX_WAIT {
                FUTEX_BITSET_MATCH_ANY
            } else {
                val3
            };

            let current_val = *translated_ref(token, uaddr as *const u32);
            if current_val != val {
                return -EAGAIN;
            }

            let deadline_us: Option<usize> = if timeout.is_null() {
                None
            } else {
                let ts_sec = *translated_ref(token, timeout as *const usize);
                let ts_nsec = *translated_ref(token, (timeout as usize + core::mem::size_of::<usize>()) as *const usize);
                if ts_nsec >= 1_000_000_000 {
                    return -EINVAL;
                }
                let ts_us = ts_sec.saturating_mul(1_000_000).saturating_add(ts_nsec / 1000);
                if cmd == FUTEX_WAIT && !use_realtime {
                    // 相对 MONOTONIC
                    Some(get_time_us().saturating_add(ts_us))
                } else if cmd == FUTEX_WAIT_BITSET && !use_realtime {
                    // 绝对 MONOTONIC
                    Some(ts_us)
                } else {
                    // 绝对 REALTIME → 换成单调截止时间
                    let now_real = get_real_time_us();
                    let now_mono = get_time_us();
                    if ts_us <= now_real {
                        Some(now_mono)
                    } else {
                        Some(now_mono.saturating_add(ts_us - now_real))
                    }
                }
            };
            if let Some(deadline) = deadline_us {
                if get_time_us() >= deadline {
                    return -ETIMEDOUT;
                }
            }

            let task = current_task().unwrap();
            let uaddr_key = match make_key(token, uaddr, is_private) {
                Some(k) => k,
                None => return -EFAULT,
            };

            // 入队 + Blocking 必须在同一把 FUTEX_QUEUE 锁内，避免 lost-wakeup
            {
                let mut queue = FUTEX_QUEUE.lock();
                let queued_val = *translated_ref(token, uaddr as *const u32);
                if queued_val != val {
                    return -EAGAIN;
                }
                *task.inner_exclusive_access().futex_key.lock() = Some(uaddr_key);
                queue.entry(uaddr_key).or_default().push(FutexWaiter {
                    task: task.clone(),
                    bitset,
                });
                task.inner_exclusive_access().task_status = TaskStatus::Blocking;
            }

            let next_timer = |deadline: Option<usize>| -> usize {
                let poll = get_time_us().saturating_add(FUTEX_POLL_US);
                match deadline {
                    Some(d) => core::cmp::min(d, poll),
                    None => poll,
                }
            };
            add_timer(next_timer(deadline_us), task.clone());

            loop {
                crate::task::block_current_and_run_next_if_blocking();
                remove_timer(task.clone());

                if task.has_pending_signals() {
                    remove_waiter(&task, uaddr_key);
                    return -EINTR;
                }
                // 被 WAKE 摘掉
                if task.inner_exclusive_access().futex_key.lock().is_none() {
                    return 0;
                }
                if let Some(deadline) = deadline_us {
                    if get_time_us() >= deadline {
                        remove_waiter(&task, uaddr_key);
                        return -ETIMEDOUT;
                    }
                }
       
                let cur = *translated_ref(token, uaddr as *const u32);
                if cur != val {
                    remove_waiter(&task, uaddr_key);
                    return 0;
                }

                {
                    let mut task_inner = task.inner_exclusive_access();
                    if task_inner.futex_key.lock().is_some() {
                        task_inner.task_status = TaskStatus::Blocking;
                    }
                }
                add_timer(next_timer(deadline_us), task.clone());
            }
        }
        FUTEX_WAKE | FUTEX_WAKE_BITSET => {
            let wake_bitset = if cmd == FUTEX_WAKE {
                FUTEX_BITSET_MATCH_ANY
            } else {
                if val3 == 0 {
                    return -EINVAL;
                }
                val3
            };
            let key = match make_key(token, uaddr, is_private) {
                Some(k) => k,
                None => return -EFAULT,
            };
            wake_matching(key, val as usize, wake_bitset)
        }
        FUTEX_REQUEUE | FUTEX_CMP_REQUEUE => {
            let uaddr_key = match make_key(token, uaddr, is_private) {
                Some(k) => k,
                None => return -EFAULT,
            };
            let uaddr2_key = match make_key(token, uaddr2, is_private) {
                Some(k) => k,
                None => return -EFAULT,
            };
            let val2 = timeout as usize;
            if cmd == FUTEX_CMP_REQUEUE {
                let current_val = *translated_ref(token, uaddr as *const u32);
                if current_val != val3 {
                    return -EAGAIN;
                }
            }
            let mut queue = FUTEX_QUEUE.lock();
            let mut woken_tasks = Vec::new();
            let mut to_requeue = Vec::new();
            let mut source_empty = false;
            if let Some(waiters) = queue.get_mut(&uaddr_key) {
                let wake_limit = val as usize;
                let mut i = 0;
                while i < waiters.len() && woken_tasks.len() < wake_limit {
                    if waiter_skip(&waiters[i].task) {
                        let w = waiters.remove(i);
                        *w.task.inner_exclusive_access().futex_key.lock() = None;
                        continue;
                    }
                    woken_tasks.push(waiters.remove(i));
                }
                let requeue_limit = val2;
                i = 0;
                while i < waiters.len() && to_requeue.len() < requeue_limit {
                    if waiter_skip(&waiters[i].task) {
                        let w = waiters.remove(i);
                        *w.task.inner_exclusive_access().futex_key.lock() = None;
                        continue;
                    }
                    to_requeue.push(waiters.remove(i));
                }
                if waiters.is_empty() {
                    source_empty = true;
                }
            }
            if source_empty {
                queue.remove(&uaddr_key);
            }
            let requeued_count = to_requeue.len();
            if requeued_count > 0 {
                for w in &to_requeue {
                    *w.task.inner_exclusive_access().futex_key.lock() = Some(uaddr2_key);
                }
                queue.entry(uaddr2_key).or_default().extend(to_requeue);
            }
            drop(queue);

            let mut woken_count = 0isize;
            for w in woken_tasks {
                *w.task.inner_exclusive_access().futex_key.lock() = None;
                wakeup_task(w.task);
                woken_count += 1;
            }
            (woken_count + requeued_count as isize) as isize
        }
        FUTEX_WAKE_OP => {
            error!("[futex] unsupported op: {}", op);
            -ENOSYS
        }
        _ => {
            error!("[futex] unsupported op: {}", op);
            -ENOSYS
        }
    }
}
/// kcmp 系统调用：比较两进程共享的内核对象
pub fn sys_kcmp(pid1: i32, pid2: i32, typ: i32, idx1: usize, idx2: usize) -> isize {
    trace!("sys_kcmp: Process {} pid1 {} pid2 {} typ {} idx1 {} idx2 {}", current_process().getpid(), pid1, pid2, typ, idx1, idx2);
    const KCMP_FILE: i32 = 0;
    const KCMP_VM: i32 = 1;
    const KCMP_FS: i32 = 3;
    const KCMP_IO: i32 = 5;
    const KCMP_SYSVSEM: i32 = 6;
    if typ != KCMP_FILE && typ != KCMP_VM && typ != KCMP_FS && typ != KCMP_IO && typ != KCMP_SYSVSEM {
        return -EINVAL;
    }
    let p1 = pid2process(pid1 as usize);
    let p2 = pid2process(pid2 as usize);
    if p1.is_none() || p2.is_none() {
        return -ESRCH;
    }
    let p1 = p1.unwrap();
    let p2 = p2.unwrap();
    // 注意：pid1 == pid2 时两个 Arc 指向同一进程，不能同时 borrow
    let same_process = Arc::ptr_eq(&p1, &p2);
    if typ == KCMP_FILE {
        if same_process {
            let inner = p1.inner_exclusive_access();
            let fd1 = inner.fd_table.get(idx1).and_then(|o| o.as_ref());
            let fd2 = inner.fd_table.get(idx2).and_then(|o| o.as_ref());
            match (fd1, fd2) {
                (None, _) | (_, None) => -9,
                (Some(f1), Some(f2)) => if Arc::ptr_eq(f1, f2) { 0 } else { 1 },
            }
        } else {
            let inner1 = p1.inner_exclusive_access();
            let inner2 = p2.inner_exclusive_access();
            let fd1 = inner1.fd_table.get(idx1).and_then(|o| o.as_ref());
            let fd2 = inner2.fd_table.get(idx2).and_then(|o| o.as_ref());
            match (fd1, fd2) {
                (None, _) | (_, None) => -EFAULT,
                (Some(f1), Some(f2)) => if Arc::ptr_eq(f1, f2) { 0 } else { 1 },
            }
        }
    } else if typ == KCMP_VM {
        if same_process {
            0
        } else {
            let inner1 = p1.inner_exclusive_access();
            let inner2 = p2.inner_exclusive_access();
            let token1 = inner1.memory_set.token();
            let token2 = inner2.memory_set.token();
            if token1 == token2 { 0 } else if token1 < token2 { 1 } else { 2 }
        }
    } else if typ == KCMP_FS {
        if same_process {
            0
        } else {
            let inner1 = p1.inner_exclusive_access();
            let inner2 = p2.inner_exclusive_access();
            let cwd1 = &inner1.cwd;
            let cwd2 = &inner2.cwd;
            if (Arc::as_ptr(cwd1) as usize) < (Arc::as_ptr(cwd2) as usize) { 1 } else { 2 }
        }
    } else if typ == KCMP_IO {
        if same_process {
            0
        } else {
            let inner1 = p1.inner_exclusive_access();
            let inner2 = p2.inner_exclusive_access();
            let ioprio1 = inner1.ioprio;
            let ioprio2 = inner2.ioprio;
            if ioprio1 == ioprio2 { 0 } else if ioprio1 < ioprio2 { 1 } else { 2 }
        }
    } else if typ == KCMP_SYSVSEM {
        // 涉及信号量, 暂时stab
        if same_process {
            0
        } else {
            0
        }
    } else {
        -EINVAL
    }
}
/// bpf 系统调用：不支持完整 BPF 虚拟机，仅做命令分发
pub fn sys_bpf(cmd: usize, _attr: *const u8, _size: u32) -> isize {
    trace!("sys_bpf: Process {} cmd {}", current_process().getpid(), cmd);
    const BPF_MAP_CREATE: usize = 0;
    const BPF_MAP_LOOKUP_ELEM: usize = 1;
    const BPF_MAP_UPDATE_ELEM: usize = 2;
    const BPF_MAP_DELETE_ELEM: usize = 3;
    const BPF_MAP_GET_NEXT_KEY: usize = 4;
    const BPF_PROG_LOAD: usize = 5;
    match cmd {
        BPF_MAP_CREATE | BPF_PROG_LOAD => {
            let process = current_process();
            let mut inner = process.inner_exclusive_access();
            let new_fd =  match inner.alloc_fd() {
                Some(fd) => fd,
                None => return -EMFILE,
            };
            let stub: Arc<dyn File + Send + Sync> = Arc::new(DummyFile::new_readwrite());
            inner.fd_table[new_fd] = Some(stub);
            new_fd as isize
        }
        BPF_MAP_LOOKUP_ELEM | BPF_MAP_GET_NEXT_KEY => -ENOENT,
        BPF_MAP_UPDATE_ELEM | BPF_MAP_DELETE_ELEM => 0,
        _ => 0,
    }
}
/// pselect6 系统调用：同 select，但使用 timespec 超时 + 信号掩码
///
/// 参数：
/// - nfds: 三个 fd_set 中编号最大的 fd + 1
/// - readfds: 用户态读 fd_set，NULL 表示不关心
/// - writefds: 用户态写 fd_set，NULL 表示不关心
/// - exceptfds: 用户态异常 fd_set，NULL 表示不关心
/// - timeout: timespec 超时（NULL = 无限等待，当前仅非阻塞）
/// - sigmask: 信号掩码（未实现）
pub fn sys_pselect6(nfds: usize, readfds: *mut u8, writefds: *mut u8, exceptfds: *mut u8, timeout: *const TimeSpec, _sigmask: *const u8) -> isize {
    info!("sys_pselect6: process {} nfds {} readfds {} writefds {} exceptfds {}  timeout: {}", current_process().getpid(), nfds, readfds as usize, writefds as usize, exceptfds as usize, timeout as usize);
    if nfds == 0 {
        // pselect6(0, NULL, NULL, NULL, &timeout) = portable sleep
        if timeout.is_null() {
            return 0;
        }
        let token = current_user_token();
        {
            let process = current_process();
            let mut inner = process.inner_exclusive_access();
            if inner.memory_set.translated_byte_buffer(timeout as *const u8, core::mem::size_of::<TimeSpec>(), 0).is_empty() {
                return -EFAULT;
            }
        }
        let ts = translated_ref(token, timeout);
        if (ts.sec as isize) < 0 || (ts.nsec as isize) < 0 || ts.nsec >= 1_000_000_000 {
            return -EINVAL;
        }
        let us = ts.sec * 1_000_000 + ts.nsec / 1_000;
        let expire_us = get_time_us() + us;
        let task = current_task().unwrap();
        {
            let mut task_inner = task.inner_exclusive_access();
            task_inner.task_status = TaskStatus::Blocking;
            task_inner.needs_enqueue = false;
        }
        add_timer(expire_us, task);
        crate::task::block_current_and_run_next_if_blocking();
        return 0;
    }
    if (nfds as isize) < 0 {
        return -EINVAL;
    }
    let token = current_user_token();
    // fd_set 按 64-bit unsigned long 对齐，每个 word 覆盖 64 个 fd
    let set_bytes = ((nfds + 63) / 64) * 8;
    let process = current_process();
    let mut inner = process.inner_exclusive_access();
    let fd_count = inner.fd_table.len();
    drop(inner);
    let current_time = get_time_us() * 1000;
    let mut end_time = 0;
    if !timeout.is_null() {
        {
            let process_p6 = current_process();
            let mut inner_p6 = process_p6.inner_exclusive_access();
            if inner_p6.memory_set.translated_byte_buffer(timeout as *const u8, core::mem::size_of::<TimeSpec>(), 0).is_empty() {
                return -EFAULT;
            }
        }
        let spec = translated_ref(token, timeout);
        if spec.nsec >= 1_000_000_000 {
            return -EINVAL;
        }
        end_time = current_time + spec.sec * 1000000000 + spec.nsec;
    }
    {
        let process = current_process();
        let mut inner = process.inner_exclusive_access();
        for fd_set in [readfds, writefds] {
            if !fd_set.is_null()
                && inner.memory_set.translated_byte_buffer(fd_set, set_bytes, 0).is_empty()
            {
                return -EFAULT;
            }
        }
    }
    let mut selected_fds = Vec::new();
    for fd in 0..nfds {
        let byte_idx = fd / 8;
        let bit = 1u8 << (fd % 8);
        let mut events = 0i16;
        if !readfds.is_null() && *translated_ref(token, unsafe { readfds.add(byte_idx) } as *const u8) & bit != 0 {
            events |= 0x0001;
        }
        if !writefds.is_null() && *translated_ref(token, unsafe { writefds.add(byte_idx) } as *const u8) & bit != 0 {
            events |= 0x0004;
        }
        if events != 0 {
            selected_fds.push((fd, events));
        }
    }
    loop {
        let mut total_ready = 0;
        let mut read_res = None;
        let mut write_res = None;
        if !readfds.is_null() {
            if current_process().inner_exclusive_access().memory_set.translated_byte_buffer(readfds, 1, 0).is_empty() {
                return -EINVAL;
            }
            let (ready, raw) = fdset_check_local(readfds, nfds, set_bytes, fd_count, true);
            total_ready += ready;
            read_res = Some(raw);
        }
        if !writefds.is_null() {
            if current_process().inner_exclusive_access().memory_set.translated_byte_buffer(writefds, 1, 1).is_empty() {
                return -EINVAL;
            }
            let (ready, raw) = fdset_check_local(writefds, nfds, set_bytes, fd_count, false);
            total_ready += ready;
            write_res = Some(raw);
        }
        let is_timeout = if !timeout.is_null() {
            get_time_us() * 1000 >= end_time
        } else {
            false
        };
        if total_ready != 0 || is_timeout {
            if let Some(raw) = read_res { fdset_write_back(readfds, &raw); }
            if let Some(raw) = write_res { fdset_write_back(writefds, &raw); }
            // 这里假设没有异常 fd, 因此还是要写回 0
            let temp_raw = vec![0u8; set_bytes];
            fdset_write_back(exceptfds, &temp_raw);
            return total_ready as isize;
        }
        let task = current_task().unwrap();
        let files = collect_poll_files(&selected_fds);
        {
            let mut task_inner = task.inner_exclusive_access();
            task_inner.task_status = TaskStatus::Blocking;
            task_inner.needs_enqueue = false;
        }
        let all_sockets = register_poll_socket_waiters(&files, &task);
        if socket_poll_event_pending(&files) {
            wakeup_task(task.clone());
        }
        let deadline_us = if timeout.is_null() { None } else { Some(end_time / 1000) };
        let expire = match deadline_us {
            Some(deadline) if all_sockets => Some(deadline),
            Some(deadline) => Some(core::cmp::min(deadline, get_time_us() + 50_000)),
            None if all_sockets => None,
            None => Some(get_time_us() + 50_000),
        };
        if let Some(expire) = expire {
            add_timer(expire, task.clone());
        }
        block_current_and_run_next_if_blocking();
        if expire.is_some() {
            remove_timer(task.clone());
        }
        unregister_poll_socket_waiters(&files, &task);
        if current_task_has_interrupting_signal() {
            return -EINTR;
        }
    }
}

/// rseq — restartable sequences，通知内核用户态 rseq 区域
/// 当前不支持 rseq，返回 ENOSYS 让 glibc 禁用 rseq 并 fallback
pub fn sys_rseq(_rseq: *const u8, rseq_len: u32, flags: i32, _sig: u32) -> isize {
    info!("sys_rseq: rseq_len={}, flags={}", rseq_len, flags);
    if rseq_len != 32 {
        return -EINVAL;
    }
    if flags != 0 {
        return -EINVAL;
    }
    -ENOSYS
}
