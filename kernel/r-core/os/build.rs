static TARGET_PATH: &str = "../user/target/riscv64gc-unknown-none-elf/release/";

fn main() {
    println!("cargo:rerun-if-changed=../user/src/");
    println!("cargo:rerun-if-changed={}", TARGET_PATH);
    println!("cargo:rustc-check-cfg=cfg(board, values(\"qemu\", \"2k1000\"))");
    let board = std::env::var("BOARD").unwrap_or_else(|_| "qemu".into());
    match board.as_str() {
        "2k1000" => {
            println!("cargo:rustc-cfg=board=\"2k1000\"");
        }
        "qemu" => {
            println!("cargo:rustc-cfg=board=\"qemu\"");
        }
        // vf2 / nexys 由 cargo feature 控制(Makefile 传入 --features board-vf2 / board-nexys),无需额外 cfg
        "vf2" | "nexys" => {}
        other => panic!("unsupported BOARD={other}"),
    }
}
