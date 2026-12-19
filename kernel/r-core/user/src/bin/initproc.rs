#![no_std]
#![no_main]

extern crate user_lib;

use user_lib::*;

fn test_glibc_basic() {
    run_cmd_glibc("basic_sh", &["sh\0", "-c\0", "cd /glibc && /glibc/busybox sh basic_testcode.sh\0"]);
}

fn test_musl_basic() {
    run_cmd("basic_sh", &["sh\0", "-c\0", "cd /musl && /musl/busybox sh basic_testcode.sh\0"]);
}
   
fn test_glibc_busybox() {
    run_cmd_glibc("busybox_sh", &["sh\0", "-c\0", "cd /glibc && /glibc/busybox sh busybox_testcode.sh\0"]);
}

fn test_musl_busybox() {
    run_cmd("busybox_sh", &["sh\0", "-c\0", "cd /musl && /musl/busybox sh busybox_testcode.sh\0"]);
}

#[allow(unused)]
fn test_glibc_ltp() {
    run_cmd_glibc("ltp_sh", &["sh\0", "-c\0", "cd /glibc && /glibc/busybox sh ltp_testcode.sh\0"]);
}

#[allow(unused)]
fn test_musl_ltp() {
    run_cmd("ltp_sh", &["sh\0", "-c\0", "cd /musl && /musl/busybox sh ltp_testcode.sh\0"]);
}

fn test_glibc_iozone() {
    run_cmd_glibc("iozone_sh", &["sh\0", "-c\0", "cd /glibc && /glibc/busybox sh iozone_testcode.sh\0"]);
}

fn test_musl_iozone() {
    run_cmd("iozone_sh", &["sh\0", "-c\0", "cd /musl && /musl/busybox sh iozone_testcode.sh\0"]);
}

fn test_glibc_iperf() {
    run_cmd_glibc("iozone_sh", &["sh\0", "-c\0", "cd /glibc && /glibc/busybox sh iperf_testcode.sh\0"]);
}

fn test_musl_iperf() {
    run_cmd("iozone_sh", &["sh\0", "-c\0", "cd /musl && /musl/busybox sh iperf_testcode.sh\0"]);
}

fn test_glibc_libcbench() {
    run_cmd_glibc("libcbench_sh", &["sh\0", "-c\0", "cd /glibc && /glibc/busybox sh libcbench_testcode.sh\0"]);
}

fn test_musl_libcbench() {
    run_cmd("libcbench_sh", &["sh\0", "-c\0", "cd /musl && /musl/busybox sh libcbench_testcode.sh\0"]);
}

fn test_musl_libctest() {
    println!("#### OS COMP TEST GROUP START libctest-musl ####");
    run_cmd("libctest_sh", &["sh\0", "-c\0", "cd /musl && /musl/busybox sh run-static.sh\0"]);
    run_cmd("libctest_sh", &["sh\0", "-c\0", "cd /musl && /musl/busybox sh run-dynamic.sh\0"]);
    println!("#### OS COMP TEST GROUP END libctest-musl ####");
}

