//! Runtime hooks for composite grading, vignette strength and the output shoulder.

use super::join::HDR;
use crate::det::HashMap;
use crate::gfx10::{Fields, NULL, Operand};
use crate::ir;
use crate::ir::{Inst, Program, Reg, Value};
use std::sync::OnceLock;

pub const PROGRAMS: &[u64] = &[
    0x7c64_9c42_2f62_08e4,
    0x0416_2eae_d327_d750,
    0x0d51_6ef9_c316_e80e,
    0x21da_915f_3071_c7a5,
    0x31d2_5b75_128c_30a0,
    0x5970_ee6d_bc47_ec61,
    0x6318_f669_e4f1_7d65,
    0x7a5b_7c59_1df6_8abf,
    0x7e42_3c68_e634_6a24,
    0xbe9c_4e35_19c1_360a,
    0xbfd6_18d6_a92d_6fbd,
    0xedc1_d860_ca8c_db6f,
];

pub const BLITS: &[u64] = &[0x76cf_2130_6691_cd0c, 0x6c94_8c6e_5643_0fb7];

#[derive(Clone, Copy, Default)]
struct Settings {
    join: bool,
    vignette_off: bool,
}

static SETTINGS: OnceLock<Settings> = OnceLock::new();

/// The host supplies both options before it opens the shader cache.
pub fn set(join: bool, vignette_off: bool) {
    SETTINGS.get_or_init(|| Settings { join, vignette_off });
}

fn settings() -> Settings {
    SETTINGS.get().copied().unwrap_or_default()
}

pub fn on() -> bool {
    settings().join
}

pub fn joined(hash: u64) -> bool {
    matches!(cache_tag(hash), Some(41 | 42))
}

pub fn vignette_only(digest: u64) -> bool {
    cache_tag(digest) == Some(43)
}

pub fn needs_layer_constants(digest: u64) -> bool {
    cache_tag(digest).is_some()
}

fn tag(digest: u64, settings: Settings) -> Option<u64> {
    if PROGRAMS.contains(&digest) {
        if settings.join {
            Some(41)
        } else if settings.vignette_off {
            Some(43)
        } else {
            None
        }
    } else if settings.join && BLITS.contains(&digest) {
        Some(42)
    } else {
        None
    }
}

pub fn cache_tag(digest: u64) -> Option<u64> {
    tag(digest, settings())
}

type Place = (usize, usize);

#[derive(Clone, Copy, Default)]
pub(super) struct Sites {
    pub lut: Option<Site>,
    pub blit: Option<Blit>,
    pub masks: [Option<(usize, usize, u8)>; 2],
    pub hdr_flag: Option<Place>,
    pub bloom: Option<Place>,
    pub finite_adds: Option<[Place; 3]>,
}

pub(super) fn finite_composite(hash: u64) -> bool {
    matches!(hash, 0x6318_f669_e4f1_7d65 | 0x7c64_9c42_2f62_08e4)
}

pub(super) fn sites(program: &Program, digest: u64) -> Sites {
    let tag = cache_tag(digest);
    let finite = finite_composite(digest);
    if tag.is_none() && !finite {
        return Sites::default();
    }

    let code = Code::new(program);
    let mut sites = Sites::default();
    if matches!(tag, Some(41 | 43)) {
        sites.masks = [
            logged(digest, find_vignette(&code)),
            logged(digest, find_tint(&code)),
        ];
    }
    if tag == Some(41) {
        sites.hdr_flag =
            find_cb_load(&code, 0x500, "s_buffer_load_dword", 12, None).map(|(site, _, _)| site);
    }
    if tag == Some(41) || finite {
        if let Some((mut lut, adds)) = logged(digest, find(&code)) {
            if finite {
                sites.finite_adds = Some(adds);
            }
            if tag == Some(41) {
                lut.hdr_flag = sites.hdr_flag;
                sites.lut = (lut.hdr_flag.is_some()).then_some(lut);
                if lut.hdr_flag.is_none() {
                    eprintln!("HDR-JOIN {digest:016x}: not joined: composite HDR flag is absent");
                }
            }
        }
    }
    if tag == Some(42) {
        sites.blit = logged(digest, find_blit(&code, digest));
    }
    if finite {
        sites.bloom = unique(code.insts().filter_map(|(b, i, instruction, _)| {
            let Fields::Image {
                rsrc,
                dim: 1,
                dmask,
                ..
            } = instruction.fields
            else {
                return None;
            };
            (instruction.name() == "image_sample"
                && dmask & 7 == 7
                && descriptor(&code, instruction, scalar(rsrc)?, 0x4e0).is_some())
            .then_some((b, i))
        }));
    }
    sites
}

