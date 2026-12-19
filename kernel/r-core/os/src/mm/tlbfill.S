    .section .text.tlbfill
    .globl __tlb_fill
    .balign 4096
__tlb_fill:
    .equ LA_CSR_PGDL,          0x19    /* Page table base when VA[47] = 0 */
    .equ LA_CSR_PGDH,          0x1a    /* Page table base when VA[47] = 1 */
    .equ LA_CSR_PGD,           0x1b    /* Current page table base */
    .equ LA_CSR_TLBRENTRY,     0x88    /* TLB refill exception entry */
    .equ LA_CSR_TLBRBADV,      0x89    /* TLB refill badvaddr */
    .equ LA_CSR_TLBRERA,       0x8a    /* TLB refill ERA */
    .equ LA_CSR_TLBRSAVE,      0x8b    /* Scratch for TLB refill */
    .equ LA_CSR_TLBRELO0,      0x8c    /* TLB refill entrylo0 */
    .equ LA_CSR_TLBRELO1,      0x8d    /* TLB refill entrylo1 */
    .equ LA_CSR_TLBREHI,       0x8e    /* TLB refill entryhi */

    csrwr   $t0, LA_CSR_TLBRSAVE
    csrrd   $t0, LA_CSR_PGD
    lddir   $t0, $t0, 3
    srli.d  $t0, $t0, 12
    slli.d  $t0, $t0, 12
    lddir   $t0, $t0, 1
    srli.d  $t0, $t0, 12
    slli.d  $t0, $t0, 12
    ldpte   $t0, 0
    ldpte   $t0, 1
    tlbfill
    csrrd   $t0, LA_CSR_TLBRSAVE
    ertn
