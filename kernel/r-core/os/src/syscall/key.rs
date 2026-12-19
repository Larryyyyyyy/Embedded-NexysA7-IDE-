//! key 相关系统调用

use crate::task::current_process;
use crate::syscall::errno::*;

/// request_key 系统调用（桩：不支持密钥管理）
pub fn sys_request_key(_type: *const u8, _description: *const u8, _callout_info: *const u8, _dest_keyring: i32) -> isize {
    trace!("sys_request_key: Process {}", current_process().getpid());
    -ENOSYS
}

/// keyctl 系统调用：密钥管理操作
pub fn sys_keyctl(cmd: i32, _arg2: usize, _arg3: usize, _arg4: usize, _arg5: usize) -> isize {
    trace!("sys_keyctl: Process {} cmd={}", cmd, current_process().getpid());
    const KEYCTL_GET_KEYRING_ID: i32 = 0;
    const KEYCTL_JOIN_SESSION_KEYRING: i32 = 1;
    const KEYCTL_UPDATE: i32 = 2;
    const KEYCTL_REVOKE: i32 = 3;
    const KEYCTL_CHOWN: i32 = 4;
    const KEYCTL_SETPERM: i32 = 5;
    const KEYCTL_DESCRIBE: i32 = 6;
    const KEYCTL_CLEAR: i32 = 7;
    const KEYCTL_SET_REQKEY_KEYRING: i32 = 14;
    match cmd {
        KEYCTL_GET_KEYRING_ID | KEYCTL_JOIN_SESSION_KEYRING | KEYCTL_SET_REQKEY_KEYRING => 0,
        KEYCTL_UPDATE | KEYCTL_REVOKE | KEYCTL_CHOWN | KEYCTL_SETPERM | KEYCTL_DESCRIBE | KEYCTL_CLEAR => {
            -EPERM
        }
        _ => -ENOSYS,
    }
}
/// add_key 系统调用：向内核添加密钥
/// 校验 key type 和 payload 长度，未完整实现密钥管理子系统
pub fn sys_add_key(_type: *const u8, _description: *const u8, _payload: *const u8, plen: usize, _keyring: i32) -> isize {
    trace!("sys_add_key: Process {} type {} description {} payload {} plen {} keyring {}", current_process().getpid(), _type as usize, _description as usize, _payload as usize, plen, _keyring);
    let type_str = match current_process().inner_exclusive_access().memory_set.translated_str(_type) {
        Ok(s) => s,
        Err(e) => return e,
    };
    match type_str.as_str() {
        "keyrings" => {
            if plen == 0 { 0 } else { -22 }
        }
        "user" | "logon" => {
            if plen > 0 && plen <= 32767 { 0 } else { -22 }
        }
        "big_key" => {
            if plen > 0 && plen <= 1048575 { 0 } else { -22 }
        }
        _ => -ENOSYS, // 不支持的类型（asymmetric、cifs.*、pkcs7_test、rxrpc* 等）
    }
}
