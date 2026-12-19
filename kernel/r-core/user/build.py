import os

base_address = 0x80400000
step = 0x20000
linker = "src/linker.ld"

target = os.getenv("TARGET", "")
target_arg = f"--target {target}" if target else ""
build_std_arg = ""
if "loongarch64-unknown-none" in target:
    build_std_arg = (
        "-Z build-std=core,alloc,compiler_builtins "
        "-Z build-std-features=compiler-builtins-mem"
    )

app_id = 0
apps = os.listdir("build/app")
apps.sort()
chapter = os.getenv("CHAPTER")
mode = os.getenv("MODE", default = "release")
if mode == "release" :
	mode_arg = "--release"
else :
    mode_arg = ""

for app in apps:
    app = app[: app.find(".")]
    os.system(
        "cargo rustc %s --bin %s %s %s -- -Clink-args=-Ttext=%x"
        % (build_std_arg, app, mode_arg, target_arg, base_address + step * app_id)
    )
    print(
        "[build.py] application %s start with address %s"
        % (app, hex(base_address + step * app_id))
    )
    if chapter == '3':
        app_id = app_id + 1
