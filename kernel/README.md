# OSOSOS

## 项目描述

OSOSOS 是一款基于 Rust 语言开发的单核宏内核操作系统，支持 RISC-V 64（RV64GC）和
LoongArch 64（LA64）两种指令集架构。项目以 rCore-Tutorial v3 的 chapter8 为起点
（<https://github.com/LearningOS/rCore-Tutorial-Code/tree/main/ch8>），在此基础上
进行了全栈重构与自研扩展——除少量启动汇编与第三方库外，内核主体近万行代码均为原创实现，
涵盖进程管理、内存管理、文件系统、信号处理、网络协议栈、同步原语等完整操作系统核心功能。

指导老师：蔡朝晖

队员：
- **黄羽翔**（2024302061069@whu.edu.cn）：项目架构设计，文件系统，进程调度，网络通信，项目文档编写、视频讲解
- **易守拙**（yishouzhuo@whu.edu.cn）：信号机制，完善 LTP 测例，完善所需 syscall，项目文档编写
- **汤赵鹏**（m19503315508@163.com）：LoongArch 实现，内存管理，IO 性能优化，缓存机制实现，优化工作，项目文档编写

## 完成情况

初赛加权后 **2171.7229 分**，完成了除 cyclictest 之外的全部功能测试。

线上决赛加权后 **438.20 分**

## 项目结构

```
oskernel2026-ososos/
├── docs/                         # 发布文档（PDF / PPTX）
├── docs_source/                  # 文档 LaTeX 源码 & 流程图
├── r-core/                       # 内核源码 & 构建系统
│   ├── os/src/                   # ★ 内核主 crate（~26,600 行 Rust）
│   │   ├── task/                 # 进程 & 线程管理（PCB/TCB/调度器/信号/凭证）
│   │   ├── mm/                   # 内存管理（Sv39/LA 页表、帧分配、CoW、懒分配）
│   │   ├── fs/                   # VFS + ext4/pipe/proc/socket/devfs/mqueue 等
│   │   ├── syscall/              # 103 个系统调用实现
│   │   ├── sync/                 # UPSafeCell / Mutex / Condvar / Semaphore
│   │   ├── trap/                 # 异常 & 中断 & 系统调用入口
│   │   ├── drivers/              # VirtIO 块设备（RV MMIO / LA PCI）
│   │   ├── entry-rv.asm / entry-la.asm  # 汇编入口
│   │   └── linker-rv.ld / linker-la.ld  # 链接脚本
│   ├── user/                     # 用户态程序（initproc / idleproc / 测例列表）
│   ├── lwext4_rust/              # ext4 文件系统 Rust FFI 封装
│   ├── isomorphic_drivers/       # AHCI 驱动
│   ├── virtio-drivers/           # RISC-V MMIO VirtIO 驱动
│   ├── virtio-drivers-la/        # LoongArch PCI VirtIO 驱动
│   ├── riscv/                    # RISC-V 寄存器定义 crate
│   └── bootloader/               # RustSBI 固件
├── Makefile                      # 顶层构建（make rv / make la / make submit）
└── casesall.txt                  # 全部 LTP 测试用例列表
```

## macOS 上读取 sdcard.img

```bash
# 修复文件系统（首次可能需要）
/opt/homebrew/opt/e2fsprogs/sbin/e2fsck -fy sdcard-rv.img

# 列目录
/opt/homebrew/opt/e2fsprogs/sbin/debugfs -R "ls -p /路径/" sdcard-rv.img

# 读文件内容
/opt/homebrew/opt/e2fsprogs/sbin/debugfs -R "cat /路径/文件" sdcard-rv.img

# 搜索字符串
strings sdcard-rv.img | grep "关键词" | sort -u
```

## VisionFive 2

使用 `visionfive2-sd` 轮询驱动构建 VF2 内核：

```bash
make vf2
```

产物为 `kernel-vf2`。内核链接地址仍为 `0x80200000`，引导固件需要把内核加载到该地址，并按 RISC-V SBI 启动约定在 `a0`、`a1` 中传入 hart ID 和有效 FDT 地址。SD 卡使用从 LBA 0 开始的裸 ext4 rootfs，不解析分区表。

## 2K1000

指定编译参数构建 2K1000 内核：

```bash
make la BOARD=2k1000
```

产物为 `kernel-la`。具体`bootm`方式详见决赛文档。

## 文档 & 演示

- [决赛设计文档](docs/决赛文档.pdf)
- [决赛文档 TeX 源码](docs_source/template.tex)
- [内核设计与优化文档](docs/内核设计与优化文档.pdf)
- [内核设计与优化文档 TeX 源码](docs_source_multi/template.tex)
- [决赛汇报视频（仓库压缩包）](docs/决赛汇报.7z)
- [决赛汇报视频（百度网盘）](https://pan.baidu.com/s/1puuC8nW_Oafj7rJ3SxTLig)提取码：1893
- [决赛演示 PPT](docs/OSOSOS（决赛）.pptx)

- [初赛设计文档](docs/初赛文档.pdf)
- [初赛演示 PPT](docs/OSOSOS（初赛）.pptx)
- [初赛演示视频（百度网盘）](https://pan.baidu.com/s/1SOCI6iub_ebbDlRjs6yaUA) 提取码：1893
- [演示视频备用（OneDrive）](https://1drv.ms/f/c/b31c72ab1a50aac8/IgDFoJMU2tZ_S4EoCq-2AhukAWMipEamhRgHl7EF7L0XqYQ?e=kApdgn)

## 实现参考 & 致谢

- [rCore-Tutorial v3](https://github.com/rcore-os/rCore-Tutorial-v3) — 项目起始基线.由组员自行实现的rcore实验位于[这个仓库]( https://github.com/LearningOS/2026s-rcore-Larryyyyyyy)
- [rCoreloongArch-tutorial](https://godones.github.io/rCoreloongArch/) — LoongArch 移植参考
- [NoAxiom-OS](https://gitlab.eduxiji.net/T202510336995214/noaxiom) — 总线接口参考
- [RustOsWhu](https://gitlab.eduxiji.net/T202510486995158/OSKernel2025-rustoswhu) — 借鉴和参考了其中有关2K1000上板的经验。
- [广东龙芯2K1000星云板用户手册V1.2](https://file.loongfans.cn/BoardDoc/2K1000LA%E6%98%9F%E4%BA%91%E6%9D%BF/%E5%B9%BF%E4%B8%9C%E9%BE%99%E8%8A%AF2K1000%E6%98%9F%E4%BA%91%E6%9D%BF%E7%94%A8%E6%88%B7%E6%89%8B%E5%86%8CV1.2.pdf): 辅助熟悉2K1000板构成和使用方法。
- [lwext4](https://github.com/gkostka/lwext4) — ext4 文件系统 C 实现
- Linux 内核 — 系统调用语义、信号机制、VFS 架构参考
