    .section .text.entry
    .globl _start
_start:
    ori          $t0, $zero, 0x1     # CSR_DMW0_PLV0
    lu52i.d      $t0, $t0, -2048     # UC, PLV0, 0x8000 xxxx xxxx xxxx
    csrwr        $t0, 0x180          # LOONGARCH_CSR_DMWIN0
    ori          $t0, $zero, 0x11    # CSR_DMW1_MAT(CC) | CSR_DMW1_PLV0
    lu52i.d      $t0, $t0, -1792     # CA, PLV0, 0x9000 xxxx xxxx xxxx
    csrwr        $t0, 0x181          # LOONGARCH_CSR_DMWIN1
    la.abs       $t0, 1f
    jirl         $zero, $t0, 0

    



1:
    li.w         $t0, 0xb0           # PLV=0, IE=0, PG=1
    csrwr        $t0, 0x0            # LOONGARCH_CSR_CRMD
    li.w         $t0, 0x00           # PLV=0, PIE=0, PWE=0
    csrwr        $t0, 0x1            # LOONGARCH_CSR_PRMD
    li.w         $t0, 0x00           # FPE=0, SXE=0, ASXE=0, BTE=0
    csrwr        $t0, 0x2            # LOONGARCH_CSR_EUEN
    csrrd        $a0, 0x20           # pass CPUID core_id as hart_id
    addi.d       $t1, $a0, 1
    slli.d       $t1, $t1, 16        # 64 KiB per hart boot stack
    la.global    $sp, boot_stack_lower_bound
    add.d        $sp, $sp, $t1
    addi.d       $sp, $sp, -32        # LoongArch ABI: reserve 32 bytes at stack top
    la.global    $t0, rust_main
    jirl         $zero, $t0, 0

    .globl secondary_start
secondary_start:
    ori          $t0, $zero, 0x1     # CSR_DMW0_PLV0
    lu52i.d      $t0, $t0, -2048     # UC, PLV0, 0x8000 xxxx xxxx xxxx
    csrwr        $t0, 0x180          # LOONGARCH_CSR_DMWIN0
    ori          $t0, $zero, 0x11    # CSR_DMW1_MAT(CC) | CSR_DMW1_PLV0
    lu52i.d      $t0, $t0, -1792     # CA, PLV0, 0x9000 xxxx xxxx xxxx
    csrwr        $t0, 0x181          # LOONGARCH_CSR_DMWIN1
    li.w         $t0, 0xb0           # PLV=0, IE=0, PG=1
    csrwr        $t0, 0x0            # LOONGARCH_CSR_CRMD
    li.w         $t0, 0x00           # PLV=0, PIE=0, PWE=0
    csrwr        $t0, 0x1            # LOONGARCH_CSR_PRMD
    li.w         $t0, 0x00           # FPE=0, SXE=0, ASXE=0, BTE=0
    csrwr        $t0, 0x2            # LOONGARCH_CSR_EUEN
    csrrd        $a0, 0x20           # pass CPUID core_id as hart_id
    addi.d       $t1, $a0, 1
    slli.d       $t1, $t1, 16        # 64 KiB per hart boot stack
    la.global    $sp, boot_stack_lower_bound
    add.d        $sp, $sp, $t1
    addi.d       $sp, $sp, -32       # LoongArch ABI: reserve 32 bytes at stack top
    la.global    $t0, rust_secondary_main
    jirl         $zero, $t0, 0

    .section .bss.stack
    .globl boot_stack_lower_bound
boot_stack_lower_bound:
    .space 4096 * 16 * 12
    .globl boot_stack_top
boot_stack_top: