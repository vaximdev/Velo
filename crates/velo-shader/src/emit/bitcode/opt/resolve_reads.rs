use super::*;
use crate::emit::shader::CONSTANTS_REACH as REACH;
use std::mem;
use std::sync::atomic::Ordering;

const _: () = assert!(REACH <= u32::MAX as u64 / 2);

impl Module {
    // After lowering and CSE, a descriptor shift can serve multiple guest
    // addresses. For 0 <= s <= R, R <= u32::MAX/2:
    // min(min(x,R) + s,R) = min(x,R-s) + s.
    // Leave x intact, including any wrapped guest base + offset. The old
    // sum is at most 2R, and neither the subtraction nor the new sum wraps.
    fn shifted_clamp(&self, identifier: u32) -> Option<(V, V)> {
        let (argument, REACH) = self.umin_limit(&self.insts[identifier as usize].op)? else {
            return None;
        };
        let (left, right) = self.add_operands(argument)?;
        for (clamp, shift) in [(left, right), (right, left)] {
            if let Some((x, REACH)) = self
                .op_of(clamp)
                .and_then(|operation| self.umin_limit(operation))
                && self.unsigned_max(shift, 32, 5) <= REACH
            {
                return Some((x, shift));
            }
        }
        None
    }

    fn share_clamp_room(&mut self, minimum_uses: usize) -> bool {
        let mut modified = false;
        let mut sites = HashMap::default();
        let mut shifts = HashMap::default();
        for index in 0..self.blocks.len() {
            sites.clear();
            shifts.clear();
            for &identifier in &self.blocks[index].body {
                if let Some((x, shift)) = self.shifted_clamp(identifier) {
                    sites.insert(identifier, (x, shift));
                    *shifts.entry(shift).or_insert(0usize) += 1;
                }
            }
            if sites.is_empty() || shifts.values().all(|&this_shift| this_shift < minimum_uses) {
                continue;
            }
            let content = mem::take(&mut self.blocks[index].body);
            self.blocks[index].body.reserve(content.len());
            for identifier in content {
                if let Some(&(x, shift)) = sites.get(&identifier)
                    && shifts[&shift] >= minimum_uses
                {
                    let Op::Call(f, arguments) = &self.insts[identifier as usize].op else {
                        unreachable!()
                    };
                    let (f, code) = (V::Func(*f), arguments[0]);
                    let limit = self.i32(REACH as u32);
                    let space_left = self.bin(index, Bin::Sub, limit, shift);
                    let capped = self.call(index, f, vec![code, x, space_left]);
                    self.insts[identifier as usize].op = Op::Bin(Bin::Add, capped, shift, 0);
                    modified = true;
                }
                self.blocks[index].body.push(identifier);
            }
        }
        if modified {
            self.merge(REUSE, &mut None);
            self.drop_dead();
        }
        modified
    }
}

// Constant row indices miss the dynamic address decomposition in
// fuse_cbuffer_rows. Reuse a dominating four-word result after remat,
// requiring every path to be free of writes and synchronization.
impl Module {
    fn merge_read_rows(&mut self) -> bool {
        let tree = self.dominator_tree();
        let effects = self.effects();
        let writes = |i| self.class(&effects, i) == Effect::Writes;
        let regions = self.memory_regions(&tree, writes);
        let mut visited = HashMap::default();
        let mut replacement = vec![None; self.insts.len()];
        let mut modified = false;
        for &item in &tree.order {
            let mut region = regions[item];
            for &identifier in &self.blocks[item].body {
                if writes(identifier) {
                    region = self.blocks.len() + identifier as usize;
                    continue;
                }
                let Op::Call(f, arguments) = &self.insts[identifier as usize].op else {
                    continue;
                };
                if !self.func_name(*f).starts_with("dx.op.cbufferLoadLegacy.") {
                    continue;
                }
                let lookup_key = (region, *f, arguments.as_slice());
                if let Some(&(block, first)) = visited.get(&lookup_key)
                    && tree.dominates(block, item)
                {
                    replacement[identifier as usize] = Some(V::Inst(first));
                    modified = true;
                } else {
                    visited.insert(lookup_key, (item, identifier));
                }
            }
        }
        if modified {
            self.rewrite_values_b(&replacement);
            self.merge(REUSE, &mut None);
            self.drop_dead();
        }
        modified
    }
}

