.attribute arch, "rv64gc"
.altmacro
.macro SAVE_GP n
    sd x\n, \n*8(sp)
.endm
.macro LOAD_GP n
    ld x\n, \n*8(sp)
.endm
.macro SAVE_FPU n
    fsd f\n, (38+\n)*8(sp)
.endm
.macro LOAD_FPU n
    fld f\n, (38+\n)*8(sp)
.endm
    .section .text.trampoline
    .globl __alltraps
    .globl __restore
    .align 2
__alltraps:
    csrrw sp, sscratch, sp
    # now sp->*TrapContext in user space, sscratch->user stack
    # save other general purpose registers
    sd x1, 1*8(sp)
    # skip sp(x2), we will save it later
    sd x3, 3*8(sp)
    sd x4, 4*8(sp)
    # save x5~x31
    .set n, 5
    .rept 27
        SAVE_GP %n
        .set n, n+1
    .endr
    # we can use t0/t1/t2 freely, because they have been saved in TrapContext
    csrr t0, sstatus
    csrr t1, sepc
    sd t0, 32*8(sp)
    sd t1, 33*8(sp)
    # read user stack from sscratch and save it in TrapContext
    csrr t2, sscratch
    sd t2, 2*8(sp)
    # 检查 sstatus.FS 字段 (bits 14:13)，如果 == Dirty(3) 则保存 FPU 寄存器
    srli t3, t0, 13
    andi t3, t3, 3
    li   t2, 3
    bne  t3, t2, .Lskip_fpu_save
    # 保存 f0-f31
    .set n, 0
    .rept 32
        SAVE_FPU %n
        .set n, n+1
    .endr
    # 保存 fcsr
    frcsr t3
    sd   t3, 70*8(sp)
.Lskip_fpu_save:
    # restore kernel hart id into tp for S-mode Rust code
    ld tp, 34*8(sp)
    # load kernel_satp into t0
    ld t0, 35*8(sp)
    # load trap_handler into t1
    ld t1, 37*8(sp)
    # move to kernel_sp
    ld sp, 36*8(sp)
    # switch to kernel space
    csrw satp, t0
    sfence.vma
    # jump to trap_handler
    jr t1

__restore:
    # a0: *TrapContext in user space(Constant); a1: user space token
    # switch to user space
    csrw satp, a1
    sfence.vma
    csrw sscratch, a0
    mv sp, a0
    # now sp points to TrapContext in user space, start restoring based on it
    # restore sstatus/sepc
    ld t0, 32*8(sp)
    ld t1, 33*8(sp)
    # 先保存 FS 位用于后续判断，然后写入 sstatus/sepc（让 FPU 可用）
    srli t2, t0, 13
    andi t2, t2, 3
    csrw sstatus, t0
    csrw sepc, t1
    # 检查 sstatus.FS 字段，如果 == Dirty(3) 则恢复 FPU 寄存器
    li   t3, 3
    bne  t2, t3, .Lskip_fpu_restore
    # 恢复 fcsr
    ld   t3, 70*8(sp)
    fscsr t3
    # 恢复 f0-f31
    .set n, 0
    .rept 32
        LOAD_FPU %n
        .set n, n+1
    .endr
.Lskip_fpu_restore:
    # restore general purpose registers except x0/sp
    ld x1, 1*8(sp)
    ld x3, 3*8(sp)
    ld x4, 4*8(sp)
    .set n, 5
    .rept 27
        LOAD_GP %n
        .set n, n+1
    .endr
    # back to user stack
    ld sp, 2*8(sp)
    sret

    .section .data
    # emergency stack for kernel trap
    # in order to print trap info even if the kernel stack is corrupted.
__emergency:
    .align 4
    .space 1024 * 4
__emergency_end:


    .section .text
    .globl __trap_from_kernel
    # 2^2=4 bytes aligned for stvec
    .align 2
__trap_from_kernel:
    addi sp, sp, -34*8
    sd x1, 1*8(sp)
    sd x3, 3*8(sp)
    sd x4, 4*8(sp)
    .set n, 5
    .rept 27
        SAVE_GP %n
        .set n, n+1
    .endr
    addi t0, sp, 34*8
    sd t0, 2*8(sp)
    csrr t0, sstatus
    csrr t1, sepc
    sd t0, 32*8(sp)
    sd t1, 33*8(sp)
    call trap_from_kernel
    ld t0, 32*8(sp)
    ld t1, 33*8(sp)
    csrw sstatus, t0
    csrw sepc, t1
    ld x1, 1*8(sp)
    ld x3, 3*8(sp)
    ld x4, 4*8(sp)
    .set n, 5
    .rept 27
        LOAD_GP %n
        .set n, n+1
    .endr
    ld x2, 2*8(sp)
    sret
