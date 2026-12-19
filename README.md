# Embedded-NexysA7-IDE

## 项目描述

Embedded-NexysA7-IDE（[Larryyyyyyy/Embedded-NexysA7-IDE-](https://github.com/Larryyyyyyy/Embedded-NexysA7-IDE-)） 是一个面向 **Digilent Nexys A7-100T** FPGA 开发板的嵌入式 RISC-V 系统与板载在线 IDE 项目。项目以第三方开源 SoC 工程 [vivado-risc-v](https://github.com/eugene-tarassov/vivado-risc-v) 提供的 Rocket Chip RV64GC 硬件位流为基础，将自研 RV64GC Rust 宏内核操作系统部署至真机运行，并在板载集成编译器与汇编/链接工具链之上，构建了可通过以太网在 PC 浏览器访问的 **在线 Compiler Explorer IDE**。

系统核心组成如下：

- **SoC 硬件与位流下载**（`advance/`、`vivado-risc-v/`）：

  借助第三方库 `vivado-risc-v` release 提供的 `riscv-nexys-a7-100t.bit` 位流，在 Nexys A7-100T 上构建包含 RV64GC Rocket Chip 核心、128 MiB DDR2、AXI-UART、AXI-SD（`mmc0@60000000`）与 AXI-Ethernet（`eth0@60020000`）的完整 SoC；通过 `advance/` 目录配合 PlatformIO 与 `zadig-2.8.exe` 完成位流烧录。

- **自研操作系统内核与驱动**（`kernel/`）：

  基于个人前期操作系统内核项目重构适配，新增真机 AXI-SD DMA 块设备驱动（支持从 SD 卡第 2 分区自动挂载 ext4 根文件系统）、AXI-Ethernet RMII 网卡与 MDIO PHY 驱动、零依赖内核态 `Ethernet / ARP / IPv4 / ICMP / TCP` 协议栈及 `/dev/netctl` 控制节点，支持标准 POSIX `socket` 网络服务。

- **用户态交互 Shell 与在线 IDE 应用**（`initproc-nexys`、`explorer_ui.html`）：

  板载串口交互式 Shell `nexys-sh` 内置 `net`、`explorer` 等命令。在板端启动 `explorer 8080` 后，用户可通过网线直连并在电脑浏览器访问 `http://192.168.10.2:8080`，在线完成源码编辑、SD 卡文件浏览与保存，以及板端实时的「编译 -> 汇编 -> 链接 -> 运行」流水线，查看 RV64 汇编高亮、运行输出、分阶段耗时及系统状态。

- **板载编译工具链与制盘区**（`prepare/`）：

  包含部署在 SD 卡第 2 分区 ext4 根目录的全套板载用户态工具，核心编译器 `compiler` 源自自研编译原理课程项目 [Aegleseeker-Compiler](https://github.com/Aegleseeker-Compile-Lesson-Experiment/Compiler/tree/main)，`as` 与 `ld` 基于现有 Bootlin RISC-V 工具链静态交叉编译生成，开箱即用。

## 项目结构

`main` 分支：

```
Embedded-NexysA7-IDE-/
├── advance/                               # PlatformIO 位流烧录工程
│   ├── .vscode/
│   ├── .gitignore
│   ├── platformio.ini                     # PlatformIO 配置（board = swervolf_nexys）
│   └── riscv-nexys-a7-100t.bit            # 来自 vivado-risc-v release 的 FPGA 位流
├── kernel/                                # 自研 RV64GC Rust 内核源码与用户态应用
│   ├── r-core/
│   │   ├── os/src/                        # 内核源码
│   │   │   ├── boards/nexys.rs            # Nexys A7 板级支持与 FDT 解析
│   │   │   ├── drivers/block/axi_sd.rs    # AXI-SD (mmc0) DMA 轮询驱动
│   │   │   ├── drivers/net/axi_eth.rs     # AXI-Ethernet (eth0) + MDIO PHY 驱动
│   │   │   ├── net/                       # 内核轻量级 ARP/IPv4/ICMP/TCP 协议栈
│   │   │   ├── fs/                        # VFS、lwext4 ext4、/proc 与 /dev/netctl
│   │   │   └── syscall/                   # 系统调用实现(含 socket 网络支持)
│   │   ├── user/src/bin/                  # 用户态程序
│   │   │   ├── initproc-nexys.rs          # nexys-sh 交互 Shell、net 与 explorer 服务
│   │   │   └── explorer_ui.html           # 板载在线 IDE 前端页面
│   │   ├── lwext4_rust/                   # ext4 文件系统封装
│   │   └── ...
│   ├── Makefile                           # 内核构建入口(make nexys / make run-nexys)
│   ├── kernel-nexys                       # 构建生成的内核 ELF
│   └── kernel-nexys.bin                   # 用于打包进 OpenSBI 的内核裸二进制
├── prepare/                               # SD 卡第 2 分区(ext4 rootfs)制盘内容
│   ├── lib/
│   │   └── ld-linux-riscv64-lp64d.so.1    # RISC-V 64 动态链接器
│   ├── third_party/
│   │   └── larry                          # 文法/辅助配置
│   ├── as                                 # Bootlin 工具链静态交叉编译得到的汇编器
│   ├── busybox                            # 常用用户态命令工具集
│   ├── compiler                           # 来自 Aegleseeker-Compiler 的编译器二进制
│   ├── ld                                 # Bootlin 工具链静态交叉编译得到的链接器
│   ├── runtime.o                          # 在线编译链接所需的最小运行时目标文件
│   └── test.c                             # 默认示例源码
├── vivado-risc-v/                         # 第三方库：RISC-V FPGA SoC 与 OpenSBI 移植
├── zadig-2.8.exe                          # Windows USB 驱动安装/替换工具(WinUSB)
└── README.md                              # 本文件
```

## 运行说明

以下构建步骤基于 `Ubuntu (WSL)`，烧录与板端联调步骤基于 `Windows 11 + Digilent Nexys A7-100T`，可以完整构建、下板并体验本项目功能。

**环境构建**

1. **WSL / Ubuntu 编译与制盘依赖**

```shell
sudo apt update
sudo apt install -y build-essential curl git util-linux dosfstools mtools e2fsprogs gcc-riscv64-unknown-elf gcc-riscv64-linux-gnu
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
source "$HOME/.cargo/env"
```

内核工具链与目标平台由 `kernel/r-core/rust-toolchain.toml` 自动指定为 `nightly-2024-05-01`（含 `riscv64gc-unknown-none-elf` 与 `llvm-tools-preview`）。

2. **Windows 侧工具与硬件准备**

- **VS Code + PlatformIO IDE 插件**：用于打开 `advance/` 并向 Nexys A7 下载 FPGA 位流；
- **Zadig（仓库根目录自带 `zadig-2.8.exe`）**：用于在 Windows 下将 Nexys A7 FTDI 调试芯片的 JTAG 通道替换为 `WinUSB` 驱动；
- **Rufus**：用于将整盘镜像 `nexys-sd.img` 写入 MicroSD 卡；
- **PuTTY**：串口调试终端（波特率 `115200`，需关闭流控 `Flow control: None`）；
- **硬件连接件**：Digilent Nexys A7-100T 开发板、MicroSD 卡与 USB 读卡器、Micro-USB 数据线、直连网线（若电脑无自带 RJ45 网口，可使用 **USB / Type-C 以太网拓展坞**）。

3. **`prepare/` 编译工具链获取说明**

仓库 `prepare/` 目录已预置好可直接制盘的二进制文件；如需自行重新构建：

- **`compiler`**：来自本团队前置项目 [Aegleseeker-Compiler](https://github.com/Aegleseeker-Compile-Lesson-Experiment/Compiler/tree/main)（基于《编译系统实践》实现的 $\text{RISC-V}$ 编译器）。在其仓库中采用 RISC-V 64 交叉编译器构建源码即可得到板端可执行的 `compiler`。
- **`as` 与 `ld`**：利用现有 **Bootlin** RISC-V 64 工具链对 GNU `binutils` 进行静态交叉编译得到，确保无需复杂运行时共享库即可直接在板载最小 ext4 根文件系统上运行。

**项目部署**

获取本项目（`main` 分支）：

```shell
git clone https://github.com/Larryyyyyyy/Embedded-NexysA7-IDE-.git
cd Embedded-NexysA7-IDE-
```

---

**构建内核与 OpenSBI 引导镜像**

1. **构建 Nexys 内核（在 `kernel/` 目录执行）**

```shell
cd kernel
make nexys
```

如果需要指定内核日志输出等级，可执行：

```shell
LOG=INFO make nexys
```

若需要纯离线构建，可追加 `OFFLINE=1` 参数；构建产物为 `kernel/kernel-nexys` 与 `kernel/kernel-nexys.bin`。

2. **将内核打包进 OpenSBI 生成 `boot.elf`**

```shell
cd ../vivado-risc-v
make -C opensbi \
  CROSS_COMPILE=riscv64-linux-gnu- \
  PLATFORM=vivado-risc-v \
  FW_PAYLOAD_PATH="$(realpath ../kernel/kernel-nexys.bin)" \
  -j4
```

复制生成最终的引导 ELF 文件至项目根目录：

```shell
cp opensbi/build/platform/vivado-risc-v/firmware/fw_payload.elf ../boot.elf
```

**制作 SD 卡整盘镜像**

回到项目根目录创建 256 MiB 空白整盘镜像并写入 MBR 分区表（第 1 分区 FAT32 用于存放 `boot.elf`，第 2 分区 ext4 作为板载根文件系统）：

```shell
cd ..
rm -f nexys-sd.img part1.fat32 part2.ext4
truncate -s 256M nexys-sd.img
sfdisk nexys-sd.img << 'EOF'
label: dos
unit: sectors
start=2048, size=131072, type=c, bootable
start=133120, size=391168, type=83
EOF
```

制作第 1 分区（FAT32）并写入 `boot.elf`：

```shell
truncate -s $((131072 * 512)) part1.fat32
mkfs.vfat -F 32 -n BOOT part1.fat32
mcopy -i part1.fat32 boot.elf ::/boot.elf
mdir -i part1.fat32 ::/
```

准备第 2 分区（ext4）根目录文件并生成镜像（针对新版 `e2fsprogs` 关闭 `lwext4` 不兼容的扩展特性）：

```shell
chmod +x prepare/compiler prepare/as prepare/ld prepare/busybox prepare/lib/ld-linux-riscv64-lp64d.so.1

MKFS_OPTS=""
if mkfs.ext4 -V 2>&1 | grep -qE "1\.4[7-9]|1\.[5-9]"; then
    MKFS_OPTS="-O ^metadata_csum_seed,^orphan_file"
fi
truncate -s $((391168 * 512)) part2.ext4
mkfs.ext4 -F -L rootfs $MKFS_OPTS -d prepare part2.ext4
```

将两个分区镜像拼回整盘镜像 `nexys-sd.img` 并清理临时文件：

```shell
dd if=part1.fat32 of=nexys-sd.img bs=512 seek=2048 conv=notrunc status=none
dd if=part2.ext4  of=nexys-sd.img bs=512 seek=133120 conv=notrunc status=none
rm -f part1.fat32 part2.ext4
```

**下板步骤与硬件连接**

1. **写入 SD 卡**：将 MicroSD 卡通过读卡器连接电脑，打开 **Rufus**，选择构建好的 `nexys-sd.img` 写入 SD 卡；完成后弹出读卡器并将 SD 卡插入 Nexys A7 开发板的 MicroSD 卡槽。

   > 后续若只重新编译内核，可直接把新的 `boot.elf` 复制覆盖到 Windows 可见 FAT32 分区根目录即可，无需重刷整卡。

2. **替换 USB 驱动**：用 Micro-USB 线将 Nexys A7 的 `PROG/UART` 接口连接电脑并拨动开关上电。若 PlatformIO 首次无法识别板载 JTAG：

   - 以管理员权限运行根目录下的 `zadig-2.8.exe`；
   - 点击菜单 `Options -> List All Devices`；
   - 选择 `Digilent USB Device (Interface 0)`，将右侧目标驱动选为 `WinUSB` 并点击替换。

3. **烧录 FPGA 位流**：

   - 使用 VS Code 打开 `advance/` 目录；
   - 打开 `advance/platformio.ini`，确认 `board_build.bitstream_file` 指向本仓库中的 `./riscv-nexys-a7-100t.bit`（按自己本机实际路径修改）；
   - 点击 PlatformIO 面板的 **Upload Bitstream**。

4. **连接网线与配置 PC 端静态 IP**：
   - 使用网线连接 Nexys A7 的 RJ45 网口与电脑（若电脑本身无网口，可通过 **USB / Type-C 以太网拓展坞** 连接，本地测试即通过拓展坞完成）；
   - 在 Windows「网络适配器 / 以太网」设置中将该网卡的 **IPv4** 配置为同网段静态地址：
     - IP 地址：`192.168.10.1`
     - 子网掩码：`255.255.255.0`
     - 默认网关：留空即可

5. **开启 PuTTY 串口终端**：

   - 在 Windows 设备管理器查看 Nexys A7 映射的 `COM` 端口号；
   - 打开 PuTTY，选择 **Serial**，波特率设为 `115200`，并在左侧 `Connection -> Serial` 中将 `Flow control` 修改为 `None`；
   - 连接串口后即可看到 `RISC-V 64, Boot ROM V3.9` 从 SD 卡加载 `boot.elf`、OpenSBI 引导、内核自检并最终进入交互提示符 `nexys:/$`。

**基本功能**

进入 PuTTY 的 `nexys:/$` 控制台后，依次执行以下命令确认网卡链路并启动在线 IDE 服务：

```shell
net                                        # 查看 eth0 MAC、IP（默认 192.168.10.2）与网线 LINK 状态
explorer 8080                              # 在 8080 端口启动板载 Compiler Explorer HTTP 服务
```

在电脑浏览器访问：

```text
http://192.168.10.2:8080
```

即可使用 **NEXYS A7 · RV64GC Explorer**：

- **源码编辑与文件管理**：左侧边栏可直接加载、编辑并保存 SD 卡 ext4 根目录下的源文件，右上角支持切换内置示例（`Sum 1..100`、`Fibonacci`、`GCD`、`Count Primes`、`Collatz Steps`）；
- **板载编译与运行**：点击 **Compile & Run**（或 `Ctrl + Enter`），开发板实时串联调用 `/compiler -asm`、`/as`、`/ld` 与 `/runtime.o` 生成 ELF 并在 FPGA 上执行，右侧支持查看 **RV64 ASM** 汇编高亮、**Output** 运行结果、**Pipeline** 耗时统计及 **Board Info** 系统监控。

**额外功能**

除网页端 IDE 外，也可以直接在串口 Shell 中使用板载编译工具链独立编译运行程序：

```shell
./compiler -asm < test.c > out.s
./as -march=rv64gc -mabi=lp64d out.s -o out.o
./ld -static -e _start runtime.o out.o -o a.out
./a.out
```