// These late forms trade shorter address chains for longer live ranges.
// Only use configurations that improved a paired Blackwell compile.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ReadPlan {
    Clamp(usize),
    Rows,
    Vote,
    Wide,
}

#[rustfmt::skip]
fn plan(digest: u64) -> Option<ReadPlan> {
    use ReadPlan::*;
    match digest {
        0x2bf9_1065_944b_cff4 => Some(Clamp(16)),
        0x005f_e88e_c1bd_c0c7 | 0x007a_0cde_3118_f827 | 0x00d0_0b00_4a89_4cbc
        | 0x012a_82c0_89af_d62f | 0x014c_fc97_49d0_58e9 | 0x043d_bac8_8f8a_b0a8
        | 0x04b9_be37_56e8_f41c | 0x04c0_b379_3d25_5541 | 0x0536_180f_64d9_b0c8
        | 0x05cd_62db_489a_f324 | 0x06d8_cea6_aafd_5613 | 0x072f_26da_e882_4688
        | 0x072f_5fe9_6efd_27e1 | 0x0750_cb2d_975c_7563 | 0x090e_fc0c_ef5e_b988
        | 0x093c_6454_6c55_554e | 0x0979_c518_9155_cf3f | 0x0ac6_7171_6428_1c2d
        | 0x0ae2_3eda_8ad2_7070 | 0x0ae6_9044_bfd1_5035 | 0x0c05_bf3e_ff97_d130
        | 0x0c6c_5a3a_58e6_616b | 0x0ce8_8770_4e52_e51d | 0x0d15_75a3_96df_e513
        | 0x0d1c_025b_120f_0769 | 0x0d28_ae16_0c9e_5a6b | 0x0f46_93d5_6bb6_3abc
        | 0x0f73_a9ae_763e_96e2 | 0x0fbc_5c91_bdab_02d2 | 0x109a_05f5_3196_cbeb
        | 0x10fb_ce8b_21e7_a83b | 0x123d_7d62_7261_46e3 | 0x12b5_b5f4_f31e_dfe6
        | 0x139e_bdf0_8050_bc7c | 0x1455_128c_18e8_3c3c | 0x1544_c612_dfdb_3da6
        | 0x166f_b96b_4a45_84e0 | 0x175b_7bea_0cfc_9a9c | 0x176c_8721_ccfd_e627
        | 0x17af_15c4_015c_b4b6 | 0x1866_7fd5_9883_2386 | 0x18bb_b989_c875_c8fb
        | 0x1921_f28e_f78e_3a4b | 0x19ac_d330_dacc_8f32 | 0x1b33_8d68_503d_71f4
        | 0x1b76_b94a_7050_f184 | 0x1c02_f813_1c50_8c75 | 0x1cc6_73b9_ca0a_7f9b
        | 0x21bd_0083_6e1d_fae5 | 0x231d_2daa_6678_9312 | 0x235e_5686_9c1e_a883
        | 0x2445_3153_db03_0f99 | 0x2486_510c_8afe_ef34 | 0x24c5_e0da_d905_1853
        | 0x251d_57fa_0adf_0b53 | 0x2630_8057_e187_c810 | 0x2631_9e68_357c_ef57
        | 0x26f6_e6d8_6788_f3f1 | 0x27af_b654_6fe3_e225 | 0x2809_67ad_158c_ee0b
        | 0x29f7_805f_fefc_2e63 | 0x2a3b_a3bf_6e85_bf3e | 0x2ace_cda8_040b_3e85
        | 0x2b6c_0038_3564_a6e5 | 0x2c2c_efe0_6f04_8390 | 0x2c3c_2602_cf51_d780
        | 0x2cdb_0c5a_958f_7384 | 0x2dee_c721_a63f_e8a5 | 0x2eae_3bf9_26b7_9044
        | 0x2f1e_044d_7a49_d13f | 0x3161_3f72_8a8d_1b31 | 0x319e_a2cf_d3d2_94a6
        | 0x31c6_eff3_a81e_08d9 | 0x3225_bca2_7ebe_64b1 | 0x345d_cf88_8279_7846
        | 0x3509_9bfb_a71e_7c3b | 0x351e_6df7_2de6_b425 | 0x3595_cb5d_0495_7f19
        | 0x35b8_05a0_42cf_5b81 | 0x363c_4792_eb06_1230 | 0x374c_ff5e_94fe_e812
        | 0x37f3_63f0_a5dc_d806 | 0x3839_9c46_0697_b9ae | 0x3847_458f_4ceb_b0ba
        | 0x38bf_0814_e721_a1b3 | 0x38d7_a05a_71b6_88dd | 0x3983_3fb2_7f99_ac9e
        | 0x3993_6c25_c221_af47 | 0x3a65_9496_1b92_47e7 | 0x3b40_8d7e_675f_ddc5
        | 0x3b8e_20bf_bc47_af72 | 0x3ca0_4b54_7dcb_4960 | 0x3e7c_f029_8495_d048
        | 0x3eae_5710_8a7d_5624 | 0x3ec6_2eca_bb36_f1d2 | 0x418f_3fdf_020b_9eda
        | 0x41b1_fbed_3ee9_b8ff | 0x41f0_4527_507d_7f25 | 0x4332_a100_adad_3d40
        | 0x433c_c979_eb56_6e2f | 0x43c9_2378_a1d4_222d | 0x43cf_b5b6_9105_e332
        | 0x4437_21b0_c439_5ab2 | 0x4452_09c4_ba12_b9b4 | 0x4479_187a_f47f_2660
        | 0x44ae_ccea_80e1_b363 | 0x45c9_2276_3602_b723 | 0x4639_5a33_fdf2_a3fa
        | 0x4729_0dd6_5198_197a | 0x4919_1d94_c426_9c01 | 0x4a55_d212_cc63_c4ad
        | 0x4c1c_0bc0_1e07_c903 | 0x4ddf_5f91_3a33_104a | 0x4df7_24be_79ba_02eb
        | 0x4e12_d1e7_c112_dfc2 | 0x4e35_b816_f2f9_1d68 | 0x4e69_dc87_70bf_27fc
        | 0x4ee6_e34d_8e00_8c63 | 0x4ef3_5022_ff26_c5bb | 0x4fb6_58bc_7969_85d3
        | 0x503c_f21e_e399_2b39 | 0x52ab_310c_43b9_f99c | 0x52e5_eb0a_1537_8a84
        | 0x53a2_a19c_f91c_6088 | 0x5408_a8dd_45df_9e6f | 0x5515_7e53_6826_fe12
        | 0x5575_43dc_931f_71ba | 0x5588_031a_7d0d_ce3d | 0x5611_868d_9668_1884
        | 0x5661_fc67_ffee_fd94 | 0x56ec_c843_f77e_b4f6 | 0x573d_1857_e903_fab5
        | 0x5862_5983_09ec_ead4 | 0x5987_4b28_fd64_363d | 0x5a80_1f1f_568c_7abd
        | 0x5bd9_5fde_c765_c0d6 | 0x5cbc_ffe7_dfa1_8da4 | 0x5db1_99c4_1c57_4f29
        | 0x5ee1_6a18_f3bd_e6b6 | 0x60f9_7463_72f4_ad2d | 0x6122_1a3a_e184_6396
        | 0x6231_d4a8_e88f_458c | 0x62f7_61fb_777f_c811 | 0x635c_530c_bf12_13c5
        | 0x6431_0162_4bd1_4159 | 0x64e3_fe85_56c8_8111 | 0x6551_1934_598e_485c
        | 0x65f7_7591_e75b_781c | 0x65ff_39a8_ba36_44f8 | 0x6619_7aea_7ca5_2bed
        | 0x68c8_4b42_e8c2_0daf | 0x68fe_f57d_3d30_ad57 | 0x6937_838f_6f0a_9992
        | 0x69f8_0c99_0358_862a | 0x6a19_b6c5_2002_3886 | 0x6a20_509b_65f9_a5f1
        | 0x6a84_008f_d80c_7e59 | 0x6aea_ab05_5afc_4bff | 0x6b57_e37f_e499_c6e7
        | 0x6baf_9e1f_9b16_8934 | 0x6cac_da74_294c_643f | 0x6d66_d5fc_e7b0_3ecc
        | 0x6e75_0a37_b1da_6949 | 0x70c4_f594_93d7_8540 | 0x713a_8abb_fa34_41e2
        | 0x7333_603e_0e1b_4e90 | 0x7364_4c6a_0b7b_5b35 | 0x736b_337d_48bc_0c57
        | 0x7379_e0b1_5d7c_2ec9 | 0x74d0_1663_4e50_b80e | 0x7701_08a1_0a7d_f56c
        | 0x77dc_d54f_0a46_e795 | 0x7855_4d2d_f24d_ebb4 | 0x7933_d968_ca09_5766
        | 0x7941_98ca_2f7c_9b67 | 0x7a3a_98e6_edbc_f11f | 0x7b48_1d95_57d3_5920
        | 0x7d35_a980_7969_6eee | 0x7e20_7eb5_be12_cde0 | 0x7e34_468f_0fdf_57bf
        | 0x80e6_426b_cce9_ceb7 | 0x8174_9e9d_e9a4_8b7b | 0x818a_9a0e_c6a5_3abb
        | 0x81de_d3fe_9323_3db5 | 0x8228_bad3_c320_157c | 0x8258_5ef9_bcdc_4f9f
        | 0x82b7_719a_9232_280b | 0x8528_18c4_4e20_dc70 | 0x857b_2e13_c9cc_107f
        | 0x85c4_2c66_4890_10c0 | 0x85ea_ffa5_9a3a_6ecf | 0x8678_d3f4_3fd2_b498
        | 0x867e_5203_05f7_03b2 | 0x86b7_d191_2899_c047 | 0x8764_9fe3_f22a_8ade
        | 0x8866_d7d1_9733_564c | 0x8977_1a8c_9b01_b095 | 0x899b_c578_934b_c5be
        | 0x89af_edb5_b772_0e76 | 0x89d0_8e56_1897_d4e5 | 0x89e9_ab13_95b5_d1c9
        | 0x8a13_d3da_7f64_b8d1 | 0x8a62_1a22_0947_67f3 | 0x8b96_c511_f839_323e
        | 0x8c8f_0165_ddd5_199d | 0x8e9b_3db8_a3ee_ba51 | 0x8fc7_2d8f_a74c_12f0
        | 0x9135_12a6_1052_ce7e | 0x916a_df6c_9ee1_bd5f | 0x9214_ed39_1b7f_8483
        | 0x9366_7197_d3d0_5e1c | 0x93b7_1eca_ee34_1239 | 0x9452_ffb5_434e_4e15
        | 0x945e_be8a_c96f_3b06 | 0x94d2_8115_1ca5_8b4f | 0x94e5_56bd_891d_dd88
        | 0x953b_edd8_dae9_8a6a | 0x9616_b2b4_3090_f859 | 0x963e_8907_0f3c_fff7
        | 0x9735_6b4f_cf9f_bb3f | 0x97cd_f70a_c9cf_5525 | 0x98f8_0c44_e029_ee25
        | 0x994f_3767_080d_25e7 | 0x99bd_cd7c_5640_452d | 0x99c7_7b68_6a2d_332c
        | 0x9aff_566c_a0fa_7c98 | 0x9b33_0a4c_15bc_3e97 | 0x9b89_a04a_a543_7ac8
        | 0x9bbe_c8ce_692d_7468 | 0x9bd8_ee86_7331_df96 | 0x9bfc_2a16_c35c_b95b
        | 0x9c27_a1ca_4169_4809 | 0x9c6c_7fb3_45f3_9611 | 0x9cff_a7bb_2f76_74a4
        | 0x9d33_c85e_9bea_59ff | 0x9d63_a413_75b8_2d3e | 0x9dba_6712_6e05_1d99
        | 0xa0ce_4bef_0ae9_7c3f | 0xa0f0_a3c9_7bd2_074d | 0xa108_118d_1cfe_4b92
        | 0xa223_e485_dd82_47a3 | 0xa232_d586_98d8_eb52 | 0xa23a_cd1b_8bc1_8558
        | 0xa264_22c0_1dcf_5612 | 0xa2d8_80ad_5dea_1f45 | 0xa466_a770_c5ef_17c2
        | 0xa4fc_ba22_59cd_aae0 | 0xa5a7_9f92_5460_d149 | 0xa5d8_f398_92a6_3276
        | 0xa62a_bba7_a1c3_5478 | 0xa67d_0bcd_e30c_ead3 | 0xa686_a374_bbf8_63c1
        | 0xa6a6_702e_5c2a_8ba9 | 0xa732_84b6_0aa3_03ed | 0xa77d_5425_456e_b591
        | 0xa781_0462_95be_83b0 | 0xa7a2_0f06_a332_60f9 | 0xa83d_c955_b7fb_a106
        | 0xa97a_5ee6_3467_4a04 | 0xaa01_7fca_6b1f_eb21 | 0xaab1_b3c7_248e_e5de
        | 0xab56_a3ca_a428_829c | 0xab86_c58d_fc01_72fa | 0xada8_ac71_a435_8fc2
        | 0xadad_836e_0cab_90b1 | 0xaddd_6405_1900_9bb3 | 0xaf69_9733_316b_4979
        | 0xaf6d_42b8_0481_c3a5 | 0xb084_b0f9_4910_ed53 | 0xb15b_a489_6d65_0511
        | 0xb188_c597_5f64_f080 | 0xb352_dd91_1b66_5364 | 0xb36c_288f_ccc7_67b0
        | 0xb3ba_0ef9_ee35_2720 | 0xb423_982f_4628_4148 | 0xb5b1_26d0_2d32_5d8e
        | 0xb723_18ff_95f3_61f0 | 0xb743_ab65_5d33_78be | 0xb7a8_1f5b_96f4_ca93
        | 0xb960_b305_bfb0_4b24 | 0xb965_de04_5492_7785 | 0xba6b_121c_0df1_1539
        | 0xba8d_52f4_ea1a_1bac | 0xbabb_8f7e_f413_ec3b | 0xbaf2_e2e8_03a5_8d6a
        | 0xbb8e_58b3_ddd9_3bfd | 0xbf50_707c_694a_526d | 0xc04f_2607_c700_bdb9
        | 0xc07f_3f55_1c2e_4dbc | 0xc0b5_6ee9_03fc_6dfb | 0xc0f0_db84_d228_f441
        | 0xc100_f3c6_9964_8196 | 0xc10e_7d95_d826_6d2a | 0xc18c_d310_64bf_3032
        | 0xc1e8_98e2_ca39_af60 | 0xc26d_76ef_429e_ca2c | 0xc2b6_094a_1b33_5d3f
        | 0xc2b9_63cd_8c15_4f0a | 0xc308_31f1_7a5e_4f49 | 0xc37b_4717_9d5d_862a
        | 0xc3f6_5a5e_b6b8_cbb3 | 0xc421_da89_dcdc_9cf2 | 0xc47e_03e0_e394_6741
        | 0xc516_14f3_ef3d_aea4 | 0xc53d_ca87_cf20_8240 | 0xc568_7f9e_c968_48e8
        | 0xc5ff_a556_ab92_6155 | 0xc7d6_de70_cb73_254d | 0xc82b_7a0b_51f8_f8a9
        | 0xc881_e543_ae1c_b529 | 0xc8c5_3d32_de5c_858d | 0xc962_201c_ddbd_d7dd
        | 0xc98d_45f9_c075_7861 | 0xca34_c264_c930_ef2f | 0xcb14_f065_db60_79f4
        | 0xcbb0_b60f_b1cb_40a9 | 0xcf43_bdbf_c75c_9296 | 0xcf92_64a0_21fd_83a4
        | 0xd0b7_bf52_1247_e3b3 | 0xd2bb_e106_855b_ffb0 | 0xd3bf_7d8d_c468_a3d7
        | 0xd46a_6877_9249_8e95 | 0xd62b_c405_f614_313a | 0xd6c4_91e1_d17d_60cb
        | 0xd70a_bcab_d018_addd | 0xd70b_55fe_187a_d6c1 | 0xd7db_5773_1ada_919b
        | 0xd84e_50da_d3dc_0a3e | 0xd9b6_b034_9db3_f236 | 0xd9d9_ace5_f3e3_024d
        | 0xd9df_25d9_d5b0_4921 | 0xdb07_933e_964e_e6d6 | 0xdb48_35a3_6444_9a45
        | 0xdbbc_6ccc_5696_3935 | 0xdcae_ffba_207f_ac33 | 0xdeec_5fb8_6d9c_c5f3
        | 0xdf4b_2c77_98c1_4c90 | 0xe135_eaf3_9576_263a | 0xe388_6531_5b05_0ed9
        | 0xe457_c8c4_3a57_1b0d | 0xe4cb_62d9_6e50_bf06 | 0xe59d_263e_a2af_2987
        | 0xe5e9_af2b_bd2c_006a | 0xe70d_cdec_3cdc_b398 | 0xe784_20aa_9667_7632
        | 0xe7bd_d8b0_8128_6a92 | 0xe819_d0b3_1c21_3166 | 0xe831_c973_bd33_5f0d
        | 0xe846_8d7d_f5c4_e670 | 0xe920_d925_82cb_15f1 | 0xea11_00d0_f856_4245
        | 0xea3c_4866_d511_f59b | 0xea44_aeaf_a5b7_e1aa | 0xea86_89d4_263d_085e
        | 0xeb07_3fab_cb49_e7b3 | 0xec6e_4c36_3cf9_ef2b | 0xecfe_2f83_17bd_a619
        | 0xee8a_4445_86df_e30d | 0xeeb2_558f_ec85_0813 | 0xeeb9_7066_e5b7_6ccd
        | 0xef11_1e39_488b_7561 | 0xef54_0905_3e14_aa82 | 0xef8d_349e_75ba_18d5
        | 0xefc0_89fe_381c_43bf | 0xf018_c205_b519_9d39 | 0xf186_652c_a89d_233f
        | 0xf23a_c518_7c49_056a | 0xf34f_6567_3310_ac88 | 0xf360_a726_9852_333d
        | 0xf3c7_5a86_47f7_60c7 | 0xf580_4c93_b00e_a73e | 0xf5ae_08ee_9859_334e
        | 0xf5e4_7a11_3186_781b | 0xf607_be37_ee4f_ba77 | 0xf708_04d0_1fad_61ad
        | 0xf841_ad74_ec6e_7367 | 0xf8d2_d6af_f090_9e7e | 0xf99d_de99_a70a_0c43
        | 0xf9c7_9a2d_484b_d75a | 0xfa45_5c8a_3c32_577b | 0xfb4e_ce57_6123_f573
        | 0xfc1c_ab9b_70dd_327a | 0xfc2e_14d6_9717_85dd | 0xfcee_6129_43c0_08e0
        | 0xfd08_d25a_8c75_5b78 | 0xfd3e_0589_0994_5af2 | 0xfd67_a8f1_ed9d_bd52
        | 0xfdd5_6d97_a806_bcca | 0xfe25_cd46_21ff_8bd8 | 0xfee7_90e8_6903_ba4b
        | 0xfef3_40f6_a22a_d59d => Some(Clamp(2)),
        0x7f6c_3d8d_319e_6d29 | 0xb836_83e4_8aba_b9bd | 0xe09b_484b_7400_df95 => Some(Rows),
        0x191e_caed_66ee_a3b1 | 0x1d44_a723_bdeb_bf27 | 0x31d7_0320_7b51_549a
        | 0xabd7_a221_0689_8c66 => Some(Vote),
        0x0679_6b9a_23b4_a7b1 | 0x0d6e_8ac9_3cce_a91b | 0x20ab_5ea4_4cad_8dca
        | 0x2d1a_812e_23c2_b70f | 0x2dc1_a067_9103_6e46 | 0x36f0_4a4e_d0ad_1d9b
        | 0x3d12_1c93_c7f9_a057 | 0x4c97_c2ac_777e_bc3c | 0x4c9c_d93d_98b9_347f
        | 0x4fed_4bf6_248d_bea2 | 0x5429_17a7_b1af_4dcd | 0x5b91_9f37_8a79_b1a1
        | 0x5e19_7ce9_5da2_d6ad | 0x7398_df71_d31f_c190 | 0x782e_8e19_cfa2_1ce1
        | 0x8d08_99ce_5fcf_72a7 | 0x9523_3550_c259_a69e | 0x962a_7cfc_5520_cf4f
        | 0x9c15_f00b_c280_65f6 | 0xa998_3f75_e1e9_74a1 | 0xc5c4_a7e3_1b5a_a399
        | 0xd193_4235_b4c1_a802 | 0xdafa_edf3_b3cf_3c09 | 0xe510_f34f_4e2a_badb
        | 0xfb25_1bdc_3c45_0bd3 => Some(Wide),
        _ => None,
    }
}

