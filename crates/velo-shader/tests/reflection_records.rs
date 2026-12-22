use std::collections::HashMap;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process;
use std::process::Command;
use std::thread::Builder;
use velo_shader::Container;
use velo_shader::FourCC;
use velo_shader::gfx10;

use velo_shader::emit;

const PITCH: u32 = 3840;
const HEIGHT: u32 = 2160;
const FIRST_OVERLAPPING_ROW: u32 = 1456;
const S_ENDPGM: u32 = 0xBF81_0000;

struct VBufferProgram {
    hash: &'static str,
    len: usize,
    fnv: &'static str,
    from: usize,
    fmac: u32,
    title: [u32; 3],
    index: u16,
    pitch: u16,
    row: u16,
    scaled: u16,
    base: u16,
}

const WRITER_V0: [u32; 3] = [0x0E00_0EFF, 0x4040_0000, 0x7E00_0F00];
const WRITER_V6: [u32; 3] = [0x0E0C_0EFF, 0x4040_0000, 0x7E0C_0F06];

const PROGRAMS: [VBufferProgram; 7] = [
    VBufferProgram {
        hash: "08e50a381bf0a55d",
        len: 34048,
        fnv: "0x1e7759296a0c3ea4",
        from: 0x6bc8,
        fmac: 0x560E_1500,
        title: WRITER_V0,
        index: 7,
        pitch: 0,
        row: 10,
        scaled: 0,
        base: 0,
    },
    VBufferProgram {
        hash: "0fa0a1fcb90a8d21",
        len: 34240,
        fnv: "0xb45b79d06f097bca",
        from: 0x6ca8,
        fmac: 0x560E_1106,
        title: WRITER_V6,
        index: 7,
        pitch: 6,
        row: 8,
        scaled: 6,
        base: 6,
    },
    VBufferProgram {
        hash: "381ef16494cc782d",
        len: 65472,
        fnv: "0xb1ff1c277dc854c6",
        from: 0xd468,
        fmac: 0x560E_1106,
        title: WRITER_V6,
        index: 7,
        pitch: 6,
        row: 8,
        scaled: 6,
        base: 6,
    },
    VBufferProgram {
        hash: "41d9434155880e8a",
        len: 30464,
        fnv: "0xc46ae4d2728f03c6",
        from: 0x5de0,
        fmac: 0x560E_1500,
        title: WRITER_V0,
        index: 7,
        pitch: 0,
        row: 10,
        scaled: 0,
        base: 0,
    },
    VBufferProgram {
        hash: "6d7fe7745ab9c6d8",
        len: 57152,
        fnv: "0x819b5549368af520",
        from: 0xb3f8,
        fmac: 0x560E_1500,
        title: WRITER_V0,
        index: 7,
        pitch: 0,
        row: 10,
        scaled: 0,
        base: 0,
    },
    VBufferProgram {
        hash: "8e5d070d8d4793ea",
        len: 65216,
        fnv: "0x4c0445eed7734714",
        from: 0xd370,
        fmac: 0x560E_1500,
        title: WRITER_V0,
        index: 7,
        pitch: 0,
        row: 10,
        scaled: 0,
        base: 0,
    },
    VBufferProgram {
        hash: "130d3d04172e5456",
        len: 14976,
        fnv: "0xaaea44c8ba0b0c9e",
        from: 0x4ac,
        fmac: 0x561E_2111,
        title: [0x0E1E_1EFF, 0x4040_0000, 0x7E22_0F0F],
        index: 15,
        pitch: 17,
        row: 16,
        scaled: 15,
        base: 17,
    },
];

struct Rule {
    len: usize,
    from: usize,
    to: usize,
    every_host: bool,
    words: Vec<u32>,
}

fn hex(field: &str) -> usize {
    usize::from_str_radix(&field.trim().trim_start_matches("0x").replace('_', ""), 16).unwrap()
}

fn field<'a>(rule: &'a str, name: &str) -> &'a str {
    rule.split(&format!("{name}: "))
        .nth(1)
        .unwrap()
        .split(',')
        .next()
        .unwrap()
        .trim()
}