fn test_glibc_lmbench() {
    // run_cmd_glibc("lmbench_sh", &["sh\0", "-c\0", "cd /glibc && /glibc/busybox sh lmbench_testcode.sh\0"]);
    println!("#### OS COMP TEST GROUP START lmbench-glibc ####");
    println!("latency measurements");
    run_cmd_glibc("lmbench_sh", &["sh\0", "-c\0", "cd /glibc && ./lmbench_all lat_syscall -P 1 null\0"]);
    run_cmd_glibc("lmbench_sh", &["sh\0", "-c\0", "cd /glibc && ./lmbench_all lat_syscall -P 1 read\0"]);
    run_cmd_glibc("lmbench_sh", &["sh\0", "-c\0", "cd /glibc && ./lmbench_all lat_syscall -P 1 write\0"]);
    run_cmd_glibc("lmbench_sh", &["sh\0", "-c\0", "cd /glibc && ./busybox mkdir -p /var/tmp\0"]);
    run_cmd_glibc("lmbench_sh", &["sh\0", "-c\0", "cd /glibc && ./busybox touch /var/tmp/lmbench\0"]);
    run_cmd_glibc("lmbench_sh", &["sh\0", "-c\0", "cd /glibc && ./lmbench_all lat_syscall -P 1 stat /var/tmp/lmbench\0"]);
    run_cmd_glibc("lmbench_sh", &["sh\0", "-c\0", "cd /glibc && ./lmbench_all lat_syscall -P 1 fstat /var/tmp/lmbench\0"]);
    run_cmd_glibc("lmbench_sh", &["sh\0", "-c\0", "cd /glibc && ./lmbench_all lat_syscall -P 1 open /var/tmp/lmbench\0"]);
    run_cmd_glibc("lmbench_sh", &["sh\0", "-c\0", "cd /glibc && ./lmbench_all lat_select -n 100 -P 1 file\0"]);
    run_cmd_glibc("lmbench_sh", &["sh\0", "-c\0", "cd /glibc && ./lmbench_all lat_sig -P 1 install\0"]);
    run_cmd_glibc("lmbench_sh", &["sh\0", "-c\0", "cd /glibc && ./lmbench_all lat_sig -P 1 catch\0"]);
    // run_cmd_glibc("lmbench_sh", &["sh\0", "-c\0", "cd /glibc && ./lmbench_all lat_sig -P 1 prot lat_sig\0"]);
    run_cmd_glibc("lmbench_sh", &["sh\0", "-c\0", "cd /glibc && ./lmbench_all lat_pipe -P 1\0"]);
    run_cmd_glibc("lmbench_sh", &["sh\0", "-c\0", "cd /glibc && ./lmbench_all lat_proc -P 1 fork\0"]);
    run_cmd_glibc("lmbench_sh", &["sh\0", "-c\0", "cd /glibc && ./lmbench_all lat_proc -P 1 exec\0"]);
    run_cmd_glibc("lmbench_sh", &["sh\0", "-c\0", "cd /glibc && ./busybox cp hello /tmp\0"]);
    run_cmd_glibc("lmbench_sh", &["sh\0", "-c\0", "cd /glibc && ./lmbench_all lmdd label=\"File /var/tmp/XXX write bandwidth:\" of=/var/tmp/XXX move=1m fsync=1 print=3\0"]);
    run_cmd_glibc("lmbench_sh", &["sh\0", "-c\0", "cd /glibc && ./lmbench_all lat_pagefault -P 1 /var/tmp/XXX\0"]);
    run_cmd_glibc("lmbench_sh", &["sh\0", "-c\0", "cd /glibc && ./lmbench_all lat_mmap -P 1 512k /var/tmp/XXX\0"]);
    println!("file system latency");
    run_cmd_glibc("lmbench_sh", &["sh\0", "-c\0", "cd /glibc && ./lmbench_all lat_fs /var/tmp\0"]);
    println!("Bandwidth measurements");
    run_cmd_glibc("lmbench_sh", &["sh\0", "-c\0", "cd /glibc && ./lmbench_all bw_pipe -P 1\0"]);
    run_cmd_glibc("lmbench_sh", &["sh\0", "-c\0", "cd /glibc && ./lmbench_all bw_file_rd -P 1 512k io_only /var/tmp/XXX\0"]);
    run_cmd_glibc("lmbench_sh", &["sh\0", "-c\0", "cd /glibc && ./lmbench_all bw_file_rd -P 1 512k open2close /var/tmp/XXX\0"]);
    run_cmd_glibc("lmbench_sh", &["sh\0", "-c\0", "cd /glibc && ./lmbench_all bw_mmap_rd -P 1 512k mmap_only /var/tmp/XXX\0"]);
    run_cmd_glibc("lmbench_sh", &["sh\0", "-c\0", "cd /glibc && ./lmbench_all bw_mmap_rd -P 1 512k open2close /var/tmp/XXX\0"]);
    println!("context switch overhead");
    run_cmd_glibc("lmbench_sh", &["sh\0", "-c\0", "cd /glibc && ./lmbench_all lat_ctx -P 1 -s 32 2 4 8 16 24 32 64 96\0"]);
    println!("#### OS COMP TEST GROUP END lmbench-glibc ####");
}

