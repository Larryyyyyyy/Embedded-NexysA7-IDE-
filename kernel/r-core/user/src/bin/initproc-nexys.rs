#![no_std]
#![no_main]

extern crate alloc;
extern crate user_lib;

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use user_lib::*;

const AT_FDCWD: usize = (-100isize) as usize;
const AT_REMOVEDIR: usize = 0x200;

const SYS_GETCWD: usize = 17;
const SYS_DUP3: usize = 24;
const SYS_GETDENTS64: usize = 61;
const SYS_FSTATAT: usize = 79;
const SYS_UNAME: usize = 160;
const SYS_SOCKET: usize = 198;
const SYS_BIND: usize = 200;
const SYS_LISTEN: usize = 201;
const SYS_ACCEPT: usize = 202;
const SYS_SETSOCKOPT: usize = 208;
const STDERR: usize = 2;
const WNOHANG: usize = 1;
const SIGKILL: usize = 9;
const PROT_RW: usize = 0x1 | 0x2;
const MAP_PRIVATE_ANON: usize = 0x02 | 0x20;
const EXPLORER_ARENA_SIZE: usize = 256 * 1024;
const EXPLORER_HTML: &str = include_str!("explorer_ui.html");

const O_RDONLY: u32 = 0;
const O_WRONLY: u32 = 1;
const O_CREAT: u32 = 1 << 6;
const O_TRUNC: u32 = 1 << 9;
const O_APPEND: u32 = 1 << 10;

const S_IFMT: u32 = 0o170000;
const S_IFDIR: u32 = 0o040000;
const S_IFREG: u32 = 0o100000;

const MAX_LINE_LEN: usize = 512;
const BUSYBOX_PATHS: [&str; 3] = ["/busybox", "/musl/busybox", "/glibc/busybox"];

/// Linux `struct stat` layout matching `r-core/os/src/fs/mod.rs`.
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct LinuxStat {
    dev: u64,
    inode: u64,
    mode: u32,
    nlink: u32,
    uid: u32,
    gid: u32,
    rdev: u64,
    __pad: u64,
    size: u64,
    blksize: i32,
    __pad2: i32,
    blocks: i64,
    atime_sec: i64,
    atime_nsec: i64,
    mtime_sec: i64,
    mtime_nsec: i64,
    ctime_sec: i64,
    ctime_nsec: i64,
    __unused: [u32; 2],
}

/// Linux `struct utsname` layout matching `r-core/os/src/task/mod.rs`.
#[repr(C)]
#[derive(Clone, Copy)]
struct LinuxUtsName {
    sysname: [u8; 65],
    nodename: [u8; 65],
    release: [u8; 65],
    version: [u8; 65],
    machine: [u8; 65],
    domainname: [u8; 65],
}

impl Default for LinuxUtsName {
    fn default() -> Self {
        Self {
            sysname: [0; 65],
            nodename: [0; 65],
            release: [0; 65],
            version: [0; 65],
            machine: [0; 65],
            domainname: [0; 65],
        }
    }
}

struct CommandStage {
    args: Vec<String>,
    stdin_file: Option<String>,
    stdout_file: Option<(String, bool)>,
}

enum ShellFlow {
    Continue(i32),
    Exit(i32),
}

struct ShellState {
    envs: Vec<(String, String)>,
    last_status: i32,
    last_was_cr: bool,
}

impl ShellState {
    fn new() -> Self {
        let mut envs = Vec::new();
        envs.push((
            String::from("PATH"),
            String::from("/:/bin:/usr/bin:/usr/local/bin:/musl:/glibc"),
        ));
        envs.push((String::from("HOME"), String::from("/")));
        envs.push((String::from("TERM"), String::from("vt100")));
        envs.push((String::from("SHELL"), String::from("/bin/sh")));
        Self {
            envs,
            last_status: 0,
            last_was_cr: false,
        }
    }

    fn get_env(&self, key: &str) -> Option<&str> {
        self.envs
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    }

    fn set_env(&mut self, key: &str, val: &str) {
        if key.is_empty() {
            return;
        }
        if let Some((_, existing)) = self.envs.iter_mut().find(|(k, _)| k == key) {
            *existing = String::from(val);
        } else {
            self.envs.push((String::from(key), String::from(val)));
        }
    }

    fn unset_env(&mut self, key: &str) {
        self.envs.retain(|(k, _)| k != key);
    }

    fn path_dirs(&self) -> Vec<&str> {
        self.get_env("PATH")
            .unwrap_or("/:/bin:/usr/bin:/usr/local/bin")
            .split(':')
            .filter(|s| !s.is_empty())
            .collect()
    }
}

fn cstr_bytes(s: &str) -> Vec<u8> {
    let mut v = Vec::with_capacity(s.len() + 1);
    v.extend_from_slice(s.as_bytes());
    v.push(0);
    v
}

fn c_bytes_to_str(bytes: &[u8]) -> &str {
    let len = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    core::str::from_utf8(&bytes[..len]).unwrap_or("")
}

fn sh_open(path: &str, flags: u32, mode: u32) -> isize {
    let cpath = cstr_bytes(path);
    syscall6(
        SYSCALL_OPENAT,
        [
            AT_FDCWD,
            cpath.as_ptr() as usize,
            flags as usize,
            mode as usize,
            0,
            0,
        ],
    )
}

fn sh_close(fd: isize) {
    if fd >= 0 {
        let _ = syscall(SYSCALL_CLOSE, [fd as usize, 0, 0]);
    }
}

fn sh_dup2(old_fd: usize, new_fd: usize) -> isize {
    if old_fd == new_fd {
        0
    } else {
        syscall(SYS_DUP3, [old_fd, new_fd, 0])
    }
}

fn sh_pipe() -> Result<(usize, usize), isize> {
    let mut fds = [0u32; 2];
    let ret = syscall(SYSCALL_PIPE, [fds.as_mut_ptr() as usize, 0, 0]);
    if ret < 0 {
        Err(ret)
    } else {
        Ok((fds[0] as usize, fds[1] as usize))
    }
}

fn sh_getcwd() -> String {
    let mut buf = [0u8; 256];
    let ret = syscall(SYS_GETCWD, [buf.as_mut_ptr() as usize, buf.len(), 0]);
    if ret > 0 {
        String::from(c_bytes_to_str(&buf))
    } else {
        String::from("/")
    }
}

fn sh_chdir(path: &str) -> isize {
    let cpath = cstr_bytes(path);
    syscall(SYSCALL_CHDIR, [cpath.as_ptr() as usize, 0, 0])
}

fn sh_mkdir(path: &str) -> isize {
    let cpath = cstr_bytes(path);
    syscall(SYSCALL_MKDIRAT, [AT_FDCWD, cpath.as_ptr() as usize, 0o755])
}

fn sh_unlink(path: &str, remove_dir: bool) -> isize {
    let cpath = cstr_bytes(path);
    let flags = if remove_dir { AT_REMOVEDIR } else { 0 };
    syscall(SYSCALL_UNLINKAT, [AT_FDCWD, cpath.as_ptr() as usize, flags])
}

fn sh_fstatat(path: &str) -> Result<LinuxStat, isize> {
    let cpath = cstr_bytes(path);
    let mut st = LinuxStat::default();
    let ret = syscall6(
        SYS_FSTATAT,
        [
            AT_FDCWD,
            cpath.as_ptr() as usize,
            &mut st as *mut LinuxStat as usize,
            0,
            0,
            0,
        ],
    );
    if ret < 0 {
        Err(ret)
    } else {
        Ok(st)
    }
}

fn file_is_regular(path: &str) -> bool {
    match sh_fstatat(path) {
        Ok(st) => (st.mode & S_IFMT) == S_IFREG,
        Err(_) => false,
    }
}

fn find_busybox() -> Option<&'static str> {
    for &candidate in &BUSYBOX_PATHS {
        if file_is_regular(candidate) {
            return Some(candidate);
        }
    }
    None
}

fn decode_wait_status(raw: i32) -> i32 {
    let sig = raw & 0x7f;
    if sig == 0 {
        (raw >> 8) & 0xff
    } else {
        128 + sig
    }
}

fn write_all_stdout(data: &[u8]) {
    flush();
    let mut offset = 0usize;
    while offset < data.len() {
        let written = syscall(
            SYSCALL_WRITE,
            [STDOUT, data[offset..].as_ptr() as usize, data.len() - offset],
        );
        if written <= 0 {
            break;
        }
        offset += written as usize;
    }
}

fn print_prompt(cwd: &str) {
    print!("nexys:{}$ ", cwd);
    flush();
}

fn read_line(state: &mut ShellState) -> Option<String> {
    let mut line = Vec::<u8>::new();
    let mut ch = [0u8; 1];
    loop {
        let n = syscall(SYSCALL_READ, [STDIN, ch.as_mut_ptr() as usize, 1]);
        if n <= 0 {
            continue;
        }
        let b = ch[0];
        if b == b'\n' && state.last_was_cr {
            state.last_was_cr = false;
            continue;
        }
        state.last_was_cr = b == b'\r';

        match b {
            b'\r' | b'\n' => {
                print!("\n");
                flush();
                break;
            }
            0x03 => {
                print!("^C\n");
                flush();
                return Some(String::new());
            }
            0x04 => {
                if line.is_empty() {
                    print!("exit\n");
                    flush();
                    return None;
                }
            }
            0x08 | 0x7f => {
                if line.pop().is_some() {
                    print!("\x08 \x08");
                    flush();
                }
            }
            0x20..=0x7e => {
                if line.len() < MAX_LINE_LEN {
                    line.push(b);
                    let one = [b];
                    write_all_stdout(&one);
                }
            }
            _ => {}
        }
    }
    Some(String::from_utf8_lossy(&line).into_owned())
}

fn expand_var_token(src: &str, state: &ShellState) -> String {
    let bytes = src.as_bytes();
    let mut out = String::new();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'$' {
            i += 1;
            if i < bytes.len() && bytes[i] == b'?' {
                out.push_str(&format!("{}", state.last_status));
                i += 1;
            } else {
                let start = i;
                while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                    i += 1;
                }
                if i > start {
                    if let Ok(name) = core::str::from_utf8(&bytes[start..i]) {
                        if let Some(val) = state.get_env(name) {
                            out.push_str(val);
                        }
                    }
                } else {
                    out.push('$');
                }
            }
        } else {
            out.push(bytes[i] as char);
            i += 1;
        }
    }
    out
}

#[derive(PartialEq, Eq)]
enum Tok {
    Word(String),
    Pipe,
    Semi,
    RedirIn,
    RedirOut,
    RedirAppend,
}

fn tokenize(line: &str, state: &ShellState) -> Result<Vec<Tok>, &'static str> {
    let bytes = line.as_bytes();
    let mut tokens = Vec::new();
    let mut i = 0usize;

    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() || bytes[i] == b'#' {
            break;
        }
        match bytes[i] {
            b'|' => {
                tokens.push(Tok::Pipe);
                i += 1;
            }
            b';' => {
                tokens.push(Tok::Semi);
                i += 1;
            }
            b'<' => {
                tokens.push(Tok::RedirIn);
                i += 1;
            }
            b'>' => {
                if i + 1 < bytes.len() && bytes[i + 1] == b'>' {
                    tokens.push(Tok::RedirAppend);
                    i += 2;
                } else {
                    tokens.push(Tok::RedirOut);
                    i += 1;
                }
            }
            _ => {
                let mut word = String::new();
                while i < bytes.len() {
                    let b = bytes[i];
                    if b.is_ascii_whitespace() || matches!(b, b'|' | b';' | b'<' | b'>') {
                        break;
                    }
                    if b == b'\'' {
                        i += 1;
                        while i < bytes.len() && bytes[i] != b'\'' {
                            word.push(bytes[i] as char);
                            i += 1;
                        }
                        if i >= bytes.len() {
                            return Err("unterminated single quote");
                        }
                        i += 1;
                    } else if b == b'"' {
                        i += 1;
                        let mut raw = String::new();
                        while i < bytes.len() && bytes[i] != b'"' {
                            if bytes[i] == b'\\' && i + 1 < bytes.len() {
                                i += 1;
                            }
                            raw.push(bytes[i] as char);
                            i += 1;
                        }
                        if i >= bytes.len() {
                            return Err("unterminated double quote");
                        }
                        i += 1;
                        word.push_str(&expand_var_token(&raw, state));
                    } else if b == b'\\' && i + 1 < bytes.len() {
                        i += 1;
                        word.push(bytes[i] as char);
                        i += 1;
                    } else {
                        let start = i;
                        while i < bytes.len()
                            && !bytes[i].is_ascii_whitespace()
                            && !matches!(bytes[i], b'|' | b';' | b'<' | b'>' | b'\'' | b'"' | b'\\')
                        {
                            i += 1;
                        }
                        if let Ok(seg) = core::str::from_utf8(&bytes[start..i]) {
                            word.push_str(&expand_var_token(seg, state));
                        }
                    }
                }
                tokens.push(Tok::Word(word));
            }
        }
    }
    Ok(tokens)
}

fn split_commands(tokens: Vec<Tok>) -> Result<Vec<Vec<CommandStage>>, &'static str> {
    let mut commands = Vec::new();
    let mut stages = Vec::new();
    let mut cur = CommandStage {
        args: Vec::new(),
        stdin_file: None,
        stdout_file: None,
    };

    let mut idx = 0usize;
    while idx < tokens.len() {
        match &tokens[idx] {
            Tok::Word(w) => {
                cur.args.push(w.clone());
                idx += 1;
            }
            Tok::RedirIn => {
                idx += 1;
                let Some(Tok::Word(path)) = tokens.get(idx) else {
                    return Err("missing path after '<'");
                };
                cur.stdin_file = Some(path.clone());
                idx += 1;
            }
            Tok::RedirOut => {
                idx += 1;
                let Some(Tok::Word(path)) = tokens.get(idx) else {
                    return Err("missing path after '>'");
                };
                cur.stdout_file = Some((path.clone(), false));
                idx += 1;
            }
            Tok::RedirAppend => {
                idx += 1;
                let Some(Tok::Word(path)) = tokens.get(idx) else {
                    return Err("missing path after '>>'");
                };
                cur.stdout_file = Some((path.clone(), true));
                idx += 1;
            }
            Tok::Pipe => {
                if cur.args.is_empty() {
                    return Err("empty command before '|'");
                }
                stages.push(cur);
                cur = CommandStage {
                    args: Vec::new(),
                    stdin_file: None,
                    stdout_file: None,
                };
                idx += 1;
                if idx >= tokens.len() {
                    return Err("trailing '|'");
                }
            }
            Tok::Semi => {
                if !cur.args.is_empty() {
                    stages.push(cur);
                    cur = CommandStage {
                        args: Vec::new(),
                        stdin_file: None,
                        stdout_file: None,
                    };
                }
                if !stages.is_empty() {
                    commands.push(stages);
                    stages = Vec::new();
                }
                idx += 1;
            }
        }
    }

    if !cur.args.is_empty() {
        stages.push(cur);
    }
    if !stages.is_empty() {
        commands.push(stages);
    }
    Ok(commands)
}

fn is_shell_builtin(cmd: &str) -> bool {
    matches!(
        cmd,
        "help"
            | "pwd"
            | "cd"
            | "ls"
            | "cat"
            | "echo"
            | "mkdir"
            | "rm"
            | "touch"
            | "stat"
            | "uname"
            | "ps"
            | "net"
            | "ifconfig"
            | "explorer"
            | "env"
            | "export"
            | "unset"
            | "which"
            | "pid"
            | "clear"
            | "selftest"
            | "exit"
            | "quit"
            | "poweroff"
            | "shutdown"
    )
}

fn busybox_applet_name(raw_cmd: &str) -> String {
    let base = raw_cmd.rsplit('/').next().unwrap_or(raw_cmd);
    if base == "bash" {
        String::from("sh")
    } else {
        String::from(base)
    }
}

enum ResolvedExec {
    Direct { path: String, argv0: String },
    Busybox { busybox_path: &'static str, argv0: String },
}

fn resolve_external(cmd: &str, state: &ShellState) -> Option<ResolvedExec> {
    if cmd.is_empty() {
        return None;
    }
    if cmd == "busybox" || cmd == "/busybox" {
        return find_busybox().map(|bb| ResolvedExec::Busybox {
            busybox_path: bb,
            argv0: String::from("busybox"),
        });
    }
    if cmd.contains('/') {
        if file_is_regular(cmd) {
            return Some(ResolvedExec::Direct {
                path: String::from(cmd),
                argv0: String::from(cmd),
            });
        }
        let base = cmd.rsplit('/').next().unwrap_or(cmd);
        for dir in state.path_dirs() {
            let candidate = if dir == "/" {
                format!("/{}", base)
            } else {
                format!("{}/{}", dir.trim_end_matches('/'), base)
            };
            if file_is_regular(&candidate) {
                return Some(ResolvedExec::Direct {
                    path: candidate,
                    argv0: String::from(base),
                });
            }
        }
        return find_busybox().map(|bb| ResolvedExec::Busybox {
            busybox_path: bb,
            argv0: busybox_applet_name(cmd),
        });
    }
    for dir in state.path_dirs() {
        let candidate = if dir == "/" {
            format!("/{}", cmd)
        } else {
            format!("{}/{}", dir.trim_end_matches('/'), cmd)
        };
        if file_is_regular(&candidate) {
            return Some(ResolvedExec::Direct {
                path: candidate,
                argv0: String::from(cmd),
            });
        }
    }
    find_busybox().map(|bb| ResolvedExec::Busybox {
        busybox_path: bb,
        argv0: busybox_applet_name(cmd),
    })
}

fn exec_external(args: &[String], state: &ShellState) -> ! {
    let Some(cmd) = args.first() else {
        exit(0);
    };
    let Some(resolved) = resolve_external(cmd, state) else {
        if cmd == "sh" || cmd == "bash" || cmd.ends_with("/sh") || cmd.ends_with("/bash") || cmd.ends_with("busybox") {
            println!("nexys-sh: '{}': /busybox not found (ext4 SD root is not mounted yet)", cmd);
        } else {
            println!("nexys-sh: {}: command not found (type 'help' for builtins)", cmd);
        }
        exit(127);
    };

    let (exec_path, argv_strings): (String, Vec<String>) = match resolved {
        ResolvedExec::Direct { path, argv0 } => {
            let mut v = Vec::with_capacity(args.len());
            v.push(argv0);
            for a in &args[1..] {
                v.push(a.clone());
            }
            (path, v)
        }
        ResolvedExec::Busybox {
            busybox_path,
            argv0,
        } => {
            let mut v = Vec::with_capacity(args.len());
            v.push(argv0);
            for a in &args[1..] {
                v.push(a.clone());
            }
            (String::from(busybox_path), v)
        }
    };

    let c_path = cstr_bytes(&exec_path);
    let c_args: Vec<Vec<u8>> = argv_strings.iter().map(|s| cstr_bytes(s)).collect();
    let mut arg_ptrs: Vec<usize> = c_args.iter().map(|v| v.as_ptr() as usize).collect();
    arg_ptrs.push(0);

    let c_envs: Vec<Vec<u8>> = state
        .envs
        .iter()
        .map(|(k, v)| cstr_bytes(&format!("{}={}", k, v)))
        .collect();
    let mut env_ptrs: Vec<usize> = c_envs.iter().map(|v| v.as_ptr() as usize).collect();
    env_ptrs.push(0);

    let ret = syscall(
        SYSCALL_EXEC,
        [
            c_path.as_ptr() as usize,
            arg_ptrs.as_ptr() as usize,
            env_ptrs.as_ptr() as usize,
        ],
    );
    println!("nexys-sh: exec '{}' failed (errno={})", exec_path, ret);
    exit(126);
}

fn builtin_help() -> i32 {
    println!("nexys-sh built-in commands:");
    println!("  help                Show this help");
    println!("  pwd / cd [dir]      Print or change working directory");
    println!("  ls [path]           List directory entries (/ /proc /dev /etc or ext4)");
    println!("  cat [file...]       Print file contents or copy stdin");
    println!("  echo [-n] [text]    Print arguments ($VAR supported)");
    println!("  mkdir / touch / rm  Create dirs/files or remove entries (-r for rmdir)");
    println!("  stat <path>         Print inode/mode/size via fstatat");
    println!("  uname [-a]          Print kernel/machine information");
    println!("  ps                  List processes via /proc");
    println!("  net / ifconfig      Show or configure eth0 (net ip <addr> / mask / poll / reset)");
    println!("  explorer [port]     Start web Mini Compiler Explorer on eth0 (default port 80)");
    println!("  env / export / unset Manage shell environment (PATH, etc.)");
    println!("  which <cmd>         Show whether cmd resolves to builtin, PATH, or /busybox");
    println!("  pid / clear         Print pid & uptime, or clear screen");
    println!("  selftest            Run Nexys bring-up kernel/user check");
    println!("  exit / poweroff     Exit shell and shut down board");
    println!("Routing note: /bin/bash, /bin/sh, busybox, and unknown commands route via PATH -> /busybox when mounted.");
    0
}

fn builtin_ls(args: &[String]) -> i32 {
    let target = args.get(1).map(|s| s.as_str()).unwrap_or(".");
    let fd = sh_open(target, O_RDONLY, 0);
    if fd < 0 {
        println!("ls: cannot open '{}': errno {}", target, fd);
        return 1;
    }
    let mut buf = [0u8; 2048];
    let mut names = Vec::<(String, u8)>::new();
    loop {
        let n = syscall(SYS_GETDENTS64, [fd as usize, buf.as_mut_ptr() as usize, buf.len()]);
        if n <= 0 {
            break;
        }
        let n = n as usize;
        let mut pos = 0usize;
        while pos + 19 <= n {
            let reclen = u16::from_ne_bytes([buf[pos + 16], buf[pos + 17]]) as usize;
            if reclen < 19 || pos + reclen > n {
                break;
            }
            let d_type = buf[pos + 18];
            let name_end = buf[pos + 19..pos + reclen]
                .iter()
                .position(|&b| b == 0)
                .map(|off| pos + 19 + off)
                .unwrap_or(pos + reclen);
            if let Ok(name) = core::str::from_utf8(&buf[pos + 19..name_end]) {
                names.push((String::from(name), d_type));
            }
            pos += reclen;
        }
    }
    sh_close(fd);
    for (idx, (name, d_type)) in names.iter().enumerate() {
        let suffix = match *d_type {
            4 => "/",
            10 => "@",
            _ => "",
        };
        if idx + 1 < names.len() {
            print!("{}{}  ", name, suffix);
        } else {
            println!("{}{}", name, suffix);
        }
    }
    if names.is_empty() {
        println!("");
    }
    0
}

fn copy_fd_to_stdout(fd: usize) {
    let mut buf = [0u8; 512];
    loop {
        let n = syscall(SYSCALL_READ, [fd, buf.as_mut_ptr() as usize, buf.len()]);
        if n <= 0 {
            break;
        }
        write_all_stdout(&buf[..n as usize]);
    }
}

fn builtin_cat(args: &[String]) -> i32 {
    if args.len() <= 1 {
        copy_fd_to_stdout(STDIN);
        return 0;
    }
    let mut status = 0;
    for path in &args[1..] {
        let fd = sh_open(path, O_RDONLY, 0);
        if fd < 0 {
            println!("cat: {}: errno {}", path, fd);
            status = 1;
            continue;
        }
        copy_fd_to_stdout(fd as usize);
        sh_close(fd);
    }
    status
}

fn builtin_echo(args: &[String]) -> i32 {
    let mut idx = 1usize;
    let mut newline = true;
    if args.get(1).map(|s| s.as_str()) == Some("-n") {
        newline = false;
        idx = 2;
    }
    for (pos, arg) in args[idx..].iter().enumerate() {
        if pos > 0 {
            print!(" ");
        }
        print!("{}", arg);
    }
    if newline {
        println!("");
    } else {
        flush();
    }
    0
}

fn builtin_stat(args: &[String]) -> i32 {
    if args.len() <= 1 {
        println!("usage: stat <path...>");
        return 1;
    }
    let mut status = 0;
    for path in &args[1..] {
        match sh_fstatat(path) {
            Ok(st) => {
                let kind = match st.mode & S_IFMT {
                    S_IFDIR => "dir",
                    S_IFREG => "file",
                    0o020000 => "chr",
                    0o010000 => "fifo",
                    0o120000 => "link",
                    _ => "other",
                };
                println!(
                    "  File: {}\n  Type: {}  Mode: {:#o}  Inode: {}  Size: {}  Links: {}",
                    path,
                    kind,
                    st.mode & 0o7777,
                    st.inode,
                    st.size,
                    st.nlink
                );
            }
            Err(e) => {
                println!("stat: {}: errno {}", path, e);
                status = 1;
            }
        }
    }
    status
}

fn builtin_uname(args: &[String]) -> i32 {
    let mut uts = LinuxUtsName::default();
    let ret = syscall(SYS_UNAME, [&mut uts as *mut LinuxUtsName as usize, 0, 0]);
    if ret < 0 {
        println!("uname: errno {}", ret);
        return 1;
    }
    let all = args.iter().skip(1).any(|a| a == "-a");
    if all {
        println!(
            "{} {} {} {} {}",
            c_bytes_to_str(&uts.sysname),
            c_bytes_to_str(&uts.nodename),
            c_bytes_to_str(&uts.release),
            c_bytes_to_str(&uts.version),
            c_bytes_to_str(&uts.machine)
        );
    } else {
        println!("{}", c_bytes_to_str(&uts.sysname));
    }
    0
}

fn read_small_proc_text(path: &str) -> Option<String> {
    let fd = sh_open(path, O_RDONLY, 0);
    if fd < 0 {
        return None;
    }
    let mut buf = [0u8; 256];
    let n = syscall(SYSCALL_READ, [fd as usize, buf.as_mut_ptr() as usize, buf.len()]);
    sh_close(fd);
    if n <= 0 {
        return Some(String::new());
    }
    let s = core::str::from_utf8(&buf[..n as usize]).unwrap_or("");
    Some(String::from(s.replace('\0', " ").trim()))
}

fn builtin_ps() -> i32 {
    let fd = sh_open("/proc", O_RDONLY, 0);
    if fd < 0 {
        println!("ps: cannot open /proc: errno {}", fd);
        return 1;
    }
    let mut pids = Vec::<usize>::new();
    let mut buf = [0u8; 1024];
    loop {
        let n = syscall(SYS_GETDENTS64, [fd as usize, buf.as_mut_ptr() as usize, buf.len()]);
        if n <= 0 {
            break;
        }
        let n = n as usize;
        let mut pos = 0usize;
        while pos + 19 <= n {
            let reclen = u16::from_ne_bytes([buf[pos + 16], buf[pos + 17]]) as usize;
            if reclen < 19 || pos + reclen > n {
                break;
            }
            let name_end = buf[pos + 19..pos + reclen]
                .iter()
                .position(|&b| b == 0)
                .map(|off| pos + 19 + off)
                .unwrap_or(pos + reclen);
            if let Ok(name) = core::str::from_utf8(&buf[pos + 19..name_end]) {
                if !name.is_empty() && name.bytes().all(|b| b.is_ascii_digit()) {
                    if let Ok(pid) = name.parse::<usize>() {
                        pids.push(pid);
                    }
                }
            }
            pos += reclen;
        }
    }
    sh_close(fd);
    pids.sort_unstable();
    println!("  PID  CMDLINE");
    for pid in pids {
        let Some(cmdline) = read_small_proc_text(&format!("/proc/{}/cmdline", pid))
            .filter(|s| !s.is_empty())
            .or_else(|| {
                read_small_proc_text(&format!("/proc/{}/stat", pid)).filter(|s| !s.is_empty())
            })
        else {
            continue;
        };
        println!("{:>5}  {}", pid, cmdline);
    }
    0
}

#[repr(C)]
#[derive(Clone, Copy)]
struct SockAddrIn {
    sin_family: u16,
    sin_port: u16,
    sin_addr: [u8; 4],
    sin_zero: [u8; 8],
}

struct SliceWriter<'a> {
    buf: &'a mut [u8],
    len: usize,
    truncated: bool,
}

impl<'a> SliceWriter<'a> {
    fn new(buf: &'a mut [u8]) -> Self {
        Self {
            buf,
            len: 0,
            truncated: false,
        }
    }

    fn push_bytes(&mut self, bytes: &[u8]) {
        let avail = self.buf.len().saturating_sub(self.len);
        if bytes.len() > avail {
            self.truncated = true;
        }
        let n = bytes.len().min(avail);
        if n > 0 {
            self.buf[self.len..self.len + n].copy_from_slice(&bytes[..n]);
            self.len += n;
        }
    }

    fn push_str(&mut self, s: &str) {
        self.push_bytes(s.as_bytes());
    }

    fn push_usize(&mut self, mut v: usize) {
        let mut tmp = [0u8; 24];
        let mut i = tmp.len();
        if v == 0 {
            self.push_bytes(b"0");
            return;
        }
        while v > 0 && i > 0 {
            i -= 1;
            tmp[i] = b'0' + (v % 10) as u8;
            v /= 10;
        }
        self.push_bytes(&tmp[i..]);
    }

    fn push_i32(&mut self, v: i32) {
        if v < 0 {
            self.push_bytes(b"-");
            self.push_usize((-(v as i64)) as usize);
        } else {
            self.push_usize(v as usize);
        }
    }

    fn push_json_escaped(&mut self, bytes: &[u8]) {
        const HEX: &[u8; 16] = b"0123456789abcdef";
        for &b in bytes {
            match b {
                b'"' => self.push_bytes(b"\\\""),
                b'\\' => self.push_bytes(b"\\\\"),
                b'\n' => self.push_bytes(b"\\n"),
                b'\r' => self.push_bytes(b"\\r"),
                b'\t' => self.push_bytes(b"\\t"),
                0x00..=0x1f => {
                    let esc = [
                        b'\\',
                        b'u',
                        b'0',
                        b'0',
                        HEX[(b >> 4) as usize],
                        HEX[(b & 0x0f) as usize],
                    ];
                    self.push_bytes(&esc);
                }
                0x20..=0x7e => self.push_bytes(&[b]),
                _ => self.push_bytes(b"?"),
            }
        }
    }

    fn as_slice(&self) -> &[u8] {
        &self.buf[..self.len]
    }
}

fn read_file_into(path: &str, dst: &mut [u8]) -> usize {
    let fd = sh_open(path, O_RDONLY, 0);
    if fd < 0 {
        return 0;
    }
    let mut total = 0usize;
    while total < dst.len() {
        let n = syscall(
            SYSCALL_READ,
            [
                fd as usize,
                dst[total..].as_mut_ptr() as usize,
                dst.len() - total,
            ],
        );
        if n <= 0 {
            break;
        }
        total += n as usize;
    }
    sh_close(fd);
    total
}

fn write_file_all(path: &str, data: &[u8]) -> Result<(), isize> {
    let fd = sh_open(path, O_WRONLY | O_CREAT | O_TRUNC, 0o644);
    if fd < 0 {
        return Err(fd);
    }
    let mut off = 0usize;
    while off < data.len() {
        let n = syscall(
            SYSCALL_WRITE,
            [fd as usize, data[off..].as_ptr() as usize, data.len() - off],
        );
        if n <= 0 {
            sh_close(fd);
            return Err(if n < 0 { n } else { -1 });
        }
        off += n as usize;
    }
    sh_close(fd);
    Ok(())
}

fn file_size_of(path: &str) -> usize {
    sh_fstatat(path).map(|st| st.size as usize).unwrap_or(0)
}

fn send_all_fd(fd: usize, data: &[u8]) -> bool {
    let mut off = 0usize;
    while off < data.len() {
        let n = syscall(
            SYSCALL_WRITE,
            [fd, data[off..].as_ptr() as usize, data.len() - off],
        );
        if n <= 0 {
            return false;
        }
        off += n as usize;
    }
    true
}

fn send_http_response(
    client_fd: usize,
    hdr_buf: &mut [u8],
    status: &str,
    content_type: &str,
    body: &[u8],
) {
    let mut hw = SliceWriter::new(hdr_buf);
    hw.push_str("HTTP/1.1 ");
    hw.push_str(status);
    hw.push_str("\r\nContent-Type: ");
    hw.push_str(content_type);
    hw.push_str("\r\nContent-Length: ");
    hw.push_usize(body.len());
    hw.push_str("\r\nConnection: close\r\nCache-Control: no-store\r\n\r\n");
    if send_all_fd(client_fd, hw.as_slice()) && !body.is_empty() {
        let _ = send_all_fd(client_fd, body);
    }
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || needle.len() > haystack.len() {
        return None;
    }
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn parse_content_length(headers: &str) -> usize {
    for line in headers.split("\r\n") {
        if let Some(colon) = line.find(':') {
            let key = line[..colon].trim();
            if key.eq_ignore_ascii_case("content-length") {
                return line[colon + 1..].trim().parse::<usize>().unwrap_or(0);
            }
        }
    }
    0
}

fn header_has_expect_100(headers: &str) -> bool {
    for line in headers.split("\r\n") {
        if let Some(colon) = line.find(':') {
            if line[..colon].trim().eq_ignore_ascii_case("expect")
                && line[colon + 1..].trim().eq_ignore_ascii_case("100-continue")
            {
                return true;
            }
        }
    }
    false
}

fn read_http_request(client_fd: usize, buf: &mut [u8]) -> Option<(usize, usize)> {
    let mut total = 0usize;
    let mut header_end: Option<usize> = None;
    let mut content_len = 0usize;
    let mut sent_100 = false;
    let start_ms = get_time();
    while total < buf.len() {
        if get_time().saturating_sub(start_ms) > 10_000 {
            break;
        }
        let n = syscall(
            SYSCALL_READ,
            [
                client_fd,
                buf[total..].as_mut_ptr() as usize,
                buf.len() - total,
            ],
        );
        if n <= 0 {
            break;
        }
        total += n as usize;
        if header_end.is_none() {
            if let Some(pos) = find_subslice(&buf[..total], b"\r\n\r\n") {
                let end = pos + 4;
                let hdr_str = core::str::from_utf8(&buf[..pos]).unwrap_or("");
                content_len = parse_content_length(hdr_str).min(buf.len().saturating_sub(end));
                if !sent_100 && header_has_expect_100(hdr_str) {
                    let _ = send_all_fd(client_fd, b"HTTP/1.1 100 Continue\r\n\r\n");
                    sent_100 = true;
                }
                header_end = Some(end);
            }
        }
        if let Some(end) = header_end {
            if total >= end + content_len {
                return Some((end, (end + content_len).min(total)));
            }
        }
    }
    header_end.map(|end| (end, total))
}

fn extract_query_param<'a>(query: &'a str, key: &str) -> Option<&'a str> {
    for pair in query.split('&') {
        if let Some(eq) = pair.find('=') {
            if &pair[..eq] == key {
                return Some(&pair[eq + 1..]);
            }
        }
    }
    None
}

fn sanitize_filename(raw: &str) -> Option<String> {
    if raw.is_empty() || raw.len() > 48 || raw.starts_with('.') || raw.contains("..") {
        return None;
    }
    if !raw
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    {
        return None;
    }
    Some(String::from(raw))
}

fn find_tool(abs_path: &str, rel_path: &str) -> Option<&'static str> {
    if file_is_regular(abs_path) {
        Some(if abs_path == "/compiler" {
            "/compiler"
        } else if abs_path == "/as" {
            "/as"
        } else if abs_path == "/ld" {
            "/ld"
        } else {
            "/runtime.o"
        })
    } else if file_is_regular(rel_path) {
        Some(if rel_path == "compiler" {
            "compiler"
        } else if rel_path == "as" {
            "as"
        } else if rel_path == "ld" {
            "ld"
        } else {
            "runtime.o"
        })
    } else {
        None
    }
}

fn run_stage(
    bin: &str,
    args: &[&str],
    stdin_path: Option<&str>,
    stdout_path: &str,
    stderr_path: &str,
    timeout_ms: usize,
) -> (Option<i32>, usize) {
    let t0 = get_time();
    let pid = fork();
    if pid < 0 {
        return (None, 0);
    }
    if pid == 0 {
        if let Some(in_p) = stdin_path {
            let fd = sh_open(in_p, O_RDONLY, 0);
            if fd >= 0 {
                let _ = sh_dup2(fd as usize, STDIN);
                if fd as usize != STDIN {
                    sh_close(fd);
                }
            }
        }
        let out_fd = sh_open(stdout_path, O_WRONLY | O_CREAT | O_TRUNC, 0o644);
        if out_fd >= 0 {
            let _ = sh_dup2(out_fd as usize, STDOUT);
            if stdout_path == stderr_path {
                let _ = sh_dup2(out_fd as usize, STDERR);
            }
            if out_fd as usize != STDOUT && out_fd as usize != STDERR {
                sh_close(out_fd);
            }
        }
        if stdout_path != stderr_path {
            let err_fd = sh_open(stderr_path, O_WRONLY | O_CREAT | O_TRUNC, 0o644);
            if err_fd >= 0 {
                let _ = sh_dup2(err_fd as usize, STDERR);
                if err_fd as usize != STDERR {
                    sh_close(err_fd);
                }
            }
        }
        let c_bin = cstr_bytes(bin);
        let c_args: Vec<Vec<u8>> = args.iter().map(|s| cstr_bytes(s)).collect();
        let mut arg_ptrs: Vec<usize> = c_args.iter().map(|v| v.as_ptr() as usize).collect();
        arg_ptrs.push(0);
        let env0 = cstr_bytes("PATH=/:/bin:/usr/bin");
        let env1 = cstr_bytes("HOME=/");
        let env_ptrs: [usize; 3] = [env0.as_ptr() as usize, env1.as_ptr() as usize, 0];
        let _ = syscall(
            SYSCALL_EXEC,
            [
                c_bin.as_ptr() as usize,
                arg_ptrs.as_ptr() as usize,
                env_ptrs.as_ptr() as usize,
            ],
        );
        exit(127);
    }

    let mut st: i32 = 0;
    loop {
        let r = syscall(
            SYSCALL_WAITPID,
            [pid as usize, &mut st as *mut i32 as usize, WNOHANG],
        );
        if r == pid {
            let dt = get_time().saturating_sub(t0) as usize;
            return (Some(decode_wait_status(st)), dt);
        }
        if r < 0 {
            let dt = get_time().saturating_sub(t0) as usize;
            return (None, dt);
        }
        if (get_time().saturating_sub(t0) as usize) >= timeout_ms {
            let _ = syscall(SYSCALL_KILL, [pid as usize, SIGKILL, 0]);
            let _ = waitpid(pid as usize, &mut st);
            let dt = get_time().saturating_sub(t0) as usize;
            return (None, dt);
        }
        sleep(5);
    }
}

fn count_active_procs() -> usize {
    let fd = sh_open("/proc", O_RDONLY, 0);
    if fd < 0 {
        return 0;
    }
    let mut count = 0usize;
    let mut buf = [0u8; 1024];
    loop {
        let n = syscall(SYS_GETDENTS64, [fd as usize, buf.as_mut_ptr() as usize, buf.len()]);
        if n <= 0 {
            break;
        }
        let n = n as usize;
        let mut pos = 0usize;
        while pos + 19 <= n {
            let reclen = u16::from_ne_bytes([buf[pos + 16], buf[pos + 17]]) as usize;
            if reclen < 19 || pos + reclen > n {
                break;
            }
            let name_end = buf[pos + 19..pos + reclen]
                .iter()
                .position(|&b| b == 0)
                .map(|off| pos + 19 + off)
                .unwrap_or(pos + reclen);
            if let Ok(name) = core::str::from_utf8(&buf[pos + 19..name_end]) {
                if !name.is_empty() && name.bytes().all(|b| b.is_ascii_digit()) {
                    count += 1;
                }
            }
            pos += reclen;
        }
    }
    sh_close(fd);
    count
}

fn extract_netctl_field<'a>(text: &'a str, key: &str) -> &'a str {
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix(key) {
            return rest.trim();
        }
    }
    "unknown"
}

fn handle_api_info(
    client_fd: usize,
    hdr_buf: &mut [u8],
    resp_buf: &mut [u8],
    scratch_a: &mut [u8],
    scratch_b: &mut [u8],
    scratch_c: &mut [u8],
) {
    let n_net = read_file_into("/dev/netctl", scratch_a);
    let netctl = core::str::from_utf8(&scratch_a[..n_net]).unwrap_or("");
    let ip = extract_netctl_field(netctl, "ip:");
    let phy_line = extract_netctl_field(netctl, "phy:");
    let link = if phy_line.contains("link=UP") {
        "UP"
    } else {
        "DOWN"
    };
    let n_mem = read_file_into("/proc/meminfo", scratch_b);
    let meminfo = &scratch_b[..n_mem];
    let n_up = read_file_into("/proc/uptime", scratch_c);
    let uptime = core::str::from_utf8(&scratch_c[..n_up]).unwrap_or("").trim();
    let procs = count_active_procs();

    let mut w = SliceWriter::new(resp_buf);
    w.push_str("{\"ip\":\"");
    w.push_json_escaped(ip.as_bytes());
    w.push_str("\",\"link\":\"");
    w.push_str(link);
    w.push_str("\",\"procs\":");
    w.push_usize(procs);
    w.push_str(",\"uptime\":\"");
    w.push_json_escaped(uptime.as_bytes());
    w.push_str("\",\"netctl\":\"");
    w.push_json_escaped(netctl.as_bytes());
    w.push_str("\",\"meminfo\":\"");
    w.push_json_escaped(meminfo);
    w.push_str("\"}");
    send_http_response(client_fd, hdr_buf, "200 OK", "application/json", w.as_slice());
}

fn handle_api_files(client_fd: usize, hdr_buf: &mut [u8], resp_buf: &mut [u8]) {
    let mut w = SliceWriter::new(resp_buf);
    w.push_str("{\"files\":[");
    let fd = sh_open("/", O_RDONLY, 0);
    let mut first = true;
    if fd >= 0 {
        let mut dbuf = [0u8; 2048];
        loop {
            let n = syscall(SYS_GETDENTS64, [fd as usize, dbuf.as_mut_ptr() as usize, dbuf.len()]);
            if n <= 0 {
                break;
            }
            let n = n as usize;
            let mut pos = 0usize;
            while pos + 19 <= n {
                let reclen = u16::from_ne_bytes([dbuf[pos + 16], dbuf[pos + 17]]) as usize;
                if reclen < 19 || pos + reclen > n {
                    break;
                }
                let d_type = dbuf[pos + 18];
                let name_end = dbuf[pos + 19..pos + reclen]
                    .iter()
                    .position(|&b| b == 0)
                    .map(|off| pos + 19 + off)
                    .unwrap_or(pos + reclen);
                if d_type == 8 {
                    if let Ok(name) = core::str::from_utf8(&dbuf[pos + 19..name_end]) {
                        let show = name.ends_with(".c")
                            || name.ends_with(".s")
                            || name.ends_with(".txt")
                            || name.ends_with(".md");
                        if show {
                            if !first {
                                w.push_str(",");
                            }
                            first = false;
                            w.push_str("\"");
                            w.push_json_escaped(name.as_bytes());
                            w.push_str("\"");
                        }
                    }
                }
                pos += reclen;
            }
        }
        sh_close(fd);
    }
    w.push_str("]}");
    send_http_response(client_fd, hdr_buf, "200 OK", "application/json", w.as_slice());
}

