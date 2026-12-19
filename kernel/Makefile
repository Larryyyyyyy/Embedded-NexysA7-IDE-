BOARD ?= qemu
MODE := release
OFFLINE ?=
export OFFLINE
TARGET := riscv64gc-unknown-none-elf
TARGET_LA := loongarch64-unknown-none
KERNEL_ELF := kernel-rv
KERNEL_LA := kernel-la

ifeq ($(OFFLINE),1)
export CARGO_NET_OFFLINE := true
CARGO_BUILD_ARGS := --offline --locked
else
CARGO_BUILD_ARGS :=
endif

ifneq ($(OFFLINE),1)
LA_UPDATE := cd r-core/os && cargo update -p loongArch64 --precise 0.2.4
endif

ifeq ($(BOARD),vf2)
RV_FEATURES := --features board-vf2
KERNEL_ELF := kernel-vf2
else ifeq ($(BOARD),nexys)
RV_FEATURES := --features board-nexys
KERNEL_ELF := kernel-nexys
endif

ifeq ($(MODE), release)
	MODE_ARG := --release
endif

# nightly-2024-05-01 ships broken prebuilt compiler_builtins for loongarch64-unknown-none
BUILD_STD_LA := -Z build-std=core,alloc,compiler_builtins -Z build-std-features=compiler-builtins-mem

.PHONY: all submit rv vf2 nexys la test-rv kernel-rv test-la kernel-la run-rv run-nexys run-la debug-la debug-rv debug-nexys

all: submit

submit: rv la

rv: test-rv kernel-rv

vf2:
	@$(MAKE) rv BOARD=vf2

nexys:
	@$(MAKE) rv BOARD=nexys

la: test-la kernel-la

kernel-rv:
	@echo Platform: $(BOARD) TARGET: $(TARGET)
	@make -C r-core/os env
	@cd r-core/os && BOARD=$(BOARD) cargo build $(CARGO_BUILD_ARGS) $(MODE_ARG) --target $(TARGET) $(RV_FEATURES)
	@cp r-core/os/target/$(TARGET)/$(MODE)/os $(KERNEL_ELF)
ifeq ($(BOARD),nexys)
	@rust-objcopy --binary-architecture=riscv64 $(KERNEL_ELF) --strip-all -O binary $(KERNEL_ELF).bin
	@ls -lh $(KERNEL_ELF) $(KERNEL_ELF).bin
endif

test-rv:
	@cd r-core/user && make clean && make build BASE=2 TARGET=$(TARGET)
	@cp r-core/user/target/$(TARGET)/$(MODE)/initproc r-core/os/src/initproc
	@cp r-core/user/target/$(TARGET)/$(MODE)/initproc-chu r-core/os/src/initproc-chu
	@cp r-core/user/target/$(TARGET)/$(MODE)/idleproc r-core/os/src/idleproc
	@cp r-core/user/target/$(TARGET)/$(MODE)/initproc-nexys r-core/os/src/initproc-nexys

kernel-la:
	@echo Platform: $(BOARD) TARGET: $(TARGET_LA)
	@make -C r-core/os env
	@$(LA_UPDATE)
	@cd r-core/os && BOARD=$(BOARD) cargo build $(CARGO_BUILD_ARGS) $(MODE_ARG) --target $(TARGET_LA) $(BUILD_STD_LA)
	@cp r-core/os/target/$(TARGET_LA)/$(MODE)/os $(KERNEL_LA)

test-la:
	@cd r-core/user && make clean && make build BASE=2 TARGET=$(TARGET_LA)
	@cp r-core/user/target/$(TARGET_LA)/$(MODE)/initproc r-core/os/src/initproc
	@cp r-core/user/target/$(TARGET_LA)/$(MODE)/initproc-chu r-core/os/src/initproc-chu
	@cp r-core/user/target/$(TARGET_LA)/$(MODE)/idleproc r-core/os/src/idleproc

run-rv:
	@test -f $(KERNEL_ELF) || (echo "Error: $(KERNEL_ELF) not found. Run 'make rv' first." && exit 1)
	@qemu-system-riscv64 -machine virt -kernel $(KERNEL_ELF) -m 16G -nographic -smp 8 -bios default \
		-drive file=sdcard-rv.img,if=none,format=raw,id=x0 \
		-device virtio-blk-device,drive=x0,bus=virtio-mmio-bus.0 -no-reboot \
		-device virtio-net-device,netdev=net -netdev user,id=net \
		-rtc base=utc

