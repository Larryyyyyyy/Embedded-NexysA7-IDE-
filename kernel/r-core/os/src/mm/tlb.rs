//! LoongArch64 hardware TLB refill (`TLBRENTRY`) and page-walk CSR setup.

use super::{PageTable, VirtAddr, VirtPageNum};
use core::arch::{asm, global_asm};

global_asm!(include_str!("tlbfill.S"));

/// `log2(page_size)` for 4KB pages (`PS = 0xC`).
const PS_4K: usize = 0x0c;
const PAGE_SIZE_SHIFT: usize = 12;

extern "C" {
    fn __tlb_fill();
}

/// Configure PWCL/PWCH, page sizes, and `TLBRENTRY` for hardware TLB refill.
pub fn init() {
    use crate::config::dmw_to_phys;
    use loongArch64::register::{pwch, pwcl, stlbps, tlbidx, tlbrehi, tlbrentry};

    tlbidx::set_ps(PS_4K);
    stlbps::set_ps(PS_4K);
    tlbrehi::set_ps(PS_4K);

    // ASID=0 ensures invtlb 0x6 with $zero (ASID=0) matches all TLB entries.
    loongArch64::register::asid::set_asid(0);
    // Flush all existing TLB entries that were created with the old (non-zero) ASID.
    unsafe { core::arch::asm!("invtlb 0x0, $zero, $zero", options(nostack)); }

    // 39-bit VA, 4KB pages, 3-level page table (9+9+9+12), 64-bit PTE.
    pwcl::set_pte_width(8);
    pwcl::set_ptbase(PAGE_SIZE_SHIFT);
    pwcl::set_ptwidth(PAGE_SIZE_SHIFT - 3);
    pwcl::set_dir1_base(PAGE_SIZE_SHIFT + PAGE_SIZE_SHIFT - 3);
    pwcl::set_dir1_width(PAGE_SIZE_SHIFT - 3);
    pwch::set_dir3_base(PAGE_SIZE_SHIFT + PAGE_SIZE_SHIFT - 3 + PAGE_SIZE_SHIFT - 3);
    pwch::set_dir3_width(PAGE_SIZE_SHIFT - 3);

    // TLBRENTRY must be a physical address (direct-map mode during refill).
    let entry_pa = dmw_to_phys(__tlb_fill as usize);
    tlbrentry::set_tlbrentry(entry_pa);
}

/// Handle `PageModifyFault`: set PTE/TLB dirty when the page is writable.
///
/// Returns `true` if the fault was resolved (lazy dirty); `false` if the page is
/// not writable or unmapped and the caller should deliver `SIGSEGV`.
pub fn handle_page_modify(badv: usize, token: usize) -> bool {
    use loongArch64::register::{tlbelo0, tlbelo1, tlbidx};

    let vpn: VirtPageNum = VirtAddr::from(badv).floor();
    let page_table = PageTable::from_token(token);
    let pte = match page_table.find_pte(vpn) {
        Some(pte) if pte.is_valid() => pte,
        _ => return false,
    };
    if !pte.writable() {
        return false;
    }
    pte.set_dirty();

    // TLBEHI already holds the faulting VPN on PageModifyFault.
    unsafe {
        asm!("tlbsrch", options(nostack, preserves_flags));
    }
    let idx = tlbidx::read();
    if idx.ne() {
        return true;
    }
    unsafe {
        asm!("tlbrd", options(nostack, preserves_flags));
    }
    tlbelo0::set_dirty(true);
    tlbelo1::set_dirty(true);
    unsafe {
        asm!("tlbwr", options(nostack, preserves_flags));
    }
    true
}
