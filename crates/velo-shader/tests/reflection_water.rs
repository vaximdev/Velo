//! CS_TemporalResolve2_Water (`9a33a94e28209a2f`, fnv `0x50dd_1599_dd20_8467`)
//! full-resolution patches (adapted from upstream community shader-translator
//! contributors, GPL-3.0-or-later).
//!
//! Reads the data file `src/emit/by_hash/code.rs` directly, matching
//! `tests/reflection_cache.rs` and `tests/reflection_filter.rs`.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::Path;
use velo_shader::gfx10;

const WATER: &str = "0x50dd_1599_dd20_8467"; // 9a33a94e28209a2f
const WATER_LEN: usize = 78528;

struct ParsedRule {
    len: usize,
    from: usize,
    to: usize,
    every_host: bool,
    words: Vec<u32>,
}

fn water_rules() -> Vec<ParsedRule> {
    let file_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/emit/by_hash/code.rs");
    let contents = fs::read_to_string(file_path).unwrap();
    let mut rules = Vec::new();
    for rule in contents.split("Code {").skip(1) {
        if !rule.contains(&format!("fnv: {WATER},")) {
            continue;
        }
        let length: usize = rule
            .split("len:")
            .nth(1)
            .unwrap()
            .split(',')
            .next()
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        let origin = usize::from_str_radix(
            rule.split("from: 0x")
                .nth(1)
                .unwrap()
                .split(',')
                .next()
                .unwrap()
                .trim(),
            16,
        )
        .unwrap();
        let destination = usize::from_str_radix(
            rule.split("to: 0x")
                .nth(1)
                .unwrap()
                .split(',')
                .next()
                .unwrap()
                .trim(),
            16,
        )
        .unwrap();
        let every_host = rule
            .split("every_host:")
            .nth(1)
            .unwrap()
            .split(',')
            .next()
            .unwrap()
            .trim()
            == "true";
        let mut data_words = Vec::new();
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
        rules.push(ParsedRule {
            len: length,
            from: origin,
            to: destination,
            every_host,
            words: data_words,
        });
    }
    rules
}

fn water_rule(origin: usize) -> ParsedRule {
    water_rules()
        .into_iter()
        .find(|item| item.from == origin)
        .unwrap()
}

fn text(data_words: &[u32]) -> Vec<String> {
    text_at(0, data_words)
}

fn text_at(location: usize, data_words: &[u32]) -> Vec<String> {
    const S_NOP: u32 = 0xBF80_0000;
    let owned = |w: u32| matches!(w >> 16, 0xBF81 | 0xBF82 | 0xBF84 | 0xBF85 | 0xBF87);
    let plain: Vec<u32> = data_words
        .iter()
        .map(|&data_word| if owned(data_word) { S_NOP } else { data_word })
        .collect();
    let mut raw_bytes: Vec<u8> = plain
        .iter()
        .flat_map(|this_plain| this_plain.to_le_bytes())
        .collect();
    raw_bytes.extend(0xBF81_0000u32.to_le_bytes());
    let instructions = gfx10::decode(&raw_bytes).unwrap();
    let mut texts: Vec<String> = instructions[..instructions.len() - 1]
        .iter()
        .map(|instruction| instruction.text(true))
        .collect();
    if data_words.iter().any(|&data_word| owned(data_word)) {
        assert_eq!(texts.len(), data_words.len());
        for (index, &data_word) in data_words
            .iter()
            .enumerate()
            .filter(|(_, data_word)| owned(**data_word))
        {
            let destination = (location + 4 * index + 4)
                .wrapping_add_signed(4 * isize::from(data_word as u16 as i16));
            texts[index] = match data_word >> 16 {
                0xBF81 => "s_endpgm".to_owned(),
                0xBF82 => format!("s_branch {destination:#x}"),
                0xBF84 => format!("s_cbranch_scc0 {destination:#x}"),
                0xBF85 => format!("s_cbranch_scc1 {destination:#x}"),
                _ => format!("s_cbranch_vccnz {destination:#x}"),
            };
        }
    }
    texts
}

#[derive(Default)]
struct Lane {
    r: HashMap<String, u32>,
    scc: bool,
}

impl Lane {
    fn get(&self, contents: &str) -> u32 {
        match contents.parse::<i64>() {
            Ok(n) => n as u32,
            Err(_) => *self
                .r
                .get(contents)
                .unwrap_or_else(|| panic!("{contents} read before it is written")),
        }
    }

    fn run(&mut self, contents: &str) {
        let (name, operations) = contents.split_once(' ').unwrap();
        let operations: Vec<&str> = operations.split(", ").collect();
        let (left, right) = (
            operations.get(1).map(|operation| self.get(operation)),
            operations.get(2).map(|operation| self.get(operation)),
        );
        let value = match name {
            "v_cvt_u32_f32" => f32::from_bits(left.unwrap()) as u32,
            "s_add_i32" | "v_add_nc_u32" => left.unwrap().wrapping_add(right.unwrap()),
            "s_sub_i32" => left.unwrap().wrapping_sub(right.unwrap()),
            "s_lshr_b32" => left.unwrap() >> right.unwrap(),
            "s_lshl_b32" => left.unwrap() << right.unwrap(),
            "s_and_b32" | "v_and_b32" => left.unwrap() & right.unwrap(),
            "v_lshlrev_b32" => right.unwrap() << left.unwrap(),
            "v_lshrrev_b32" => right.unwrap() >> left.unwrap(),
            "s_cmp_eq_u32" => {
                self.scc = self.get(operations[0]) == left.unwrap();
                return;
            }
            _ => panic!("unexpected instruction {contents}"),
        };
        self.r.insert(operations[0].to_owned(), value);
    }
}