impl Module {
    pub(super) fn optimize_read_paths(&mut self, context: &OptContext) -> bool {
        use crate::emit;
        let Some(p) = plan(emit::by_hash::current_hash()) else {
            return false;
        };
        // LanePairs can report a logical wave64. Use the physical host width.
        if !emit::host_nvidia_windows()
            || !emit::host_nvidia()
            || emit::lower::host_max_wave() != 32
            || !emit::HOST_BLACKWELL.load(Ordering::Relaxed)
        {
            return false;
        }
        match p {
            ReadPlan::Clamp(clamp) => self.share_clamp_room(clamp),
            ReadPlan::Rows => self.merge_read_rows(),
            ReadPlan::Wide => {
                if !self.coalesce_checked(true) {
                    return false;
                }
                self.drop_dead();
                true
            }
            ReadPlan::Vote => context.is_compute && self.fold_vote_lut(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input(module: &mut Module, number: usize) -> V {
        let type_id = module.int(32);
        let z = module.i32(0);
        module.emit_dx_op(number, "threadId.i32", Attr::ReadNone, type_id, 93, &[z])
    }

    fn clamp(module: &mut Module, number: usize, x: V, limit: V) -> V {
        let type_id = module.int(32);
        module.emit_dx_op(
            number,
            "binary.i32",
            Attr::ReadNone,
            type_id,
            40,
            &[x, limit],
        )
    }

    #[test]
    fn shifted_clamp_keeps_guest_wrap_and_proves_shift() {
        let mut m = Module::default();
        let block = m.new_block();
        let x = input(&mut m, block);
        let r = m.i32(REACH as u32);
        let bit_mask = m.i32(12);
        let shift = m.bin(block, Bin::And, x, bit_mask);
        let single = m.i32(1);
        let address = m.bin(block, Bin::Add, x, single);
        let a = clamp(&mut m, block, address, r);
        let overflow = m.i32(REACH as u32 + 1);
        let arr = m.array(2, m.type_of(x));
        let lds = m.global("out", arr, 3);
        for (index, (s, limit, succeeded)) in [
            (shift, r, true),
            (x, r, false),
            (overflow, r, false),
            (shift, overflow, false),
            (shift, r, true),
        ]
        .into_iter()
        .enumerate()
        {
            let running_sum = m.bin(block, Bin::Add, s, a);
            let y = clamp(&mut m, block, running_sum, limit);
            let V::Inst(instruction) = y else {
                unreachable!()
            };
            assert_eq!(
                m.shifted_clamp(instruction),
                succeeded.then_some((address, s))
            );
            if succeeded {
                let idx = m.i32(u32::from(index > 0));
                let element_result = m.element(block, lds, idx);
                m.store(block, element_result, y);
            }
        }
        m.terminate(block, Term::Ret);
        assert!(!m.share_clamp_room(3));
        assert!(m.share_clamp_room(2));
        assert_eq!(m.blocks[block].body.iter().filter(|&&id|matches!(m.insts[id as usize].op,Op::Bin(Bin::Sub,a,s,_) if a==r && s==shift)).count(),1);
        assert!(m.blocks[block].body.iter().any(|&this_body| {
            m.binary_i32_operands(&m.insts[this_body as usize].op, 40)
                .is_some_and(|(base, _)| base == address)
        }));
        let r = REACH as u32;
        for item in [0, 1, r - 1, r, r + 1, u32::MAX - 1, u32::MAX] {
            for displacement in [0, 4, 8, 12] {
                let address = item.wrapping_add(displacement);
                for this_item in [0, 4, 12, r - 1, r] {
                    assert_eq!(
                        address.min(r - this_item) + this_item,
                        (address.min(r) + this_item).min(r)
                    );
                }
            }
        }
    }

    #[test]
    fn constant_rows_require_matching_reads_and_an_unbroken_region() {
        for (write, different, merge) in [
            (false, false, true),
            (true, false, false),
            (false, true, false),
        ] {
            let mut m = Module::default();
            let block = m.new_block();
            let tail = m.new_block();
            let int_result = m.int(32);
            let input_result = input(&mut m, block);
            let table_row = m.i32(2);
            let following = m.i32(if different { 3 } else { 2 });
            let zero = m.i32(0);
            let arr = m.array(2, int_result);
            let lds = m.global("out", arr, 3);
            let element_result = m.element(block, lds, zero);
            let first = m.emit_dx_op(
                block,
                "cbufferLoadLegacy.i32",
                Attr::ReadOnly,
                int_result,
                59,
                &[input_result, table_row],
            );
            m.terminate(block, Term::Br(tail));
            if write {
                m.store(tail, element_result, first);
            }
            let second = m.emit_dx_op(
                tail,
                "cbufferLoadLegacy.i32",
                Attr::ReadOnly,
                int_result,
                59,
                &[input_result, following],
            );
            m.store(tail, element_result, second);
            m.terminate(tail, Term::Ret);
            assert_eq!(m.merge_read_rows(), merge);
            if merge {
                assert!(
                    m.blocks[tail]
                        .body
                        .iter()
                        .any(|&id| matches!(m.insts[id as usize].op,Op::Store(_,v) if v==first))
                );
            }
        }
    }

    #[test]
    fn packed_shift_widening_preserves_lanes_and_memory_order() {
        use crate::emit::shader::Shader;
        for (category, expect) in [
            ("adjacent", true),
            ("hole", false),
            ("barrier", false),
            ("store", false),
            ("atomic", false),
            ("uav", false),
            ("other", false),
            ("wrap", false),
            ("status", false),
            ("bad_lane", false),
        ] {
            let mut s = Shader::new(false);
            let this_entry = s.entry;
            let zero = s.m.i32(0);
            let thread_id = input(&mut s.m, this_entry);
            let bit_mask = s.m.i32(12);
            let shift = if category == "wrap" {
                thread_id
            } else {
                s.m.bin(this_entry, Bin::And, thread_id, bit_mask)
            };
            let h = if category == "uav" {
                s.root_uav_handle(0)
            } else {
                s.root_srv_handle(1)
            };
            let h2 = if category == "other" {
                s.root_srv_handle(2)
            } else {
                h
            };
            let u = s.m.undef(s.t.i32);
            let alignment = s.m.i32(4);
            let later = s.m.i32(if category == "hole" { 28 } else { 24 });
            let off = s.m.bin(this_entry, Bin::Add, shift, later);
            let m1 = s.m.i8(1);
            let tail = s.dx_op(
                this_entry,
                "rawBufferLoad.f32",
                Attr::ReadOnly,
                s.t.res_ret,
                139,
                &[h, off, u, m1, alignment],
            );
            let V::Inst(lane) = s.m.extract(
                this_entry,
                tail,
                match category {
                    "status" => 4,
                    "bad_lane" => 1,
                    _ => 0,
                },
            ) else {
                unreachable!()
            };
            if category == "barrier" {
                let flag_bits = s.m.i32(9);
                let void = s.m.void();
                s.dx_op(
                    this_entry,
                    "barrier",
                    Attr::NoDuplicate,
                    void,
                    80,
                    &[flag_bits],
                );
            }
            if category == "store" || category == "atomic" {
                let arr = s.m.array(1, s.t.i32);
                let global_result = s.m.global("lds", arr, 3);
                let pointer = s.m.element(this_entry, global_result, zero);
                if category == "store" {
                    s.m.store(this_entry, pointer, zero);
                } else {
                    s.m.atomic(this_entry, crate::emit::bitcode::Rmw::Add, pointer, zero);
                }
            }
            let earlier = s.m.i32(16);
            let first_off = s.m.bin(this_entry, Bin::Add, shift, earlier);
            let m3 = s.m.i8(3);
            let first = s.dx_op(
                this_entry,
                "rawBufferLoad.f32",
                Attr::ReadOnly,
                s.t.res_ret,
                139,
                &[h2, first_off, u, m3, alignment],
            );
            s.m.extract(this_entry, first, 0);
            s.m.terminate(this_entry, Term::Ret);
            assert_eq!(s.m.coalesce_checked(true), expect, "{category}");
            if expect {
                assert!(matches!(s.m.insts[lane as usize].op,Op::Extract(src,2) if src==first));
                assert_eq!(s.m.raw_read_args(first).unwrap().2, 3);
                s.m.verify_after("packed shift");
            }
        }
    }
}