fn handle_api_compile(
    client_fd: usize,
    query: &str,
    src_body: &[u8],
    hdr_buf: &mut [u8],
    resp_buf: &mut [u8],
    asm_buf: &mut [u8],
    out_buf: &mut [u8],
    err_buf: &mut [u8],
) {
    let asm_only = extract_query_param(query, "mode") == Some("asm");
    let _ = sh_mkdir("/tmp");
    let (src_p, asm_p, obj_p, elf_p, out_p, err_p) = if sh_fstatat("/tmp").is_ok() {
        (
            "/tmp/ex_src.c",
            "/tmp/ex_out.s",
            "/tmp/ex_out.o",
            "/tmp/ex_a.out",
            "/tmp/ex_stdout.log",
            "/tmp/ex_err.log",
        )
    } else {
        (
            "/ex_src.c",
            "/ex_out.s",
            "/ex_out.o",
            "/ex_a.out",
            "/ex_stdout.log",
            "/ex_err.log",
        )
    };

    let compiler = find_tool("/compiler", "compiler");
    let assembler = find_tool("/as", "as");
    let linker = find_tool("/ld", "ld");
    let runtime = find_tool("/runtime.o", "runtime.o");
    if compiler.is_none() || assembler.is_none() || linker.is_none() || runtime.is_none() {
        let body = b"{\"stage\":\"missing_tool\",\"exit_code\":127,\"asm\":\"\",\"stdout\":\"\",\"stderr\":\"Missing /compiler, /as, /ld, or /runtime.o on ext4 root\",\"t_compile_ms\":0,\"t_asm_ms\":0,\"t_link_ms\":0,\"t_run_ms\":0,\"t_total_ms\":0,\"asm_bytes\":0,\"obj_bytes\":0,\"elf_bytes\":0}";
        send_http_response(client_fd, hdr_buf, "200 OK", "application/json", body);
        return;
    }
    let (compiler, assembler, linker, runtime) = (
        compiler.unwrap(),
        assembler.unwrap(),
        linker.unwrap(),
        runtime.unwrap(),
    );

    if let Err(e) = write_file_all(src_p, src_body) {
        let mut w = SliceWriter::new(resp_buf);
        w.push_str("{\"stage\":\"io_err\",\"exit_code\":");
        w.push_i32(e as i32);
        w.push_str(",\"asm\":\"\",\"stdout\":\"\",\"stderr\":\"failed to write source file\",\"t_compile_ms\":0,\"t_asm_ms\":0,\"t_link_ms\":0,\"t_run_ms\":0,\"t_total_ms\":0,\"asm_bytes\":0,\"obj_bytes\":0,\"elf_bytes\":0}");
        send_http_response(client_fd, hdr_buf, "200 OK", "application/json", w.as_slice());
        return;
    }

    let _ = sh_unlink(asm_p, false);
    let _ = sh_unlink(obj_p, false);
    let _ = sh_unlink(elf_p, false);
    let _ = sh_unlink(out_p, false);
    let _ = sh_unlink(err_p, false);

    let mut stage = "ok";
    let mut exit_code: i32 = 0;
    let mut t_asm = 0usize;
    let mut t_link = 0usize;
    let mut t_run = 0usize;

    let (c_rc, t_compile) = run_stage(
        compiler,
        &[compiler, "-asm"],
        Some(src_p),
        asm_p,
        err_p,
        60_000,
    );
    match c_rc {
        Some(0) => {}
        Some(code) => {
            stage = "compile_err";
            exit_code = code;
        }
        None => {
            stage = "timeout";
            exit_code = -1;
        }
    }

    if stage == "ok" && !asm_only {
        let (a_rc, dt) = run_stage(
            assembler,
            &[assembler, "-march=rv64gc", "-mabi=lp64d", asm_p, "-o", obj_p],
            None,
            err_p,
            err_p,
            15_000,
        );
        t_asm = dt;
        match a_rc {
            Some(0) => {}
            Some(code) => {
                stage = "assemble_err";
                exit_code = code;
            }
            None => {
                stage = "timeout";
                exit_code = -1;
            }
        }
    }

    if stage == "ok" && !asm_only {
        let (l_rc, dt) = run_stage(
            linker,
            &[linker, "-static", "-e", "_start", runtime, obj_p, "-o", elf_p],
            None,
            err_p,
            err_p,
            15_000,
        );
        t_link = dt;
        match l_rc {
            Some(0) => {}
            Some(code) => {
                stage = "link_err";
                exit_code = code;
            }
            None => {
                stage = "timeout";
                exit_code = -1;
            }
        }
    }

    if stage == "ok" && !asm_only {
        let (r_rc, dt) = run_stage(elf_p, &[elf_p], Some("/dev/null"), out_p, err_p, 5_000);
        t_run = dt;
        match r_rc {
            Some(code) => exit_code = code,
            None => {
                stage = "timeout";
                exit_code = 124;
            }
        }
    }

    let asm_len = read_file_into(asm_p, asm_buf);
    let out_len = read_file_into(out_p, out_buf);
    let err_len = read_file_into(err_p, err_buf);
    let asm_bytes = file_size_of(asm_p);
    let obj_bytes = file_size_of(obj_p);
    let elf_bytes = file_size_of(elf_p);
    let t_total = t_compile + t_asm + t_link + t_run;

    let mut w = SliceWriter::new(resp_buf);
    w.push_str("{\"stage\":\"");
    w.push_str(stage);
    w.push_str("\",\"exit_code\":");
    w.push_i32(exit_code);
    w.push_str(",\"asm\":\"");
    w.push_json_escaped(&asm_buf[..asm_len]);
    w.push_str("\",\"stdout\":\"");
    w.push_json_escaped(&out_buf[..out_len]);
    w.push_str("\",\"stderr\":\"");
    w.push_json_escaped(&err_buf[..err_len]);
    w.push_str("\",\"t_compile_ms\":");
    w.push_usize(t_compile);
    w.push_str(",\"t_asm_ms\":");
    w.push_usize(t_asm);
    w.push_str(",\"t_link_ms\":");
    w.push_usize(t_link);
    w.push_str(",\"t_run_ms\":");
    w.push_usize(t_run);
    w.push_str(",\"t_total_ms\":");
    w.push_usize(t_total);
    w.push_str(",\"asm_bytes\":");
    w.push_usize(asm_bytes);
    w.push_str(",\"obj_bytes\":");
    w.push_usize(obj_bytes);
    w.push_str(",\"elf_bytes\":");
    w.push_usize(elf_bytes);
    w.push_str("}");
    send_http_response(client_fd, hdr_buf, "200 OK", "application/json", w.as_slice());
}

fn builtin_net(args: &[String]) -> i32 {
    if args.len() <= 1 {
        let mut buf = [0u8; 2048];
        let n = read_file_into("/dev/netctl", &mut buf);
        if n == 0 {
            println!("net: /dev/netctl unavailable");
            return 1;
        }
        write_all_stdout(&buf[..n]);
        return 0;
    }
    let mut cmd = String::new();
    for (idx, part) in args[1..].iter().enumerate() {
        if idx > 0 {
            cmd.push(' ');
        }
        cmd.push_str(part);
    }
    match write_file_all("/dev/netctl", cmd.as_bytes()) {
        Ok(()) => {
            let mut buf = [0u8; 2048];
            let n = read_file_into("/dev/netctl", &mut buf);
            if n > 0 {
                write_all_stdout(&buf[..n]);
            }
            0
        }
        Err(e) => {
            println!("net: write /dev/netctl failed (errno {})", e);
            1
        }
    }
}

fn builtin_explorer(args: &[String]) -> i32 {
    let port: u16 = args
        .get(1)
        .and_then(|s| s.parse::<u16>().ok())
        .filter(|&p| p > 0)
        .unwrap_or(80);

    let arena_addr = syscall6(
        SYSCALL_MMAP,
        [
            0,
            EXPLORER_ARENA_SIZE,
            PROT_RW,
            MAP_PRIVATE_ANON,
            (-1isize) as usize,
            0,
        ],
    );
    if arena_addr <= 0 {
        println!("explorer: mmap arena failed ({})", arena_addr);
        return 1;
    }
    let arena = unsafe { core::slice::from_raw_parts_mut(arena_addr as usize as *mut u8, EXPLORER_ARENA_SIZE) };
    let (req_buf, rest) = arena.split_at_mut(65536);
    let (resp_buf, rest) = rest.split_at_mut(65536);
    let (asm_buf, rest) = rest.split_at_mut(32768);
    let (out_buf, rest) = rest.split_at_mut(16384);
    let (err_buf, rest) = rest.split_at_mut(16384);
    let (hdr_buf, _) = rest.split_at_mut(4096);

    let server_fd = syscall(SYS_SOCKET, [2, 1, 0]);
    if server_fd < 0 {
        println!("explorer: socket() failed (errno {})", server_fd);
        let _ = munmap(arena_addr as usize, EXPLORER_ARENA_SIZE);
        return 1;
    }
    let one: i32 = 1;
    let _ = syscall6(
        SYS_SETSOCKOPT,
        [
            server_fd as usize,
            1,
            2,
            &one as *const i32 as usize,
            4,
            0,
        ],
    );
    let addr = SockAddrIn {
        sin_family: 2,
        sin_port: port.to_be(),
        sin_addr: [0, 0, 0, 0],
        sin_zero: [0; 8],
    };
    let rc = syscall(
        SYS_BIND,
        [
            server_fd as usize,
            &addr as *const SockAddrIn as usize,
            core::mem::size_of::<SockAddrIn>(),
        ],
    );
    if rc < 0 {
        println!("explorer: bind(:{}) failed (errno {})", port, rc);
        sh_close(server_fd);
        let _ = munmap(arena_addr as usize, EXPLORER_ARENA_SIZE);
        return 1;
    }
    let rc = syscall(SYS_LISTEN, [server_fd as usize, 8, 0]);
    if rc < 0 {
        println!("explorer: listen() failed (errno {})", rc);
        sh_close(server_fd);
        let _ = munmap(arena_addr as usize, EXPLORER_ARENA_SIZE);
        return 1;
    }

    let n_net = read_file_into("/dev/netctl", out_buf);
    let net_txt = core::str::from_utf8(&out_buf[..n_net]).unwrap_or("");
    let ip = extract_netctl_field(net_txt, "ip:");
    if port == 80 {
        println!("[explorer] listening on http://{}/", ip);
    } else {
        println!("[explorer] listening on http://{}:{}/", ip, port);
    }
    println!(
        "[explorer] tools: compiler={:?} as={:?} ld={:?} runtime={:?}",
        find_tool("/compiler", "compiler"),
        find_tool("/as", "as"),
        find_tool("/ld", "ld"),
        find_tool("/runtime.o", "runtime.o")
    );
    println!("[explorer] tip: use 'net' to inspect link/IP; press reset or kill to stop");

    loop {
        let mut peer = SockAddrIn {
            sin_family: 0,
            sin_port: 0,
            sin_addr: [0; 4],
            sin_zero: [0; 8],
        };
        let mut peer_len: u32 = core::mem::size_of::<SockAddrIn>() as u32;
        let client_fd = syscall(
            SYS_ACCEPT,
            [
                server_fd as usize,
                &mut peer as *mut SockAddrIn as usize,
                &mut peer_len as *mut u32 as usize,
            ],
        );
        if client_fd < 0 {
            if client_fd == -4 {
                break;
            }
            sleep(5);
            continue;
        }
        let cfd = client_fd as usize;
        if let Some((body_off, total_len)) = read_http_request(cfd, req_buf) {
            let hdr_bytes = &req_buf[..body_off];
            let body = &req_buf[body_off..total_len];
            let first_line_end = hdr_bytes
                .windows(2)
                .position(|w| w == b"\r\n")
                .unwrap_or(hdr_bytes.len());
            let first_line = core::str::from_utf8(&hdr_bytes[..first_line_end]).unwrap_or("");
            let mut parts = first_line.split_whitespace();
            let method = parts.next().unwrap_or("");
            let target = parts.next().unwrap_or("/");
            let (path, query) = match target.find('?') {
                Some(q) => (&target[..q], &target[q + 1..]),
                None => (target, ""),
            };

            match (method, path) {
                ("GET", "/") | ("GET", "/index.html") => {
                    send_http_response(
                        cfd,
                        hdr_buf,
                        "200 OK",
                        "text/html; charset=utf-8",
                        EXPLORER_HTML.as_bytes(),
                    );
                }
                ("GET", "/favicon.ico") => {
                    send_http_response(cfd, hdr_buf, "204 No Content", "text/plain", b"");
                }
                ("GET", "/api/info") => {
                    handle_api_info(cfd, hdr_buf, resp_buf, asm_buf, out_buf, err_buf);
                }
                ("GET", "/api/files") => {
                    handle_api_files(cfd, hdr_buf, resp_buf);
                }
                ("GET", "/api/file") => {
                    if let Some(name) = extract_query_param(query, "name").and_then(sanitize_filename) {
                        let fpath = format!("/{}", name);
                        if file_is_regular(&fpath) {
                            let n = read_file_into(&fpath, asm_buf);
                            send_http_response(
                                cfd,
                                hdr_buf,
                                "200 OK",
                                "text/plain; charset=utf-8",
                                &asm_buf[..n],
                            );
                        } else {
                            send_http_response(cfd, hdr_buf, "404 Not Found", "text/plain", b"not found");
                        }
                    } else {
                        send_http_response(cfd, hdr_buf, "400 Bad Request", "text/plain", b"bad filename");
                    }
                }
                ("POST", "/api/save") => {
                    if let Some(name) = extract_query_param(query, "name").and_then(sanitize_filename) {
                        let fpath = format!("/{}", name);
                        let mut w = SliceWriter::new(resp_buf);
                        match write_file_all(&fpath, body) {
                            Ok(()) => {
                                w.push_str("{\"ok\":true,\"bytes\":");
                                w.push_usize(body.len());
                                w.push_str("}");
                            }
                            Err(e) => {
                                w.push_str("{\"ok\":false,\"error\":\"errno ");
                                w.push_i32(e as i32);
                                w.push_str("\"}");
                            }
                        }
                        send_http_response(cfd, hdr_buf, "200 OK", "application/json", w.as_slice());
                    } else {
                        send_http_response(
                            cfd,
                            hdr_buf,
                            "400 Bad Request",
                            "application/json",
                            b"{\"ok\":false,\"error\":\"invalid filename\"}",
                        );
                    }
                }
                ("POST", "/api/compile") => {
                    println!(
                        "[explorer] compile {}B from {}.{}.{}.{}",
                        body.len(),
                        peer.sin_addr[0],
                        peer.sin_addr[1],
                        peer.sin_addr[2],
                        peer.sin_addr[3]
                    );
                    handle_api_compile(cfd, query, body, hdr_buf, resp_buf, asm_buf, out_buf, err_buf);
                }
                _ => {
                    send_http_response(cfd, hdr_buf, "404 Not Found", "text/plain", b"not found");
                }
            }
        }
        sh_close(client_fd);
    }

    sh_close(server_fd);
    let _ = munmap(arena_addr as usize, EXPLORER_ARENA_SIZE);
    0
}