#[test]
fn water_rules_are_every_host_and_non_overlapping() {
    let rules = water_rules();
    assert_eq!(rules.len(), 5);
    let mut occupied = vec![false; WATER_LEN];
    for rule in &rules {
        assert_eq!(rule.len, WATER_LEN);
        assert!(rule.every_host);
        assert_eq!((rule.from % 4, rule.to % 4), (0, 0));
        let padding = match rule.from {
            0x88 => 16,
            0x11e8c => 1,
            _ => 0,
        };
        assert_eq!(rule.to, rule.from + 4 * (rule.words.len() + padding));
        assert!(!occupied[rule.from..rule.to].contains(&true));
        occupied[rule.from..rule.to].fill(true);
    }
}

#[test]
fn water_history_halves_only_the_half_resolution_candidates() {
    let rule = water_rule(0x11e8c);
    assert_eq!(rule.to, 0x11ea8);
    let instructions = text_at(rule.from, &rule.words);
    assert_eq!(
        instructions,
        [
            "s_and_b64 vcc, exec, s[6:7]",
            "v_cvt_u32_f32 v14, v14",
            "v_cvt_u32_f32 v15, v15",
            "s_cbranch_vccnz 0x11f48",
            "v_lshrrev_b32 v14, 1, v14",
            "v_lshrrev_b32 v15, 1, v15",
        ]
    );
    for (cx, cy) in [(1u32, 1u32), (1280, 719), (3838, 2158), (16382, 16382)] {
        for index in cx - 1..=cx + 1 {
            for this_index in cy - 1..=cy + 1 {
                let mut lane = Lane::default();
                lane.r.insert("v14".to_owned(), (index as f32).to_bits());
                lane.r
                    .insert("v15".to_owned(), (this_index as f32).to_bits());
                for instruction in &instructions[1..3] {
                    lane.run(instruction);
                }
                assert_eq!((lane.get("v14"), lane.get("v15")), (index, this_index));
                for instruction in &instructions[4..] {
                    lane.run(instruction);
                }
                let previous = |number: u32| (0.5 * number as f32) as u32;
                assert_eq!(
                    (lane.get("v14"), lane.get("v15")),
                    (previous(index), previous(this_index))
                );
            }
        }
    }
}

#[test]
fn water_writes_each_pixel_once_at_both_resolutions() {
    let head = text(&water_rule(0x88).words);
    let shifts = text(&water_rule(0x1d0).words);
    let cmp_rule = water_rule(0x12f98);
    assert_eq!((cmp_rule.from, cmp_rule.to), (0x12f98, 0x12f9c));
    let compare = text(&cmp_rule.words);
    assert_eq!(compare, ["s_cmp_eq_u32 s96, 0"]);
    let branch_rule = water_rule(0x13048);
    assert_eq!((branch_rule.from, branch_rule.to), (0x13048, 0x1304c));
    assert_eq!(
        text_at(branch_rule.from, &branch_rule.words),
        ["s_cbranch_scc1 0x131d4"]
    );

    for factor in [1u32, 2] {
        let groups = factor * factor;
        let mut pixels = HashSet::new();
        for group in 0..groups * 2 {
            for thread in 0..64 {
                let mut lane = Lane::default();
                for (name, value) in [("s75", factor), ("s16", groups), ("s10", group)] {
                    lane.r.insert(name.to_owned(), value);
                }
                for instruction in &head {
                    lane.run(instruction);
                }
                let tile = lane.get("s6");
                let quarter = lane.get("s17");
                assert_eq!((tile, quarter), (group / groups, group % groups));
                let x = tile * factor * 8 + quarter % factor * 8 + thread % 8;
                let y = quarter / factor * 8 + thread / 8;
                lane.r.insert("v10".to_owned(), x);
                lane.r.insert("v11".to_owned(), y);
                for instruction in &shifts {
                    lane.run(instruction);
                }
                assert_eq!((lane.get("v10"), lane.get("v11")), (x, y));
                let base = (lane.get("v0"), lane.get("v1"));
                assert_eq!(base, (x * 2 / factor, y * 2 / factor));
                lane.run(&compare[0]);
                let side = if lane.scc { 1 } else { 2 };
                assert_eq!(side, 2 / factor);
                for index in 0..side {
                    for dx in 0..side {
                        let pixel = (base.0 + dx, base.1 + index);
                        assert!(
                            pixel.0 < 32 && pixel.1 < 16 && pixels.insert(pixel),
                            "{pixel:?}"
                        );
                    }
                }
            }
        }
        assert_eq!(pixels.len(), 32 * 16);
    }
}
