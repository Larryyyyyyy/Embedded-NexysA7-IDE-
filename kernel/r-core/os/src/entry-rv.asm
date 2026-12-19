    .equ BOOT_STACK_SIZE, 4096 * 16
    .equ BOOT_STACK_COUNT, 8

    .section .text.entry
    .globl _start
    .globl secondary_start
_start:
    mv t0, a0
    mv t2, a1
    mv tp, t0
    la sp, boot_stack_lower_bound
    addi t1, t0, 1
    slli t1, t1, 16
    add sp, sp, t1
    mv a0, t0
    mv a1, t2
    call rust_main

secondary_start:
    mv t0, a0
    mv tp, t0
    la sp, boot_stack_lower_bound
    addi t1, t0, 1
    slli t1, t1, 16
    add sp, sp, t1
    mv a0, t0
    call rust_secondary_main

    .section .bss.stack
    .balign 16
    .globl boot_stack_lower_bound
boot_stack_lower_bound:
    .space BOOT_STACK_SIZE * BOOT_STACK_COUNT
    .globl boot_stack_top
boot_stack_top:
