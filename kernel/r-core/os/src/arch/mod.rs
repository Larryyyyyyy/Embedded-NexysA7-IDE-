//! Architecture-specific modules.

pub mod info;

/// 打印架构信息（供 rust_main 调用）
pub use info::print_arch_info;