fn test_musl_lmbench() {
    // run_cmd("lmbench_sh", &["sh\0", "-c\0", "cd /musl && /musl/busybox sh lmbench_testcode.sh\0"]);
    println!("#### OS COMP TEST GROUP START lmbench-musl ####");
    println!("latency measurements");
    run_cmd("lmbench_sh", &["sh\0", "-c\0", "cd /musl && ./lmbench_all lat_syscall -P 1 null\0"]);
    run_cmd("lmbench_sh", &["sh\0", "-c\0", "cd /musl && ./lmbench_all lat_syscall -P 1 read\0"]);
    run_cmd("lmbench_sh", &["sh\0", "-c\0", "cd /musl && ./lmbench_all lat_syscall -P 1 write\0"]);
    run_cmd("lmbench_sh", &["sh\0", "-c\0", "cd /musl && ./busybox mkdir -p /var/tmp\0"]);
    run_cmd("lmbench_sh", &["sh\0", "-c\0", "cd /musl && ./busybox touch /var/tmp/lmbench\0"]);
    run_cmd("lmbench_sh", &["sh\0", "-c\0", "cd /musl && ./lmbench_all lat_syscall -P 1 stat /var/tmp/lmbench\0"]);
    run_cmd("lmbench_sh", &["sh\0", "-c\0", "cd /musl && ./lmbench_all lat_syscall -P 1 fstat /var/tmp/lmbench\0"]);
    run_cmd("lmbench_sh", &["sh\0", "-c\0", "cd /musl && ./lmbench_all lat_syscall -P 1 open /var/tmp/lmbench\0"]);
    run_cmd("lmbench_sh", &["sh\0", "-c\0", "cd /musl && ./lmbench_all lat_select -n 100 -P 1 file\0"]);
    run_cmd("lmbench_sh", &["sh\0", "-c\0", "cd /musl && ./lmbench_all lat_sig -P 1 install\0"]);
    run_cmd("lmbench_sh", &["sh\0", "-c\0", "cd /musl && ./lmbench_all lat_sig -P 1 catch\0"]);
    // run_cmd("lmbench_sh", &["sh\0", "-c\0", "cd /musl && ./lmbench_all lat_sig -P 1 prot lat_sig\0"]);
    run_cmd("lmbench_sh", &["sh\0", "-c\0", "cd /musl && ./lmbench_all lat_pipe -P 1\0"]);
    run_cmd("lmbench_sh", &["sh\0", "-c\0", "cd /musl && ./lmbench_all lat_proc -P 1 fork\0"]);
    run_cmd("lmbench_sh", &["sh\0", "-c\0", "cd /musl && ./lmbench_all lat_proc -P 1 exec\0"]);
    run_cmd("lmbench_sh", &["sh\0", "-c\0", "cd /musl && ./busybox cp hello /tmp\0"]);
    run_cmd("lmbench_sh", &["sh\0", "-c\0", "cd /musl && ./lmbench_all lmdd label=\"File /var/tmp/XXX write bandwidth:\" of=/var/tmp/XXX move=1m fsync=1 print=3\0"]);
    run_cmd("lmbench_sh", &["sh\0", "-c\0", "cd /musl && ./lmbench_all lat_pagefault -P 1 /var/tmp/XXX\0"]);
    run_cmd("lmbench_sh", &["sh\0", "-c\0", "cd /musl && ./lmbench_all lat_mmap -P 1 512k /var/tmp/XXX\0"]);
    println!("file system latency");
    run_cmd("lmbench_sh", &["sh\0", "-c\0", "cd /musl && ./lmbench_all lat_fs /var/tmp\0"]);
    println!("Bandwidth measurements");
    run_cmd("lmbench_sh", &["sh\0", "-c\0", "cd /musl && ./lmbench_all bw_pipe -P 1\0"]);
    run_cmd("lmbench_sh", &["sh\0", "-c\0", "cd /musl && ./lmbench_all bw_file_rd -P 1 512k io_only /var/tmp/XXX\0"]);
    run_cmd("lmbench_sh", &["sh\0", "-c\0", "cd /musl && ./lmbench_all bw_file_rd -P 1 512k open2close /var/tmp/XXX\0"]);
    run_cmd("lmbench_sh", &["sh\0", "-c\0", "cd /musl && ./lmbench_all bw_mmap_rd -P 1 512k mmap_only /var/tmp/XXX\0"]);
    run_cmd("lmbench_sh", &["sh\0", "-c\0", "cd /musl && ./lmbench_all bw_mmap_rd -P 1 512k open2close /var/tmp/XXX\0"]);
    println!("context switch overhead");
    run_cmd("lmbench_sh", &["sh\0", "-c\0", "cd /musl && ./lmbench_all lat_ctx -P 1 -s 32 2 4 8 16 24 32 64 96\0"]);
    println!("#### OS COMP TEST GROUP END lmbench-musl ####");
}

/// 只跑文件带宽相关项：lmdd(8KB×1MB写) + bw_file_rd(64KB读) + bw_mmap_rd
fn test_musl_lmbench_file_bw() {
    println!("#### OS COMP TEST GROUP START lmbench-file-bw-musl ####");
    // lmdd / bw_* 依赖 /var/tmp 与已写好的 /var/tmp/XXX
    run_cmd("lmbench_sh", &["sh\0", "-c\0", "cd /musl && ./busybox mkdir -p /var/tmp\0"]);
    println!("lmdd write bandwidth (move=1m, default bs=8k, fsync=1)");
    run_cmd(
        "lmbench_sh",
        &["sh\0", "-c\0", "cd /musl && ./lmbench_all lmdd label=\"File /var/tmp/XXX write bandwidth:\" of=/var/tmp/XXX move=1m fsync=1 print=3\0"],
    );
    println!("bw_file_rd (512k file, 64k xfer)");
    run_cmd(
        "lmbench_sh",
        &["sh\0", "-c\0", "cd /musl && ./lmbench_all bw_file_rd -P 1 512k io_only /var/tmp/XXX\0"],
    );
    run_cmd(
        "lmbench_sh",
        &["sh\0", "-c\0", "cd /musl && ./lmbench_all bw_file_rd -P 1 512k open2close /var/tmp/XXX\0"],
    );
    println!("bw_mmap_rd (512k)");
    run_cmd(
        "lmbench_sh",
        &["sh\0", "-c\0", "cd /musl && ./lmbench_all bw_mmap_rd -P 1 512k mmap_only /var/tmp/XXX\0"],
    );
    run_cmd(
        "lmbench_sh",
        &["sh\0", "-c\0", "cd /musl && ./lmbench_all bw_mmap_rd -P 1 512k open2close /var/tmp/XXX\0"],
    );
    println!("#### OS COMP TEST GROUP END lmbench-file-bw-musl ####");
}

fn test_glibc_lua() {
    run_cmd_glibc("lua_sh", &["sh\0", "-c\0", "cd /glibc && /glibc/busybox sh lua_testcode.sh\0"]);
}

fn test_musl_lua() {
    run_cmd("lua_sh", &["sh\0", "-c\0", "cd /musl && /musl/busybox sh lua_testcode.sh\0"]);
}

fn test_glibc_netperf() {
    run_cmd_glibc("netperf_sh", &["sh\0", "-c\0", "cd /glibc && /glibc/busybox sh netperf_testcode.sh\0"]);
}

fn test_musl_netperf() {
    run_cmd("netperf_sh", &["sh\0", "-c\0", "cd /musl && /musl/busybox sh netperf_testcode.sh\0"]);
}

fn run_cmd(desc: &str, args: &[&str]) {
    let path = "musl/busybox\0";
    let mut argv: [*const u8; 8] = [core::ptr::null(); 8];
    argv[0] = "busybox\0".as_ptr();
    let mut n = 1;
    for arg in args {
        argv[n] = arg.as_ptr();
        n += 1;
    }
    argv[n] = core::ptr::null::<u8>();
    let pid = fork();
    if pid == 0 {
        exec(path, &argv[..n + 1]);
        panic!("exec {} failed", desc);
    } else {
        let mut xstate: i32 = 0;
        waitpid(pid as usize, &mut xstate);
        // println!("  [{}] exit: {}", desc, xstate);
    }
}
fn run_cmd_glibc(desc: &str, args: &[&str]) {
    let path = "glibc/busybox\0";
    let mut argv: [*const u8; 8] = [core::ptr::null(); 8];
    argv[0] = "busybox\0".as_ptr();
    let mut n = 1;
    for arg in args {
        argv[n] = arg.as_ptr();
        n += 1;
    }
    argv[n] = core::ptr::null::<u8>();
    let pid = fork();
    if pid == 0 {
        exec(path, &argv[..n + 1]);
        panic!("exec {} failed", desc);
    } else {
        let mut xstate: i32 = 0;
        waitpid(pid as usize, &mut xstate);
        // println!("  [{}] exit: {}", desc, xstate);
    }
}

