//! Issue #1474: the reflections' two temporal resolves keep a cache of reflection
//! texels in LDS that the console's builds index as `x * 8 + y`, which holds what
//! a thread group reads at half resolution only. The rules of `code.rs` make it
//! `x * 16 + y`, filled in three passes, with the samples' positions moved behind
//! the colours, and `lds_bytes.rs` gives both programs the LDS that takes.
//!
//! Here, not in `src/`: `emit/by_hash.rs` is among `velo_shader::sources`, and
//! a test added to it would change the key of every kept translation. The rules
//! are read from the text of the two data files, whose tables are the crate's
//! own. That ties this test to their layout: in `code.rs` each rule starting at
//! `Code {`, its `fnv: 0x..,` on one line and its `words: &[` list closed by
//! `]` outside comments; in `lds_bytes.rs` one entry a line. A reflow of those
//! files that breaks these can fail this test without any regression in the
//! rules.

use std::fs;
use std::path::Path;
use velo_shader::gfx10;

const OPAQUE: &str = "0x425f_4f8e_ab8c_7578"; // 71883e40620a567a
const ALPHA: &str = "0x4a91_3b36_d8c4_f41d"; // 34992f2b65a789a5

fn data(name: &str) -> String {
    let file_path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("src/emit/by_hash")
        .join(name);
    fs::read_to_string(file_path).unwrap()
}

/// The words of every rule of `code.rs` whose `fnv` is `fnv`, in table order.
fn rule_words(fnv: &str) -> Vec<u32> {
    let contents = data("code.rs");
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

/// `words` in SP3 syntax (both programs are of 64-lane waves).
fn text(data_words: &[u32]) -> Vec<String> {
    let mut raw_bytes: Vec<u8> = data_words
        .iter()
        .flat_map(|data_word| data_word.to_le_bytes())
        .collect();
    raw_bytes.extend(0xBF81_0000u32.to_le_bytes()); // s_endpgm, so the decoder ends there
    let instructions = gfx10::decode(&raw_bytes).unwrap();
    instructions[..instructions.len() - 1]
        .iter()
        .map(|instruction| instruction.text(true))
        .collect()
}

/// The LDS `lds_bytes.rs` gives the program whose code has `fnv`.
fn lds_bytes(fnv: &str) -> u32 {
    let contents = data("lds_bytes.rs");
    let text_line = contents
        .lines()
        .map(|this_line| this_line.split("//").next().unwrap())
        .find(|item| item.contains(fnv))
        .unwrap_or_else(|| panic!("no LDS for fnv {fnv}"));
    let fields: Vec<&str> = text_line
        .split(',')
        .map(|item| item.trim().trim_matches(['(', ')']))
        .collect();
    fields[2].parse().unwrap()
}

#[test]
fn the_cache_has_sixteen_entries_a_column() {
    // 71883e40620a567a: the fill's (x, y) and entry, the position's store and the
    // test of three passes, then the reads (the pixel's own entry, a column's, and
    // the five positions).
    assert_eq!(
        text(&rule_words(OPAQUE)),
        [
            "v_and_b32 v11, 15, v7",
            "v_lshrrev_b32 v12, 4, v7",
            "v_lshl_add_u32 v11, v11, 4, v12",
            "ds_write_b32 v19, v12 offset:3332",
            "v_cmpx_le_u32 exec, lit(0x00000080), v7",
            "v_lshl_add_u32 v6, v12, 4, v11",
            "v_add_lshl_u32 v39, s12, v12, 4",
            "ds_read_b32 v43, v43 offset:3332",
            "ds_read_b32 v43, v43 offset:3332",
            "ds_read_b32 v43, v43 offset:3332",
            "ds_read_b32 v43, v43 offset:3332",
            "ds_read_b32 v42, v42 offset:3332",
        ]
    );
    // The words they replace: the title's 8 entries a column, positions at 4, one pass.
    assert_eq!(
        text(&[
            0x3616_0E87,
            0x2C18_0E83,
            0xD746_000B,
            0x0431_070B,
            0xD834_0004,
            0x0000_0C13,
            0x7DA8_0EFF,
            0xFFFF_FFC0,
        ]),
        [
            "v_and_b32 v11, 7, v7",
            "v_lshrrev_b32 v12, 3, v7",
            "v_lshl_add_u32 v11, v11, 3, v12",
            "ds_write_b32 v19, v12 offset:4",
            "v_cmpx_gt_u32 exec, lit(0xffffffc0), v7",
        ]
    );
    // 34992f2b65a789a5: the same, with its nine `<< 3` of an x.
    assert_eq!(
        text(&rule_words(ALPHA)),
        [
            "v_and_b32 v14, 15, v6",
            "v_lshrrev_b32 v15, 4, v6",
            "v_lshl_add_u32 v14, v14, 4, v15",
            "ds_write_b32 v21, v15 offset:3332",
            "v_cmpx_le_u32 exec, lit(0x00000080), v6",
            "v_lshl_add_u32 v9, v7, 4, v8",
            "v_add_lshl_u32 v27, v27, v7, 4",
            "ds_read_b32 v30, v30 offset:3332",
            "v_lshl_add_u32 v30, v27, 4, v8",
            "ds_read_b32 v30, v30 offset:3332",
            "v_add_lshl_u32 v28, v28, v7, 4",
            "ds_read_b32 v30, v30 offset:3332",
            "v_lshlrev_b32 v26, 4, v23",
            "v_lshlrev_b32 v25, 4, v24",
            "v_lshlrev_b32 v31, 4, v31",
            "ds_read_b32 v27, v27 offset:3332",
            "v_lshlrev_b32 v31, 4, v31",
            "ds_read_b32 v27, v27 offset:3332",
        ]
    );
}

/// The positions start behind the colours of entries 0..255 (three dwords each from
/// byte 260, which the rules leave where they are) and end inside the program's LDS.
#[test]
fn the_cache_fits_its_lds() {
    for fnv in [OPAQUE, ALPHA] {
        let offsets: Vec<u32> = text(&rule_words(fnv))
            .iter()
            .filter(|item| item.starts_with("ds_"))
            .map(|item| item.rsplit("offset:").next().unwrap().parse().unwrap())
            .collect();
        let positions = offsets[0];
        assert_eq!(
            offsets.len(),
            6,
            "{fnv}: one store and five reads of a position"
        );
        assert!(
            offsets
                .iter()
                .all(|&displacement| displacement == positions),
            "{fnv}: {offsets:?}"
        );
        assert!(
            positions.is_multiple_of(4) && positions >= 260 + 12 * 256,
            "{fnv}: positions at {positions}"
        );
        assert!(
            positions + 4 * 256 <= lds_bytes(fnv),
            "{fnv}: {} bytes of LDS",
            lds_bytes(fnv)
        );
    }
}