fn rules_of(fnv: &str) -> Vec<Rule> {
    let file_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/emit/by_hash/code.rs");
    let contents = fs::read_to_string(file_path).unwrap();
    contents
        .split("Code {")
        .skip(1)
        .filter(|rule| rule.contains(&format!("fnv: {fnv},")))
        .map(|rule| {
            let list = rule
                .split("words: &[")
                .nth(1)
                .unwrap()
                .split(']')
                .next()
                .unwrap();
            Rule {
                len: field(rule, "len").parse().unwrap(),
                from: hex(field(rule, "from")),
                to: hex(field(rule, "to")),
                every_host: field(rule, "every_host") == "true",
                words: list
                    .split(',')
                    .map(str::trim)
                    .filter(|item| !item.is_empty())
                    .map(|item| hex(item) as u32)
                    .collect(),
            }
        })
        .collect()
}

fn the_rule(v_buffer_program: &VBufferProgram) -> Rule {
    let mut rules = rules_of(v_buffer_program.fnv);
    assert_eq!(
        rules.len(),
        1,
        "{}: one rule replaces its stride",
        v_buffer_program.hash
    );
    rules.pop().unwrap()
}

fn texts(data_words: &[u32]) -> Vec<String> {
    let mut raw_bytes: Vec<u8> = data_words
        .iter()
        .flat_map(|data_word| data_word.to_le_bytes())
        .collect();
    raw_bytes.extend(S_ENDPGM.to_le_bytes());
    let instructions = gfx10::decode(&raw_bytes).unwrap();
    instructions[..instructions.len() - 1]
        .iter()
        .map(|instruction| instruction.text(false))
        .collect()
}

#[derive(Clone, Copy)]
enum Operand {
    Reg(usize),
    Const(u32),
}

#[derive(Clone, Copy)]
enum Op {
    Fmac(usize, Operand, Operand),
    MulLegacy(usize, Operand, Operand),
    CvtU32F32(usize, Operand),
    LshlAdd(usize, Operand, Operand, Operand),
}

fn operand(contents: &str) -> Operand {
    if let Some(register) = contents.strip_prefix('v') {
        return Operand::Reg(register.parse().unwrap());
    }
    if let Some(lit) = contents
        .strip_prefix("lit(")
        .and_then(|value| value.strip_suffix(')'))
    {
        return Operand::Const(hex(lit) as u32);
    }
    Operand::Const(contents.parse().unwrap())
}

fn program(data_words: &[u32]) -> Vec<Op> {
    texts(data_words)
        .iter()
        .map(|contents| {
            let (name, remainder) = contents.split_once(' ').unwrap();
            let arguments: Vec<Operand> = remainder.split(", ").map(operand).collect();
            let Operand::Reg(target) = arguments[0] else {
                panic!("{contents}")
            };
            match name {
                "v_fmac_f32" => Op::Fmac(target, arguments[1], arguments[2]),
                "v_mul_legacy_f32" => Op::MulLegacy(target, arguments[1], arguments[2]),
                "v_cvt_u32_f32" => Op::CvtU32F32(target, arguments[1]),
                "v_lshl_add_u32" => Op::LshlAdd(target, arguments[1], arguments[2], arguments[3]),
                _ => panic!("{contents}"),
            }
        })
        .collect()
}

fn run(operations: &[Op], registers: &mut [u32; 256]) {
    let get = |registers: &[u32; 256], operand: Operand| match operand {
        Operand::Reg(register) => registers[register],
        Operand::Const(c) => c,
    };
    let this_from_bits = f32::from_bits;
    for &operation in operations {
        match operation {
            Op::Fmac(d, left, right) => {
                registers[d] = this_from_bits(get(registers, left))
                    .mul_add(
                        this_from_bits(get(registers, right)),
                        this_from_bits(registers[d]),
                    )
                    .to_bits()
            }
            Op::MulLegacy(d, left, right) => {
                let (left, right) = (
                    this_from_bits(get(registers, left)),
                    this_from_bits(get(registers, right)),
                );
                registers[d] = if left == 0.0 || right == 0.0 {
                    0
                } else {
                    (left * right).to_bits()
                };
            }
            Op::CvtU32F32(d, first) => registers[d] = this_from_bits(get(registers, first)) as u32,
            Op::LshlAdd(d, left, right, c) => {
                registers[d] =
                    (get(registers, left) << get(registers, right)).wrapping_add(get(registers, c))
            }
        }
    }
}