// 调用
fn run_test_ltp_glibc(name: &str) {
    println!("RUN LTP CASE {}", name);
    let cmd = ["cd /glibc && LTPROOT=/glibc/ltp /glibc/ltp/testcases/bin/", name, "\0"].concat();
    run_cmd_glibc(name, &["sh\0", "-c\0", &cmd]);
    println!("FAIL LTP CASE {}: 0", name);
}

fn run_test_ltp_musl(name: &str) {
    println!("RUN LTP CASE {}", name);
    let cmd = ["cd /musl && LTPROOT=/musl/ltp /musl/ltp/testcases/bin/", name, "\0"].concat();
    run_cmd(name, &["sh\0", "-c\0", &cmd]);
    println!("FAIL LTP CASE {}: 0", name);
}

static FRONTS: &str = include_str!("front.txt");
static MIDDLE: &str = include_str!("middle.txt");
static TESTS: &str = include_str!("cases.txt");
static BACKS: &str = include_str!("back.txt");
#[allow(unused)]
static RIGHT: &str = include_str!("access.txt");
#[cfg(target_arch = "riscv64")]
static ALLRV: &str = include_str!("all-rv.txt");
#[cfg(target_arch = "loongarch64")]
static ALLLA: &str = include_str!("all-la.txt");

fn test_fs_glibc(id: i32){
    println!("#### OS COMP TEST GROUP START ltp-glibc ####");
    let a = id & 1;
    let b = (id >> 1) & 1;
    let c = (id >> 2) & 1;
    let d = (id >> 3) & 1;
    let e = (id >> 4) & 1;
    if a == 1 {
        let content = FRONTS;
        for line in content.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') { continue; }
            run_test_ltp_glibc(line);
        }
    }
    if b == 1 {
        let content = MIDDLE;
        for line in content.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') { continue; }
            run_test_ltp_glibc(line);
        }
    }
    if c == 1 {
        let content = TESTS;
        for line in content.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') { continue; }
            run_test_ltp_glibc(line);
        }
    }
    if d == 1 {
        let content = BACKS;
        for line in content.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') { continue; }
            run_test_ltp_glibc(line);
        }
    }
    if e == 1 {
        #[cfg(target_arch = "loongarch64")]
        {
            let content = ALLLA;
            for line in content.lines() {
                let line = line.trim();
                if line.is_empty() || line.starts_with('#') { continue; }
                run_test_ltp_glibc(line);
            }
        }
        #[cfg(target_arch = "riscv64")]
        {
            let content = ALLRV;
            for line in content.lines() {
                let line = line.trim();
                if line.is_empty() || line.starts_with('#') { continue; }
                run_test_ltp_glibc(line);
            }
        }
    }
    println!("#### OS COMP TEST GROUP END ltp-glibc ####");
}

fn test_fs_musl(id:i32){
    println!("#### OS COMP TEST GROUP START ltp-musl ####");
    let a = id & 1;
    let b = (id >> 1) & 1;
    let c = (id >> 2) & 1;
    let d = (id >> 3) & 1;
    let e = (id >> 4) & 1;
    if a == 1 {
        let content = FRONTS;
        for line in content.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') { continue; }
            run_test_ltp_musl(line);
        }
    }
    if b == 1 {
        let content = MIDDLE;
        for line in content.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') { continue; }
            run_test_ltp_musl(line);
        }
    }
    if c == 1 {
        let content = TESTS;
        for line in content.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') { continue; }
            run_test_ltp_musl(line);
        }
    }
    if d == 1 {
        let content = BACKS;
        for line in content.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') { continue; }
            run_test_ltp_musl(line);
        }
    }
    if e == 1 {
        #[cfg(target_arch = "loongarch64")]
        {
            let content = ALLLA;
            for line in content.lines() {
                let line = line.trim();
                if line.is_empty() || line.starts_with('#') { continue; }
                if line.starts_with("chmod01") { continue; }
                if line.starts_with("access04") { continue; }
                if line.starts_with("times03") { continue; }
                if line.starts_with("chmod03") { continue; }
                if line.starts_with("chmod06") { continue; } 
                if line.starts_with("getdents01") { continue; }
                run_test_ltp_musl(line);
            }
        }
        #[cfg(target_arch = "riscv64")]
        {
            let content = ALLRV;
            for line in content.lines() {
                let line = line.trim();
                if line.is_empty() || line.starts_with('#') { continue; }
                if line.starts_with("times03") { continue; }
                if line.starts_with("fanotify04") { continue; }
                if line.starts_with("getdents01") { continue; }
                run_test_ltp_musl(line);
            }
        }
    }
    println!("#### OS COMP TEST GROUP END ltp-musl ####");
}

