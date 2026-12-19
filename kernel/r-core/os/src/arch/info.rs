//! LoongArch64 architecture information printer.
//!
//! 完全独立的实现，不依赖 LA64 / ArchInfo / la64 模块。

#![allow(unused)]

use loongArch64::{
    cpu::*,
    register::{crmd, dmw0, dmw1, eentry, pgd, pgdh, pgdl, prcfg1, prcfg2, prcfg3, pwch, pwcl},
};

/// 打印完整的 LoongArch64 架构信息（直接来自你提供的实现）
pub fn print_arch_info() {
    #[cfg(target_arch = "loongarch64")]
    {
        log::info!("[LA64] arch: loongarch64");

        let palen = get_palen();
        let valen = get_valen();
        log::info!(
            "[LA64] max_valen: {}, max_palen: {}",
            valen, palen
        );
        log::info!(
            "[LA64] page size: 4KB, vpn bits: {}, ppn bits: {}",
            valen - 12,
            palen - 12
        );
        log::info!("[LA64] crmd: {:?}", crmd::read());
        log::info!("[LA64] dmw0: {:?}", dmw0::read());
        log::info!("[LA64] dmw1: {:?}", dmw1::read());
        log::info!("[LA64] prcfg1: {:?}", prcfg1::read());
        log::info!("[LA64] prcfg2: {:#x}", prcfg2::read().raw());

        log::info!("[LA64] prid: {:#x}", get_prid());
        log::info!("[LA64] arch: {}", get_arch());
        log::info!("[LA64] palen (physical address bits): {}", palen);
        log::info!("[LA64] valen (virtual address bits): {}", valen);
        log::info!("[LA64] mmu support page: {}", get_mmu_support_page());
        log::info!("[LA64] iocsr supported: {}", get_support_iocsr());
        log::info!("[LA64] unaligned access supported (UAL): {}", get_ual());
        log::info!(
            "[LA64] read forbid supported: {}",
            get_support_read_forbid()
        );
        log::info!(
            "[LA64] execution protection supported: {}",
            get_support_execution_protection()
        );
        log::info!("[LA64] RPLV supported: {}", get_support_rplv());
        log::info!("[LA64] huge page supported: {}", get_support_huge_page());
        log::info!("[LA64] RVA supported: {}", get_support_rva());
        log::info!("[LA64] RVA length: {}", get_support_rva_len());
        log::info!("[LA64] LSPW supported: {}", get_support_lspw());

        let prcfg3 = prcfg3::read();
        log::info!(
            "[LA64] prcfg3: {:#x}, tlb_type: {}, mtlb_entries: {}, sltb_sets: {}, stlb_ways: {}",
            prcfg3.raw(),
            prcfg3.tlb_type(),
            prcfg3.mtlb_entries(),
            prcfg3.sltb_sets(),
            prcfg3.stlb_ways()
        );

        let pwcl = pwcl::read();
        let pwch = pwch::read();
        let info = [
            (pwcl.ptbase(), pwcl.ptwidth()),
            (pwcl.dir1_base(), pwcl.dir1_width()),
            (pwcl.dir2_base(), pwcl.dir2_width()),
            (pwch.dir3_base(), pwch.dir3_width()),
            (pwch.dir4_base(), pwch.dir4_width()),
        ];
        log::info!("[LA64] pwcl: {:#x}", pwcl.raw());
        log::info!("[LA64] pwch: {:#x}", pwch.raw());
        for i in 0..5 {
            log::info!("[LA64] pwc[{}]: {:?}", i, info[i]);
        }

        log::info!("[LA64] pgd: {:?}", pgd::read());
        log::info!("[LA64] pgdl: {:?}", pgdl::read());
        log::info!("[LA64] pgdh: {:?}", pgdh::read());

        log::info!("[LA64] save num: {}", prcfg1::read().save_num());

        extern "C" {
            fn __alltraps();
        }
        let eentry = eentry::read().eentry();
        log::info!(
            "[LA64] eentry: {:#x}, real: {:#x}",
            eentry,
            __alltraps as usize
        );
    }

    #[cfg(not(target_arch = "loongarch64"))]
    {
        log::info!("[arch] LoongArch64 info skipped on non-LA64 target");
    }
}