fn first_word(v_buffer_program: &VBufferProgram, operations: &[Op], x: u32, y: u32) -> u32 {
    let mut registers = [0u32; 256];
    registers[usize::from(v_buffer_program.index)] = (x as f32).to_bits();
    registers[usize::from(v_buffer_program.row)] = (y as f32).to_bits();
    registers[usize::from(v_buffer_program.pitch)] = (PITCH as f32).to_bits();
    run(operations, &mut registers);
    registers[usize::from(v_buffer_program.base)]
}

fn title_ops(v_buffer_program: &VBufferProgram) -> Vec<Op> {
    program(&[&[v_buffer_program.fmac][..], &v_buffer_program.title[..]].concat())
}

fn patched_ops(v_buffer_program: &VBufferProgram) -> Vec<Op> {
    program(
        &[
            &[v_buffer_program.fmac][..],
            &the_rule(v_buffer_program).words[..],
        ]
        .concat(),
    )
}

#[test]
fn every_v_buffer_program_replaces_its_float_stride_with_integer_words() {
    for program in &PROGRAMS {
        let rule = the_rule(program);
        assert_eq!(
            (rule.len, rule.from, rule.to, rule.every_host),
            (program.len, program.from, program.from + 12, true),
            "{}",
            program.hash
        );
        assert_eq!(
            texts(&[program.fmac]),
            [format!(
                "v_fmac_f32 v{}, v{}, v{}",
                program.index, program.pitch, program.row
            )],
            "{}",
            program.hash
        );
        assert_eq!(
            texts(&program.title),
            [
                format!(
                    "v_mul_legacy_f32 v{}, lit(0x40400000), v{}",
                    program.scaled, program.index
                ),
                format!("v_cvt_u32_f32 v{}, v{}", program.base, program.scaled),
            ],
            "{}",
            program.hash
        );
        assert_eq!(
            texts(&rule.words),
            [
                format!("v_cvt_u32_f32 v{}, v{}", program.base, program.index),
                format!("v_lshl_add_u32 v{0}, v{0}, 1, v{0}", program.base),
            ],
            "{}",
            program.hash
        );
    }
}

#[test]
fn the_title_stride_overlaps_records_from_row_1456_at_4k() {
    for program in &PROGRAMS {
        let operations = title_ops(program);
        let left = first_word(program, &operations, 1366, FIRST_OVERLAPPING_ROW);
        let right = first_word(program, &operations, 1367, FIRST_OVERLAPPING_ROW);
        assert_eq!((left + 2, right), (right, 16_777_220), "{}", program.hash);
    }
}

#[test]
fn the_patched_stride_gives_every_4k_texel_its_own_three_words() {
    for program in &PROGRAMS {
        let operations = patched_ops(program);
        let mut following = 3 * FIRST_OVERLAPPING_ROW * PITCH;
        for index in FIRST_OVERLAPPING_ROW..HEIGHT {
            for this_index in 0..PITCH {
                let first = first_word(program, &operations, this_index, index);
                assert_eq!(
                    first,
                    3 * (index * PITCH + this_index),
                    "{} texel ({this_index}, {index})",
                    program.hash
                );
                assert_eq!(
                    first, following,
                    "{} texel ({this_index}, {index}) follows its neighbour",
                    program.hash
                );
                following += 3;
            }
        }
        assert_eq!(following, 3 * PITCH * HEIGHT, "{}", program.hash);
        for (x, y) in [(0, 0), (1, 0), (PITCH - 1, 0), (0, 1)] {
            assert_eq!(
                first_word(program, &operations, x, y),
                3 * (y * PITCH + x),
                "{} texel ({x}, {y})",
                program.hash
            );
        }
    }
}

fn corpus() -> PathBuf {
    PathBuf::from(env::var_os("VELO_TEST_LDS_RACE_DIR").expect("VELO_TEST_LDS_RACE_DIR"))
}

fn fnv(code: &[u8]) -> String {
    let fold_result = code.iter().fold(0xcbf2_9ce4_8422_2325u64, |h, &b| {
        (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3)
    });
    format!("{fold_result:#018x}")
}

fn title_code(digest: &str) -> Vec<u8> {
    let raw_bytes = fs::read(corpus().join(format!("{digest}.dxbc"))).expect("read container");
    let container = Container::parse(&raw_bytes).unwrap();
    let programs =
        velo_shader::native_programs(container.part(FourCC::DXIL).unwrap().data).unwrap();
    assert_eq!(programs.len(), 1, "{digest}");
    programs[0].code.clone()
}

