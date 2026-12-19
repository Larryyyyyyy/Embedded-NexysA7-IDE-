.altmacro

.macro SAVE_GPR n
    st.d $r\n, $sp, \n*8
.endm

.macro LOAD_GPR n
    ld.d $r\n, $sp, \n*8
.endm

    .section .text.trampoline
    .globl __alltraps
    .globl __restore
    .align 4

__alltraps:
    # 陷入前特权级在 PRMD.PPLV[1:0]；须在改 t0 / 交换 sp 之前判断
    csrwr   $t0, 0x31        # SAVE1：保住 t0（0x30 留给 sp 交换）
    csrrd   $t0, 0x1         # PRMD
    andi    $t0, $t0, 3      # PPLV
    beqz    $t0, .Lkernel_trap_from_alltraps

    # 用户态：恢复 t0，再交换 sp 与 SAVE0（0x30）
    csrrd   $t0, 0x31
    csrwr   $sp, 0x30

    # 保存通用寄存器
    SAVE_GPR 1
    SAVE_GPR 2
    # 这里不需要保存 sp 的值
    # st.d $r3, $sp, 24  # sp
    .set n, 4
    .rept 28
        SAVE_GPR %n
        .set n, n+1
    .endr
    # 读取 PRMD（CSR 0x1）与 ERA（0x6）
    csrrd   $t0, 0x1
    csrrd   $t1, 0x6     # ERA，返回地址
    st.d    $t0, $sp, 32*8
    st.d    $t1, $sp, 33*8

    csrrd   $t2, 0x30   # 读出用户栈指针
    st.d    $t2, $sp, 3*8

    ld.d    $t0, $sp, 35*8
    ld.d    $sp, $sp, 34*8
    jirl    $zero, $t0, 0

.Lkernel_trap_from_alltraps:
    la.global   $t0, __trap_from_kernel
    jirl        $zero, $t0, 0

__restore:
    # a0: TrapContext user va; a1: user page table token (like satp)
    move    $t3, $a1
    csrwr   $t3, 0x19        # PGDL
    csrwr   $t3, 0x1a        # PGDH
    invtlb  0x0, $r0, $r0    # flush TLB (like sfence.vma on riscv)

    move    $sp, $a0
    ld.d    $t1, $sp, 33*8
    ld.d    $t0, $sp, 32*8   # PRMD
    ld.d    $t2, $sp, 3*8    # 用户栈指针

    csrwr   $t1, 0x6        # 返回地址
    csrwr   $t2, 0x30      
    csrwr   $t0, 0x1        # 恢复 PRMD（ertn 会据此恢复 CRMD）

    # 恢复通用寄存器
    LOAD_GPR 1
    LOAD_GPR 2
    # 这里不需要恢复 sp，此时 offset 24 处存的是用户栈指针
    # ld.d $r3, $sp, 24
    .set n, 4
    .rept 28
        LOAD_GPR %n
        .set n, n+1
    .endr
    # r0 恒为 0，写了也无害

    # release TrapContext on kernel stack
    csrwr   $sp, 0x30      # 将用户栈指针与内核栈指针交换
    ertn

    .section .data
    .globl __emergency
    .globl __emergency_end
__emergency:
    .align 4
    .space 1024 * 4
__emergency_end:

    .section .text
    .globl __trap_from_kernel
    .align 4
__trap_from_kernel:
    la.global   $sp, __emergency_end
    addi.d      $sp, $sp, -32
    la.global   $t0, trap_from_kernel
    jirl        $zero, $t0, 0

# ─── FPU/LSX lazy save/restore helpers (called from Rust) ─────────────────────
# __save_lsx(dst): vst vr0..vr31 at dst, then fcsr0 at dst+32*16
# __restore_lsx(src): reverse. dst/src is TrapContext.lsx_regs; fcsr follows.
    .section .text
    .globl  __save_fpu
    .globl  __restore_fpu
    .globl  __save_lsx
    .globl  __restore_lsx
    .align 4
.macro SAVE_FPU n
    fst.d   $f\n, $a0, \n*8
.endm

.macro LOAD_FPU n
    fld.d   $f\n, $a0, \n*8
.endm

.macro SAVE_LSX n
    vst     $vr\n, $a0, \n*16
.endm

.macro LOAD_LSX n
    vld     $vr\n, $a0, \n*16
.endm

__save_fpu:
    .set n, 0
    .rept 32
        SAVE_FPU %n
        .set n, n+1
    .endr
    movfcsr2gr  $t0, $fcsr0
    st.w        $t0, $a0, 32*8
    jirl        $zero, $ra, 0

__restore_fpu:
    .set n, 0
    .rept 32
        LOAD_FPU %n
        .set n, n+1
    .endr
    ld.w        $t0, $a0, 32*8
    movgr2fcsr  $fcsr0, $t0
    jirl        $zero, $ra, 0

__save_lsx:
    .set n, 0
    .rept 32
        SAVE_LSX %n
        .set n, n+1
    .endr
    movfcsr2gr  $t0, $fcsr0
    st.w        $t0, $a0, 32*16
    jirl        $zero, $ra, 0

__restore_lsx:
    .set n, 0
    .rept 32
        LOAD_LSX %n
        .set n, n+1
    .endr
    ld.w        $t0, $a0, 32*16
    movgr2fcsr  $fcsr0, $t0
    jirl        $zero, $ra, 0