fn builtin_which(args: &[String], state: &ShellState) -> i32 {
    if args.len() <= 1 {
        println!("usage: which <cmd...>");
        return 1;
    }
    let mut rc = 0;
    for cmd in &args[1..] {
        if cmd != "sh" && cmd != "bash" && !cmd.contains('/') && is_shell_builtin(cmd) {
            println!("{}: shell built-in", cmd);
            continue;
        }
        match resolve_external(cmd, state) {
            Some(ResolvedExec::Direct { path, .. }) => println!("{}", path),
            Some(ResolvedExec::Busybox { busybox_path, argv0 }) => {
                println!("{} -> {} (argv[0]={})", cmd, busybox_path, argv0);
            }
            None => {
                println!("{} not found (no standalone binary or /busybox mounted)", cmd);
                rc = 1;
            }
        }
    }
    rc
}

fn run_builtin(args: &[String], state: &mut ShellState) -> ShellFlow {
    let cmd = args[0].as_str();
    match cmd {
        "help" => ShellFlow::Continue(builtin_help()),
        "pwd" => {
            println!("{}", sh_getcwd());
            ShellFlow::Continue(0)
        }
        "cd" => {
            let target = args
                .get(1)
                .map(|s| s.as_str())
                .unwrap_or_else(|| state.get_env("HOME").unwrap_or("/"));
            let ret = sh_chdir(target);
            if ret < 0 {
                println!("cd: {}: errno {}", target, ret);
                ShellFlow::Continue(1)
            } else {
                ShellFlow::Continue(0)
            }
        }
        "ls" => ShellFlow::Continue(builtin_ls(args)),
        "cat" => ShellFlow::Continue(builtin_cat(args)),
        "echo" => ShellFlow::Continue(builtin_echo(args)),
        "mkdir" => {
            if args.len() <= 1 {
                println!("usage: mkdir <dir...>");
                return ShellFlow::Continue(1);
            }
            let mut rc = 0;
            for dir in &args[1..] {
                let r = sh_mkdir(dir);
                if r < 0 {
                    println!("mkdir: {}: errno {}", dir, r);
                    rc = 1;
                }
            }
            ShellFlow::Continue(rc)
        }
        "rm" => {
            let remove_dir = args.get(1).map(|s| s.as_str()) == Some("-r");
            let paths = if remove_dir { &args[2..] } else { &args[1..] };
            if paths.is_empty() {
                println!("usage: rm [-r] <path...>");
                return ShellFlow::Continue(1);
            }
            let mut rc = 0;
            for p in paths {
                let is_dir = matches!(sh_fstatat(p), Ok(st) if (st.mode & S_IFMT) == S_IFDIR);
                let r = sh_unlink(p, remove_dir || is_dir);
                if r < 0 {
                    println!("rm: {}: errno {}", p, r);
                    rc = 1;
                }
            }
            ShellFlow::Continue(rc)
        }
        "touch" => {
            if args.len() <= 1 {
                println!("usage: touch <file...>");
                return ShellFlow::Continue(1);
            }
            let mut rc = 0;
            for p in &args[1..] {
                let fd = sh_open(p, O_WRONLY | O_CREAT, 0o644);
                if fd < 0 {
                    println!("touch: {}: errno {}", p, fd);
                    rc = 1;
                } else {
                    sh_close(fd);
                }
            }
            ShellFlow::Continue(rc)
        }
        "stat" => ShellFlow::Continue(builtin_stat(args)),
        "uname" => ShellFlow::Continue(builtin_uname(args)),
        "ps" => ShellFlow::Continue(builtin_ps()),
        "net" | "ifconfig" => ShellFlow::Continue(builtin_net(args)),
        "explorer" => ShellFlow::Continue(builtin_explorer(args)),
        "env" => {
            for (k, v) in &state.envs {
                println!("{}={}", k, v);
            }
            ShellFlow::Continue(0)
        }
        "export" => {
            if args.len() <= 1 {
                for (k, v) in &state.envs {
                    println!("export {}={}", k, v);
                }
                return ShellFlow::Continue(0);
            }
            for item in &args[1..] {
                if let Some(eq) = item.find('=') {
                    state.set_env(&item[..eq], &item[eq + 1..]);
                } else {
                    state.set_env(item, "");
                }
            }
            ShellFlow::Continue(0)
        }
        "unset" => {
            for k in &args[1..] {
                state.unset_env(k);
            }
            ShellFlow::Continue(0)
        }
        "which" => ShellFlow::Continue(builtin_which(args, state)),
        "pid" => {
            println!("pid={} tid={} time={}ms", getpid(), gettid(), get_time());
            ShellFlow::Continue(0)
        }
        "clear" => {
            print!("\x1b[2J\x1b[H");
            flush();
            ShellFlow::Continue(0)
        }
        "selftest" => {
            let pid = fork();
            if pid == 0 {
                let code = run_bringup_checks();
                exit(code);
            } else if pid > 0 {
                let mut st = 0;
                waitpid(pid as usize, &mut st);
                ShellFlow::Continue(decode_wait_status(st))
            } else {
                println!("selftest: fork failed ({})", pid);
                ShellFlow::Continue(1)
            }
        }
        "exit" | "quit" | "poweroff" | "shutdown" => {
            let code = args
                .get(1)
                .and_then(|s| s.parse::<i32>().ok())
                .unwrap_or(0);
            ShellFlow::Exit(code)
        }
        _ => ShellFlow::Continue(1),
    }
}

fn apply_redirections(stage: &CommandStage) -> Result<(), isize> {
    if let Some(ref in_path) = stage.stdin_file {
        let fd = sh_open(in_path, O_RDONLY, 0);
        if fd < 0 {
            println!("nexys-sh: cannot open '{}': errno {}", in_path, fd);
            return Err(fd);
        }
        if sh_dup2(fd as usize, STDIN) < 0 {
            sh_close(fd);
            return Err(-1);
        }
        if fd as usize != STDIN {
            sh_close(fd);
        }
    }
    if let Some((ref out_path, append)) = stage.stdout_file {
        let mut flags = O_WRONLY | O_CREAT;
        flags |= if append { O_APPEND } else { O_TRUNC };
        let fd = sh_open(out_path, flags, 0o644);
        if fd < 0 {
            println!("nexys-sh: cannot open '{}': errno {}", out_path, fd);
            return Err(fd);
        }
        if sh_dup2(fd as usize, STDOUT) < 0 {
            sh_close(fd);
            return Err(-1);
        }
        if fd as usize != STDOUT {
            sh_close(fd);
        }
    }
    Ok(())
}