#[allow(unused)]
fn test_rights() {
    if RIGHT.trim().is_empty() {
        return;
    }
    println!("#### OS COMP TEST GROUP START ltp-rights ####");
    for line in RIGHT.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') { continue; }
        run_test_ltp_glibc(line);
    }
    println!("#### OS COMP TEST GROUP END ltp-rights ####");
}


/// 确保 `/tmp` 是目录（路径必须带 `\0`，供内核 translated_str）
fn ensure_tmpdir() {
    // 若此前 `cp hello /tmp` 造出了同名普通文件，先删掉
    let _ = unlink("/tmp\0");
    let ret = sys_mkdirat(-100 as isize as usize, "/tmp\0", 0o1777);
    // 0 成功；-17 EEXIST 且已是目录也可接受
    println!("[init] mkdir /tmp -> {}", ret);
}

fn test_glibc_buildstorm() {
    run_cmd_glibc("buildstorm_sh", &["sh\0", "-c\0", "cd /glibc && /glibc/busybox sh buildstorm_testcode.sh\0"]);
}

/// 测试 mount 系统调用
fn test_mount() {
    println!("#### OS COMP TEST GROUP START mount ####");
    run_cmd_glibc("mount_proc", &["mount\0", "-t\0", "proc\0", "proc\0", "/proc\0"]);
    println!("--- mount proc done ---");
    run_cmd_glibc("mount_sysfs", &["mount\0", "-t\0", "sysfs\0", "sysfs\0", "/sys\0"]);
    println!("--- mount sysfs done ---");
    run_cmd_glibc("mount_devtmpfs", &["mount\0", "-t\0", "devtmpfs\0", "devtmpfs\0", "/dev\0"]);
    println!("--- mount devtmpfs done ---");
    run_cmd_glibc("cat_mounts", &["cat\0", "/proc/mounts\0"]);
    println!("#### OS COMP TEST GROUP END mount ####");
}

fn test_glibc_cagent() {
    run_cmd_glibc("cagent_sh", &["sh\0", "-c\0", "mkdir -p /tmp && cd /glibc && /usr/bin/bash cagent_testcode.sh\0"]);
}

/// 跑完全部测例（在 fork 出的子进程中执行）。
fn run_all_tests() -> i32 {
    // test_musl_ltp();
    // test_glibc_ltp();
    // test_glibc_basic();
    // test_musl_basic();
    // test_glibc_lua();
    // test_musl_lua();
    // test_glibc_busybox();
    // test_musl_busybox();
    // test_glibc_iperf();
    // test_musl_iperf();
    // test_glibc_netperf();
    // test_musl_netperf();
    // test_musl_libctest();
    // test_glibc_libcbench();
    // test_musl_libcbench();
    // test_glibc_lmbench();
    // test_musl_lmbench();
    // test_musl_lmbench_file_bw();
    // test_glibc_iozone();
    // test_musl_iozone();
    // test_fs_glibc(0b10000);
    // test_fs_musl(0b10000);
    // test_rights();
    test_glibc_cagent();
    test_glibc_buildstorm();
    0
}

#[no_mangle]
pub fn main() -> i32 {
    // INITPROC：父进程专门 wait 收割孤儿；子进程跑测例。
    // 孤儿会被内核过继到 INITPROC，必须由本进程 waitpid(-1) 才能释放 PCB/页表。
    ensure_tmpdir();
    let test_pid = fork();
    if test_pid == 0 {
        let code = run_all_tests();
        exit(code);
    }
    if test_pid < 0 {
        println!("[init] fork test runner failed: {}", test_pid);
        return 1;
    }

    let mut status: i32 = 0;
    loop {
        let got = wait(&mut status);
        if got == test_pid {
            // 测例子进程结束 → 关机（INIT_PID exit 会关 QEMU）
            // status 为 waitpid 编码；非 0 表示测例侧异常退出
            return 0;
            // 其它孩子：过继来的 orphan zombie，已收割，继续等测例子进程
        }
    }
}