fn translated(digest: &str) -> Vec<u8> {
    let raw_bytes = fs::read(corpus().join(format!("{digest}.dxbc"))).expect("read container");
    Builder::new()
        .stack_size(256 << 20)
        .spawn(move || {
            emit::set_host_max_wave(32);
            emit::set_host_native_16bit(true);
            emit::sites::set_host_rt(true, false, false);
            emit::set_host_nvidia(true);
            emit::set_host_blackwell(true);
            emit::set_host_nvidia_windows(true);
            emit::set_host_amd(false);
            emit::set_view_heap_limit(999_999);
            emit::set_view_title_limit(1_000_000 - (2 + (1 << 17) + (1 << 18)));
            emit::translate(&raw_bytes).expect("translate").dxil
        })
        .expect("spawn")
        .join()
        .expect("join")
}

fn tool(name: &str, digest: &str, dxil: &[u8]) -> String {
    let file_path = env::temp_dir().join(format!(
        "velo-reflection-records-{digest}-{}.dxil",
        process::id()
    ));
    fs::write(&file_path, dxil).expect("write emitted DXIL");
    let arguments: &[&str] = if name == "dxc" { &["-dumpbin"] } else { &[] };
    let result = Command::new(name).args(arguments).arg(&file_path).output();
    fs::remove_file(&file_path).expect("remove emitted DXIL");
    let output = result.unwrap_or_else(|error| panic!("run {name} from PATH: {error}"));
    assert!(
        output.status.success(),
        "{name} {digest}: {}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).expect("utf-8 output")
}

fn definitions(contents: &str) -> HashMap<&str, &str> {
    contents
        .lines()
        .filter_map(|text_line| text_line.trim_start().split_once(" = "))
        .filter(|(name, _)| name.starts_with('%'))
        .map(|(name, remainder)| {
            (
                name,
                remainder
                    .split(" ; ")
                    .next()
                    .unwrap_or(remainder)
                    .trim_end(),
            )
        })
        .collect()
}

fn texel_index(definitions: &HashMap<&str, &str>, name: &str) -> bool {
    definitions.get(name).is_some_and(|definition| {
        definition.starts_with("call float @dx.op.tertiary.f32(i32 46, float")
    })
}

fn float_strides(definitions: &HashMap<&str, &str>) -> usize {
    definitions
        .values()
        .filter_map(|definition| definition.strip_prefix("fmul fast float 3.000000e+00, "))
        .filter(|scaled| texel_index(definitions, scaled))
        .count()
}

fn integer_strides(definitions: &HashMap<&str, &str>) -> usize {
    definitions
        .iter()
        .filter_map(|(name, remainder)| {
            Some((
                *name,
                remainder
                    .strip_prefix("fptoui float ")?
                    .strip_suffix(" to i32")?,
            ))
        })
        .filter(|(_, index)| texel_index(definitions, index))
        .filter(|(index, _)| {
            definitions.iter().any(|(doubled, remainder)| {
                *remainder == format!("shl i32 {index}, 1")
                    && definitions
                        .values()
                        .any(|running_sum| *running_sum == format!("add i32 {doubled}, {index}"))
            })
        })
        .count()
}

#[test]
#[ignore = "needs VELO_TEST_LDS_RACE_DIR with the title containers and dxc/dxv on PATH"]
fn the_title_programs_carry_the_replaced_words_and_translate_to_an_integer_stride() {
    for program in &PROGRAMS {
        let code = title_code(program.hash);
        assert_eq!(
            (code.len(), fnv(&code)),
            (program.len, program.fnv.to_string()),
            "{}",
            program.hash
        );
        let data_word =
            |location: usize| u32::from_le_bytes(code[location..location + 4].try_into().unwrap());
        assert_eq!(
            data_word(program.from - 4),
            program.fmac,
            "{}",
            program.hash
        );
        assert_eq!(
            [
                data_word(program.from),
                data_word(program.from + 4),
                data_word(program.from + 8)
            ],
            program.title,
            "{}",
            program.hash
        );
        let dxil = translated(program.hash);
        tool("dxv", program.hash, &dxil);
        let definitions_text = tool("dxc", program.hash, &dxil);
        let defs = definitions(&definitions_text);
        assert_eq!(
            float_strides(&defs),
            0,
            "{}: the texel index is not tripled in floats",
            program.hash
        );
        assert!(
            integer_strides(&defs) >= 1,
            "{}: the texel index is tripled in integers",
            program.hash
        );
    }
}