fn should_delegate_to_busybox(args: &[String]) -> bool {
    let Some(cmd) = args.first().map(|s| s.as_str()) else {
        return false;
    };
    if matches!(
        cmd,
        "sh" | "bash" | "/bin/sh" | "/bin/bash" | "/usr/bin/sh" | "/usr/bin/bash"
    ) {
        return true;
    }
    find_busybox().is_some()
        && matches!(cmd, "ls" | "cat" | "mkdir" | "rm" | "touch" | "stat" | "uname")
        && args.iter().skip(1).any(|arg| arg.starts_with('-'))
}

fn execute_pipeline(stages: &[CommandStage], state: &mut ShellState) -> ShellFlow {
    if stages.len() == 1 {
        let stage = &stages[0];
        let cmd = stage.args[0].as_str();
        let has_redir = stage.stdin_file.is_some() || stage.stdout_file.is_some();
        let route_to_busybox = should_delegate_to_busybox(&stage.args);
        if !has_redir && !route_to_busybox && !cmd.contains('/') && is_shell_builtin(cmd) {
            return run_builtin(&stage.args, state);
        }
    }

    let mut pipes: Vec<(usize, usize)> = Vec::new();
    for _ in 1..stages.len() {
        match sh_pipe() {
            Ok(pair) => pipes.push(pair),
            Err(e) => {
                println!("nexys-sh: pipe failed ({})", e);
                for &(r, w) in &pipes {
                    sh_close(r as isize);
                    sh_close(w as isize);
                }
                return ShellFlow::Continue(1);
            }
        }
    }

    let mut child_pids = Vec::<usize>::new();
    for (idx, stage) in stages.iter().enumerate() {
        let pid = fork();
        if pid < 0 {
            println!("nexys-sh: fork failed ({})", pid);
            continue;
        }
        if pid == 0 {
            if idx > 0 {
                let (r_fd, _) = pipes[idx - 1];
                let _ = sh_dup2(r_fd, STDIN);
            }
            if idx + 1 < stages.len() {
                let (_, w_fd) = pipes[idx];
                let _ = sh_dup2(w_fd, STDOUT);
            }
            for &(r, w) in &pipes {
                sh_close(r as isize);
                sh_close(w as isize);
            }
            if apply_redirections(stage).is_err() {
                exit(1);
            }
            let cmd = stage.args[0].as_str();
            let route_to_busybox = should_delegate_to_busybox(&stage.args);
            if !route_to_busybox && !cmd.contains('/') && is_shell_builtin(cmd) {
                let code = match run_builtin(&stage.args, state) {
                    ShellFlow::Continue(c) | ShellFlow::Exit(c) => c,
                };
                exit(code);
            }
            exec_external(&stage.args, state);
        }
        child_pids.push(pid as usize);
    }

    for &(r, w) in &pipes {
        sh_close(r as isize);
        sh_close(w as isize);
    }

    let mut last_code = 0;
    for pid in child_pids {
        let mut status = 0;
        let ret = waitpid(pid, &mut status);
        if ret == pid as isize {
            last_code = decode_wait_status(status);
        }
    }
    ShellFlow::Continue(last_code)
}

fn shell_main() -> i32 {
    let mut state = ShellState::new();
    println!("\n=== Nexys A7 Interactive Shell (nexys-sh) ===");
    if let Some(bb) = find_busybox() {
        println!("[nexys-sh] detected busybox at {} (routing sh/bash & PATH fallbacks)", bb);
    } else {
        println!("[nexys-sh] running with FakeFS root (type 'help'; ext4 /busybox routes once SD block driver is mounted)");
    }

    loop {
        let cwd = sh_getcwd();
        print_prompt(&cwd);
        let Some(line) = read_line(&mut state) else {
            return 0;
        };
        let tokens = match tokenize(&line, &state) {
            Ok(t) => t,
            Err(msg) => {
                println!("nexys-sh: syntax error: {}", msg);
                state.last_status = 2;
                continue;
            }
        };
        let commands = match split_commands(tokens) {
            Ok(c) => c,
            Err(msg) => {
                println!("nexys-sh: syntax error: {}", msg);
                state.last_status = 2;
                continue;
            }
        };
        for stages in commands {
            match execute_pipeline(&stages, &mut state) {
                ShellFlow::Continue(code) => state.last_status = code,
                ShellFlow::Exit(code) => return code,
            }
        }
    }
}

fn test_heap_and_fpu() {
    let mut nums: Vec<usize> = Vec::with_capacity(128);
    for i in 0..128 {
        nums.push(i * 3 + 1);
    }
    assert_eq!(nums.len(), 128);
    assert_eq!(nums[127], 127 * 3 + 1);

    let mut acc: f64 = 1.5;
    for i in 1..=8 {
        acc = acc * 1.25 + (i as f64) * 0.5;
        yield_();
    }
    let bits = acc.to_bits();
    assert!(bits != 0);
    println!(
        "[nexys-init] heap + FPU + yield OK (vec_last={}, f64_bits={:#x})",
        nums[127], bits
    );
}

fn test_timer() {
    let mut tv0 = TimeVal::new();
    let mut tv1 = TimeVal::new();
    assert_eq!(sys_get_time(&mut tv0, 0), 0);
    sleep(50);
    assert_eq!(sys_get_time(&mut tv1, 0), 0);
    let us0 = tv0.sec * 1_000_000 + tv0.usec;
    let us1 = tv1.sec * 1_000_000 + tv1.usec;
    assert!(us1 >= us0, "timer moved backwards");
    println!(
        "[nexys-init] timer OK (start={}us, end={}us, delta={}us)",
        us0,
        us1,
        us1 - us0
    );
}

fn test_mmap_fork_cow_pipe() {
    const PROT_RW: usize = 0x1 | 0x2;
    const MAP_PRIVATE_ANON: usize = 0x02 | 0x20;
    const LEN: usize = 4096 * 2;

    let addr = syscall6(
        SYSCALL_MMAP,
        [0, LEN, PROT_RW, MAP_PRIVATE_ANON, (-1isize) as usize, 0],
    );
    assert!(addr > 0, "anon mmap failed: {}", addr);
    let ptr = addr as usize as *mut u64;
    unsafe {
        ptr.write_volatile(0xCAFE_BABE_1234_5678);
        assert_eq!(ptr.add(512).read_volatile(), 0);
        ptr.add(512).write_volatile(0x1111_2222_3333_4444);
    }

    let (r_fd, w_fd) = sh_pipe().expect("pipe failed");
    let pid = fork();
    assert!(pid >= 0, "fork failed: {}", pid);
    if pid == 0 {
        sh_close(r_fd as isize);
        unsafe {
            ptr.write_volatile(0x5555_6666_7777_8888);
            ptr.add(512).write_volatile(0x9999_AAAA_BBBB_CCCC);
        }
        let msg = b"NEXYS_OK";
        let wrote = write(w_fd, msg);
        assert_eq!(wrote, msg.len() as isize);
        sh_close(w_fd as isize);
        exit(0);
    }

    sh_close(w_fd as isize);
    let mut recv = [0u8; 8];
    let mut total = 0usize;
    while total < recv.len() {
        let n = read(r_fd, &mut recv[total..]);
        assert!(n > 0, "pipe read failed: {}", n);
        total += n as usize;
    }
    sh_close(r_fd as isize);
    assert_eq!(&recv, b"NEXYS_OK");

    unsafe {
        assert_eq!(ptr.read_volatile(), 0xCAFE_BABE_1234_5678);
        assert_eq!(ptr.add(512).read_volatile(), 0x1111_2222_3333_4444);
    }

    let mut status: i32 = -1;
    let waited = waitpid(pid as usize, &mut status);
    assert_eq!(waited, pid);
    assert_eq!(munmap(addr as usize, LEN), 0);
    println!(
        "[nexys-init] mmap + fork COW + pipe + munmap OK (va={:#x}, child_pid={}, wstatus={:#x})",
        addr, pid, status
    );
}

fn run_bringup_checks() -> i32 {
    println!(
        "[nexys-init] bring-up self-test start (pid={}, tid={})",
        getpid(),
        gettid()
    );
    test_heap_and_fpu();
    test_timer();
    test_mmap_fork_cow_pipe();
    println!("[nexys-init] ALL BRING-UP CHECKS PASSED");
    0
}

fn spawn_shell_child() -> isize {
    let pid = fork();
    if pid == 0 {
        let code = shell_main();
        exit(code);
    }
    pid
}

#[no_mangle]
pub fn main() -> i32 {
    let test_pid = fork();
    if test_pid == 0 {
        let code = run_bringup_checks();
        exit(code);
    }
    if test_pid < 0 {
        println!("[nexys-init] fork runner failed: {}", test_pid);
        return 1;
    }
    let mut status: i32 = 0;
    loop {
        let got = wait(&mut status);
        if got == test_pid {
            break;
        }
    }

    let mut shell_pid = spawn_shell_child();
    if shell_pid < 0 {
        println!("[nexys-init] failed to start shell: {}", shell_pid);
        return 1;
    }

    loop {
        let got = wait(&mut status);
        if got == shell_pid {
            let code = decode_wait_status(status);
            if code == 0 {
                return 0;
            }
            println!("[nexys-init] shell exited (code={}), respawning...", code);
            shell_pid = spawn_shell_child();
            if shell_pid < 0 {
                return 1;
            }
        }
    }
}
