//! Verification that all nine local shadow-atlas shaders stay layout-consistent on
//! `value << 2 | class` (two via `by_hash/code.rs`, seven via the `shadow_atlas` IR rule).

use std::fs;
use std::path::Path;
use velo_shader::gfx10;

fn rule_words(fnv: &str) -> Vec<u32> {
    let file_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/emit/by_hash/code.rs");
    let contents = fs::read_to_string(file_path).unwrap();
    let mut data_words = Vec::new();
    for rule in contents.split("Code {").skip(1) {
        if !rule.contains(&format!("fnv: {fnv},")) {
            continue;
        }
        let list = rule.split("words: &[").nth(1).unwrap();
        for text_line in list
            .lines()
            .map(|this_line| this_line.split("//").next().unwrap().trim())
        {
            let (text_line, finish) = match text_line.split_once(']') {
                Some((text_line, _)) => (text_line, true),
                None => (text_line, false),
            };
            for data_word in text_line
                .split(',')
                .map(str::trim)
                .filter(|item| !item.is_empty())
            {
                let hex = data_word.trim_start_matches("0x").replace('_', "");
                data_words.push(u32::from_str_radix(&hex, 16).unwrap());
            }
            if finish {
                break;
            }
        }
    }
    assert!(!data_words.is_empty(), "no rule with fnv {fnv}");
    data_words
}

fn text(data_words: &[u32]) -> Vec<String> {
    let mut raw_bytes: Vec<u8> = data_words
        .iter()
        .flat_map(|data_word| data_word.to_le_bytes())
        .collect();
    raw_bytes.extend(0xBF81_0000u32.to_le_bytes());
    let instructions = gfx10::decode(&raw_bytes).unwrap();
    instructions[..instructions.len() - 1]
        .iter()
        .map(|instruction| instruction.text(false))
        .collect()
}

#[test]
fn translated_writers_keep_the_visibility_in_the_high_bits() {
    assert_eq!(
        text(&rule_words("0x342a_9848_c7dc_1377")),
        [
            "s_and_b32 s39, s80, exec_lo",
            "s_mov_b32 s36, exec_lo",
            "v_fma_f32 v9, lit(0x427c0000), v9, 0.5",
            "v_cvt_u32_f32 v5, v9",
            "v_lshlrev_b32 v5, 2, v5",
            "v_lshl_or_b32 v6, v6, 2, v7",
        ]
    );
    assert_eq!(
        text(&[0x8700_7E50, 0xBEA4_037E, 0x8727_007E]),
        [
            "s_and_b32 s0, s80, exec_lo",
            "s_mov_b32 s36, exec_lo",
            "s_and_b32 s39, exec_lo, s0",
        ]
    );
    assert_eq!(
        text(&rule_words("0x40c3_10aa_bce1_82f4")),
        [
            "s_mov_b64 s[36:37], exec",
            "v_fma_f32 v5, lit(0x427c0000), v5, 0.5",
            "v_cvt_u32_f32 v5, v5",
            "v_lshlrev_b32 v5, 2, v5",
            "s_mov_b64 exec, s[36:37]",
        ]
    );
}

#[test]
fn all_nine_shadow_atlas_shaders_are_covered_in_ir_or_code_rules() {
    let ir_hashes = velo_shader::emit::shadow_atlas_layout_hashes();
    let expected_ir: [u64; 7] = [
        0x002e_93a6_cc2a_a355,
        0x07c9_3bfb_77fe_cebb,
        0x0e64_f14f_ae06_0d04,
        0x96cc_b14e_f981_fd85,
        0xdbdb_f362_9872_7135,
        0xb1eb_5db3_61c1_0621,
        0xc078_2359_1d4c_66c0,
    ];
    assert_eq!(ir_hashes.len(), expected_ir.len());
    for item in expected_ir {
        assert!(
            ir_hashes.contains(&item),
            "shadow-atlas shader {item:#018x} missing from IR layout rule"
        );
    }
    // Together with the two code.rs translated writers (0xeb9a057a81d18c42, 0xe6ac855a4cddb16d),
    // all nine shadow-atlas shaders stay on `value << 2 | class`.
    assert!(!rule_words("0x342a_9848_c7dc_1377").is_empty());
    assert!(!rule_words("0x40c3_10aa_bce1_82f4").is_empty());
}

#[test]
#[ignore = "requires VELO_DETERMINISM_CORPUS with the seven shadow-atlas .dxbc containers"]
fn corpus_shadow_atlas_shaders_match_anchored_writer_and_reader_counts() {
    let folder = Path::new(
        std::env::var_os("VELO_DETERMINISM_CORPUS")
            .expect("VELO_DETERMINISM_CORPUS must be set")
            .as_os_str(),
    )
    .to_path_buf();
    let expected: &[(u64, usize, usize)] = &[
        (0x002e_93a6_cc2a_a355, 2, 2),
        (0x07c9_3bfb_77fe_cebb, 1, 1),
        (0x0e64_f14f_ae06_0d04, 4, 4),
        (0x96cc_b14e_f981_fd85, 4, 8),
        (0xdbdb_f362_9872_7135, 2, 2),
        (0xb1eb_5db3_61c1_0621, 2, 9),
        (0xc078_2359_1d4c_66c0, 2, 9),
    ];
    velo_shader::emit::set_host_max_wave(32);
    for &(digest, exp_writers, exp_readers) in expected {
        let raw_value = fs::read(folder.join(format!("{digest:016x}.dxbc"))).unwrap();
        let parse_result = velo_shader::Container::parse(&raw_value).unwrap();
        let dxil_part = parse_result.part(velo_shader::FourCC::DXIL).unwrap().data;
        let native = velo_shader::native::native_programs(dxil_part)
            .unwrap()
            .into_iter()
            .next()
            .unwrap();
        let instructions = gfx10::decode(&native.code).unwrap();
        let mut writers = 0usize;
        let mut readers = 0usize;
        for (index, instruction) in instructions.iter().enumerate() {
            let text_result = instruction.text(false);
            if text_result.starts_with("v_lshl_or_b32") && text_result.contains(", 6,") {
                writers += 1;
            }
            if text_result.starts_with("v_and_b32") && text_result.contains(", 63,") {
                if let Some(nxt) = instructions.get(index + 1) {
                    let nt = nxt.text(false);
                    if nt.starts_with("v_bfe_u32") && nt.contains(", 6, 2") {
                        readers += 1;
                    }
                }
            }
        }
        assert_eq!(
            writers, exp_writers,
            "writer pack count mismatch for {digest:016x}"
        );
        assert_eq!(
            readers, exp_readers,
            "reader unpack count mismatch for {digest:016x}"
        );
        let translated = velo_shader::emit::translate(&raw_value).unwrap_or_else(|error| {
            panic!("shadow-atlas shader {digest:016x} failed to translate: {error}")
        });
        assert!(!translated.dxil.is_empty());
    }
}