fn logged<T>(digest: u64, result: Result<T, &'static str>) -> Option<T> {
    result
        .map_err(|reason| eprintln!("HDR-JOIN {digest:016x}: not joined: {reason}"))
        .ok()
}

struct Code<'a> {
    p: &'a Program,
    text: Vec<Vec<String>>,
    defs: HashMap<Value, Place>,
    idoms: Vec<usize>,
}

impl<'a> Code<'a> {
    fn new(program: &'a Program) -> Self {
        let order = ir::reverse_postorder(&program.blocks);
        let mut index = vec![usize::MAX; program.blocks.len()];
        for (this_index, &second) in order.iter().enumerate() {
            index[second] = this_index;
        }
        let contents = program
            .blocks
            .iter()
            .map(|this_block| {
                this_block
                    .insts
                    .iter()
                    .map(|instruction| instruction.machine.text(program.wave64))
                    .collect()
            })
            .collect();
        let definitions = program
            .blocks
            .iter()
            .enumerate()
            .flat_map(|(this_index, block)| {
                block
                    .insts
                    .iter()
                    .enumerate()
                    .flat_map(move |(i, instruction)| {
                        instruction
                            .writes
                            .iter()
                            .map(move |&(_, value)| (value, (this_index, i)))
                    })
            })
            .collect();
        Self {
            p: program,
            text: contents,
            defs: definitions,
            idoms: ir::idoms(&program.blocks, &order, &index),
        }
    }

    fn insts(&self) -> impl Iterator<Item = (usize, usize, &'a Inst, &str)> {
        self.p
            .blocks
            .iter()
            .zip(&self.text)
            .enumerate()
            .flat_map(|(index, (block, contents))| {
                block.insts.iter().zip(contents).enumerate().map(
                    move |(this_index, (instruction, content))| {
                        (index, this_index, instruction, content.as_str())
                    },
                )
            })
    }

    fn dominates(&self, (origin, i): Place, (mut destination, j): Place) -> bool {
        if origin == destination {
            return i < j;
        }
        loop {
            let following = self.idoms[destination];
            if following == usize::MAX || following == destination {
                return false;
            }
            if following == origin {
                return true;
            }
            destination = following;
        }
    }
}

fn unique<T>(mut items: impl Iterator<Item = T>) -> Option<T> {
    let first = items.next()?;
    items.next().is_none().then_some(first)
}

fn scalar(operand: Operand) -> Option<u8> {
    match operand {
        Operand::Scalar { code, .. } => Some(code),
        _ => None,
    }
}

fn s_load(instruction: &Inst, name: &str, byte: i32) -> Option<(u8, u8)> {
    let Fields::Smem {
        base,
        data: Some(payload),
        offset: displacement,
        soffset,
        ..
    } = instruction.fields
    else {
        return None;
    };
    if instruction.name() == name && displacement == byte && scalar(soffset) == Some(NULL) {
        Some((scalar(base)?, scalar(payload)?))
    } else {
        None
    }
}

/// All four descriptor dwords must come from the same table load.
fn descriptor(code: &Code, instruction: &Inst, base: u8, byte: i32) -> Option<[Value; 2]> {
    let &(get_result, result) = code.defs.get(&instruction.read(Reg::S(base))?)?;
    let load = &code.p.blocks[get_result].insts[result];
    let (table, destination) =
        s_load(load, "s_load_dwordx4", byte).or_else(|| s_load(load, "s_load_dwordx8", byte))?;
    for index in 0..4 {
        if instruction.read(Reg::S(base + index))? != load.write(Reg::S(destination + index))? {
            return None;
        }
    }
    Some([load.read(Reg::S(table))?, load.read(Reg::S(table + 1))?])
}

fn find_cb_load(
    code: &Code,
    descriptor_byte: i32,
    name: &str,
    load_byte: i32,
    table: Option<[Value; 2]>,
) -> Option<(Place, Value, [Value; 2])> {
    unique(code.insts().filter_map(|(b, i, instruction, _)| {
        let (base, payload) = s_load(instruction, name, load_byte)?;
        let actual = descriptor(code, instruction, base, descriptor_byte)?;
        if table.is_some_and(|table| actual != table) {
            return None;
        }
        Some(((b, i), instruction.write(Reg::S(payload))?, actual))
    }))
}

/// The composite's vignette: the instruction (block, place) that makes its strength and the
/// register it writes. The join scales it by the layer's vignette setting (`VELO_HDR_VIGNETTE`).
///
/// The shape, as in 7c649c422f6208e4 (0x1274, 0x1294): an `image_sample` of one channel
/// (`dmask:0x8`) of a 1-D texture into a register, and the first `v_mul_legacy_f32 d, sN, d` of
/// that register after it in its block.
fn find_vignette(code: &Code) -> Result<(usize, usize, u8), &'static str> {
    unique(code.insts().filter_map(|(b, i, instruction, t)| {
        if instruction.name() != "v_mul_legacy_f32" {
            return None;
        }
        let operands_result = operands(t);
        let [destination, factor, source] = operands_result[..] else {
            return None;
        };
        if destination != source || !factor.starts_with('s') {
            return None;
        }
        let register = vreg(destination)?;
        let &(sb, si) = code.defs.get(&instruction.read(Reg::V(register))?)?;
        let sample = &code.p.blocks[sb].insts[si];
        (sb == b
            && si < i
            && sample.name() == "image_sample"
            && matches!(
                sample.fields,
                Fields::Image {
                    dim: 0,
                    dmask: 8,
                    ..
                }
            ))
        .then_some((b, i, register))
    }))
    .ok_or("expected one vignette mask")
}

/// The composite's second vignette mask: the instruction (block, place) that makes it and its register.
///
/// The shape, as in 7c649c422f6208e4 (0x984 to 0x9b0): `v_mul_legacy_f32 d, sN, d`, then three
/// `v_fma_f32 t, c, x, -x` (a colour times a tint, less itself), then three
/// `v_fma_f32 y, t, d, x` or `v_fmac_f32 x, t, d` (that much of the tint, by the strength).
fn find_tint(code: &Code) -> Result<(usize, usize, u8), &'static str> {
    let mut located = None;
    for (this_index, texts) in code.text.iter().enumerate() {
        let instructions = &code.p.blocks[this_index].insts;
        for item in 0..texts.len().saturating_sub(6) {
            let operands_result = operands(&texts[item]);
            if !(texts[item].starts_with("v_mul_legacy_f32 ")
                && operands_result.len() == 3
                && operands_result[0] == operands_result[2]
                && operands_result[1].starts_with('s'))
            {
                continue;
            }
            let d = operands_result[0];
            let Some(r) = vreg(d) else { continue };
            let Some(strength) = instructions[item].write(Reg::V(r)) else {
                continue;
            };
            let mut tints: Vec<_> = (1..=3)
                .filter_map(|this_item| {
                    let result = operands(&texts[item + this_item]);
                    if !texts[item + this_item].starts_with("v_fma_f32 ")
                        || result.len() != 4
                        || result[3].strip_prefix('-') != Some(result[2])
                    {
                        return None;
                    }
                    let register = Reg::V(vreg(result[0])?);
                    Some((register, instructions[item + this_item].write(register)?))
                })
                .collect();
            let blends = tints.len() == 3
                && (4..=6).all(|this_item| {
                    let result = operands(&texts[item + this_item]);
                    let inst = &instructions[item + this_item];
                    if !matches!(inst.name(), "v_fma_f32" | "v_fmac_f32")
                        || result.len() < 3
                        || result[2] != d
                        || inst.read(Reg::V(r)) != Some(strength)
                    {
                        return false;
                    }
                    let Some(register) = vreg(result[1]).map(Reg::V) else {
                        return false;
                    };
                    let Some(index) = tints.iter().position(|&(tr, inner_item)| {
                        register == tr && inst.read(tr) == Some(inner_item)
                    }) else {
                        return false;
                    };
                    tints.swap_remove(index);
                    true
                });
            if blends {
                if located.is_some() {
                    return Err("the HDR join: two tints of the shape");
                }
                located = Some((this_index, item, r));
            }
        }
    }
    located.ok_or("the HDR join: no tint of the shape")
}

/// The blit's shoulder: the instruction (block, place) that makes the factor the picture is
/// scaled by, the register it writes, and the title's transfer mode (0 gamma, 1 sRGB, 2 scRGB,
/// 3 PQ).
///
/// The shape, as in 76cf21306691cd0c: `v_mul_legacy_f32 f, a, b` whose result the next three
/// instructions each multiply a channel by (`v_mul_legacy_f32 x, f, c`), and the mode the
/// first dword of `s_buffer_load_dwordx2 .., .., 0x000058`.
#[derive(Clone, Copy)]
pub(super) struct Blit {
    pub shoulder: Place,
    pub reg: u8,
    pub mode: Value,
    pub dither_flag: Option<Value>,
}

fn find_blit(code: &Code, digest: u64) -> Result<Blit, &'static str> {
    let (mode_place, chosen_mode, table) =
        find_cb_load(code, 0, "s_buffer_load_dwordx2", 0x58, None)
            .ok_or("output mode does not come from the display view")?;
    // Calibration and display controls come from different entries in that same table.
    if !code.insts().any(|(_, _, instruction, _)| {
        s_load(instruction, "s_load_dwordx4", 0x60)
            .or_else(|| s_load(instruction, "s_load_dwordx8", 0x60))
            .is_some_and(|(base, _)| {
                [
                    instruction.read(Reg::S(base)),
                    instruction.read(Reg::S(base + 1)),
                ] == table.map(Some)
            })
    }) {
        return Err("output display and calibration views do not share a table");
    }
    let (shoulder, register) = unique(code.insts().filter_map(|(b, i, instruction, t)| {
        if instruction.name() != "v_mul_legacy_f32" || !code.dominates(mode_place, (b, i)) {
            return None;
        }
        let register = vreg(*operands(t).first()?)?;
        let factor = instruction.write(Reg::V(register))?;
        let following = code.p.blocks[b].insts.get(i + 1..i + 4)?;
        following
            .iter()
            .all(|this_following| {
                this_following.name() == "v_mul_legacy_f32"
                    && this_following.read(Reg::V(register)) == Some(factor)
                    && this_following.write(Reg::V(register)).is_none()
            })
            .then_some(((b, i), register))
    }))
    .ok_or("expected one output shoulder")?;
    let dither_flag = if digest == BLITS[1] {
        [
            "s_buffer_load_dwordx4",
            "s_buffer_load_dwordx2",
            "s_buffer_load_dword",
            "s_buffer_load_dwordx8",
        ]
        .into_iter()
        .find_map(|name| find_cb_load(code, 0x80, name, 32, Some(table)))
        .filter(|(flag, _, _)| {
            code.insts()
                .filter(|(_, _, inst, _)| matches!(inst.fields, Fields::Exp { target: 0, .. }))
                .all(|(b, i, _, _)| {
                    code.dominates(*flag, (b, i)) && code.dominates(mode_place, (b, i))
                })
        })
        .map(|(_, value, _)| value)
    } else {
        None
    };
    if digest == BLITS[1] && dither_flag.is_none() {
        eprintln!("HDR-JOIN {digest:016x}: not joined: native dither flag is absent");
    }
    Ok(Blit {
        shoulder,
        reg: register,
        mode: chosen_mode,
        dither_flag,
    })
}

/// Where the join goes in a composite and what it is handed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Site {
    /// The LUT's sample (`image_sample_lz`, 3-D).
    pub sample: Place,
    /// The picture before the grade: red, green, blue.
    pub ungraded: [Value; 3],
    /// The three values scaled by 14 on the way to the LUT's coordinates.
    pub grade_log: [Value; 3],
    /// The coordinate's scale and offset.
    pub lut_scale: Value,
    pub lut_offset: Value,
    /// The composite's own read of its HDR flag (`s_buffer_load_dword`, byte 12 of the
    /// constants at table +0x500): block and place.
    pub hdr_flag: Option<Place>,
}

fn operands(contents: &str) -> Vec<&str> {
    contents.split_once(' ').map_or_else(Vec::new, |(_, o)| {
        o.split(", ")
            .map(|item| item.split(' ').next().unwrap_or(""))
            .collect()
    })
}

fn vreg(contents: &str) -> Option<u8> {
    contents
        .strip_prefix('v')
        .and_then(|value| value.parse().ok())
}

/// The value `inst` reads from VGPR `r`.
fn read(instruction: &Inst, number: u8) -> Option<Value> {
    instruction.read(Reg::V(number))
}

/// The join's site in `p`, read from its code, or why it is not found.
///
/// The shape, as in 7c649c422f6208e4: three `v_add_f32 d, lit(0x3b4b7e21), s` (the ungraded
/// picture plus a constant: red, blue, green in that order); three
/// `v_mul_legacy_f32 d, lit(0x41600000), s` (times 14); then in the same block the 3-D
/// `image_sample_lz` whose first coordinate was last written by `v_fma_f32 c, scale, t, offset`.
fn find(code: &Code) -> Result<(Site, [Place; 3]), &'static str> {
    let p = code.p;
    let mut located = None;
    let mut scaled = Vec::with_capacity(3);
    for (index, texts) in code.text.iter().enumerate() {
        scaled.clear();
        for (this_index, this_text) in texts.iter().enumerate() {
            let instruction = &p.blocks[index].insts[this_index];
            if instruction.name() == "v_mul_legacy_f32" {
                let a = operands(this_text);
                if a.len() == 3 && a[1] == "lit(0x41600000)" {
                    let ok_or_result =
                        vreg(a[0]).ok_or("grading scale destination is not a register")?;
                    scaled.push(
                        instruction
                            .write(Reg::V(ok_or_result))
                            .ok_or("grading scale is not written")?,
                    );
                }
            }
            if let Fields::Image { dim: dimension, .. } = instruction.fields {
                if instruction.name() == "image_sample_lz" && dimension == 2 && scaled.len() == 3 {
                    if located.is_some() {
                        return Err("expected one grading LUT sample");
                    }
                    located = Some((index, this_index, [scaled[0], scaled[1], scaled[2]]));
                }
                scaled.clear();
            }
        }
    }
    let (sb, si, scaled) = located.ok_or("the HDR join: no sample of the grading LUT's shape")?;
    let sample = &p.blocks[sb].insts[si];
    let stext = sample.machine.text(p.wave64);
    // (`image_sample_lz v[14:16], v[10:12], ...`: the coordinates' first register)
    let coordinate = operands(&stext)
        .get(1)
        .and_then(|value| value.strip_prefix("v["))
        .and_then(|value| value.split(':').next())
        .and_then(|value| value.parse::<u8>().ok())
        .ok_or("the HDR join: the LUT's coordinates")?;
    let fma = p.blocks[sb].insts[..si]
        .iter()
        .rev()
        .find(|instruction| instruction.write(Reg::V(coordinate)).is_some())
        .ok_or("the HDR join: the LUT's first coordinate is not made in the sample's block")?;
    let ftext = fma.machine.text(p.wave64);
    let fa = operands(&ftext);
    if !(ftext.starts_with("v_fma_f32 ") && fa.len() == 4) {
        return Err("the HDR join: the LUT's first coordinate is not a multiply-add");
    }
    let lut_scale = vreg(fa[1])
        .and_then(|r| read(fma, r))
        .ok_or("the HDR join: the coordinate's scale")?;
    let lut_offset = vreg(fa[3])
        .and_then(|r| read(fma, r))
        .ok_or("the HDR join: the coordinate's offset")?;
    // The ungraded picture: the adds of 0.003105..., as they come: red, blue, green.
    let mut adds = Vec::with_capacity(3);
    let mut dominators = vec![sb];
    while let Some(&latest) = dominators.last() {
        let parent = code.idoms[latest];
        if parent == latest || parent == usize::MAX {
            break;
        }
        dominators.push(parent);
    }
    for dominator in dominators.into_iter().rev() {
        let finish = if dominator == sb {
            si
        } else {
            code.text[dominator].len()
        };
        for (index, t) in code.text[dominator][..finish].iter().enumerate() {
            let a = operands(t);
            if t.starts_with("v_add_f32 ") && a.len() == 3 && a[1] == "lit(0x3b4b7e21)" {
                let instruction = &p.blocks[dominator].insts[index];
                adds.push((
                    (dominator, index),
                    vreg(a[2])
                        .and_then(|r| read(instruction, r))
                        .ok_or("ungraded input is not a register")?,
                ));
            }
        }
    }
    let [(r, red), (b, blue), (g, green)] = adds[..] else {
        return Err("expected three dominating ungraded inputs");
    };
    Ok((
        Site {
            sample: (sb, si),
            ungraded: [red, green, blue],
            grade_log: scaled,
            lut_scale,
            lut_offset,
            hdr_flag: None,
        },
        [r, g, b],
    ))
}

/// What a joined program's cache key takes: the function's text.
pub(super) fn digest() -> &'static [u8; 32] {
    static DIGEST: OnceLock<[u8; 32]> = OnceLock::new();
    DIGEST.get_or_init(|| *blake3::hash(HDR.as_bytes()).as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn corpus_joins_reach_the_expected_sites() {
        let Some(corpus) = std::env::var_os("VELO_HDR_TEST_CORPUS").map(std::path::PathBuf::from)
        else {
            return;
        };
        let vignette_only = std::env::var("VELO_HDR_TEST_MODE").as_deref() == Ok("vignette");
        set(!vignette_only, vignette_only);
        let mut failures = Vec::new();
        for &digest in PROGRAMS.iter().chain(BLITS) {
            let file_path = corpus.join(format!("{digest:016x}.dxbc"));
            if !file_path.is_file() && BLITS.contains(&digest) {
                eprintln!("missing blit fixture {digest:016x}");
                continue;
            }
            let input = std::fs::read(file_path).unwrap();
            let container = crate::Container::parse(&input).unwrap();
            let program = super::super::translated_program(&container).unwrap();
            let build_result = crate::spill::build(&program).unwrap();
            let sites = sites(&build_result, digest);
            eprintln!(
                "{digest:016x} lut={:?} masks={:?} bloom={:?} blit={:?}",
                sites.lut.map(|this_lut| this_lut.sample),
                sites.masks,
                sites.bloom,
                sites.blit.map(|this_blit| this_blit.shoulder)
            );
            if PROGRAMS.contains(&digest)
                && ((!vignette_only && sites.lut.is_none())
                    || sites.masks.iter().any(Option::is_none)
                    || (finite_composite(digest) && sites.bloom.is_none()))
            {
                failures.push(digest);
            }
            let translated = super::super::translate(&input).unwrap();
            if let Some(folder) =
                std::env::var_os("VELO_HDR_TEST_OUTPUT").map(std::path::PathBuf::from)
            {
                std::fs::write(folder.join(format!("{digest:016x}.dxil")), &translated.dxil)
                    .unwrap();
            }
        }
        assert!(
            failures.is_empty(),
            "missing composite sites: {failures:016x?}"
        );
    }

    #[test]
    fn mode_tags_are_distinct() {
        let header = Settings {
            join: true,
            vignette_off: false,
        };
        let override_only = Settings {
            join: false,
            vignette_off: true,
        };
        for &digest in PROGRAMS {
            assert_eq!(tag(digest, header), Some(41));
            assert_eq!(tag(digest, override_only), Some(43));
            assert_eq!(tag(digest, Settings::default()), None);
        }
        for &digest in BLITS {
            assert_eq!(tag(digest, header), Some(42));
            assert_eq!(tag(digest, override_only), None);
            assert_eq!(tag(digest, Settings::default()), None);
        }
    }
}