run-nexys:
	@test -f kernel-nexys || (echo "Error: kernel-nexys not found. Run 'make nexys' first." && exit 1)
	@qemu-system-riscv64 -machine virt -kernel kernel-nexys -m 128M -nographic -smp 1 -bios default \
		-no-reboot -rtc base=utc

run-la:
	@test -f $(KERNEL_LA) || (echo "Error: $(KERNEL_LA) not found. Run 'make la' first." && exit 1)
	@qemu-system-loongarch64 -kernel $(KERNEL_LA) -m 36G -nographic -smp 12 \
		-drive file=sdcard-la.img,if=none,format=raw,id=x0 \
		-device virtio-blk-pci,drive=x0 -no-reboot \
		-device virtio-net-pci,netdev=net0 \
		-netdev user,id=net0 \
		-rtc base=utc

debug-la:
	@test -f $(KERNEL_LA) || (echo "Error: $(KERNEL_LA) not found. Run 'make kernel-la MODE=debug' first." && exit 1)
	@(qemu-system-loongarch64 -kernel $(KERNEL_LA) -m 2G -nographic -smp 1 \
		-drive file=sdcard-la.img,if=none,format=raw,id=x0 \
		-device virtio-blk-pci,drive=x0 -no-reboot \
		-device virtio-net-pci,netdev=net0 \
		-netdev user,id=net0 \
		-rtc base=utc -S -gdb tcp::1234 & \
	QEMU_PID=$$!; sleep 1; \
	gdb-multiarch $(KERNEL_LA) \
		-ex 'set architecture Loongarch64' \
		-ex 'directory r-core/os/src' \
		-ex 'target remote :1234'; \
	kill $$QEMU_PID 2>/dev/null || true)

debug-rv:
	@test -f $(KERNEL_ELF) || (echo "Error: $(KERNEL_ELF) not found. Run 'make kernel-rv MODE=debug' first." && exit 1)
	@(qemu-system-riscv64 -machine virt -kernel $(KERNEL_ELF) -m 2G -nographic -smp 1 -bios default \
		-drive file=sdcard-rv.img,if=none,format=raw,id=x0 \
		-device virtio-blk-device,drive=x0,bus=virtio-mmio-bus.0 -no-reboot \
		-device virtio-net-device,netdev=net -netdev user,id=net \
		-rtc base=utc -S -gdb tcp::1234 & \
	QEMU_PID=$$!; sleep 1; \
	gdb-multiarch $(KERNEL_ELF) \
		-ex 'set architecture riscv:rv64' \
		-ex 'directory r-core/os/src' \
		-ex 'target remote :1234'; \
	kill $$QEMU_PID 2>/dev/null || true)

debug-nexys:
	@test -f kernel-nexys || (echo "Error: kernel-nexys not found. Run 'make nexys MODE=debug' first." && exit 1)
	@(qemu-system-riscv64 -machine virt -kernel kernel-nexys -m 128M -nographic -smp 1 -bios default \
		-no-reboot -rtc base=utc -S -gdb tcp::1234 & \
	QEMU_PID=$$!; sleep 1; \
	gdb-multiarch kernel-nexys \
		-ex 'set architecture riscv:rv64' \
		-ex 'directory r-core/os/src' \
		-ex 'target remote :1234'; \
	kill $$QEMU_PID 2>/dev/null || true)

lwext4:
	@cd r-core/lwext4_rust/c/lwext4 && \
		rm -f liblwext4-riscv64.a liblwext4-loongarch64.a && \
		rm -rf build_musl-generic && \
		ARCH=riscv64 make musl-generic ARCH=riscv64 && \
		rm -rf build_musl-generic && \
		ARCH=loongarch64 CFLAGS="-mstrict-align" EXTRA_CFLAGS="-mstrict-align" \
			make musl-generic ARCH=loongarch64 CFLAGS="-mstrict-align" EXTRA_CFLAGS="-mstrict-align"
	@echo "=== lwext4 静态库已更新 ==="
	@ls -lh r-core/lwext4_rust/c/lwext4/liblwext4-riscv64.a \
		r-core/lwext4_rust/c/lwext4/liblwext4-loongarch64.a
