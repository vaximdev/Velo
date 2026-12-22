//! Survey shader containers: bitcode, console additions and native code.

use crate::default_paths;
use std::borrow::Cow;
use std::cmp::Reverse;
use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use velo_shader::emit;

use anyhow::Result;
use velo_game::sgd5;
use velo_shader::gfx10::{self, Instruction};
use velo_shader::{Container, DxilProgram, FourCC, HwStage, ShaderError, native_programs};

/// Files above this size are skipped (read whole into memory for now).
pub(crate) const MAX_FILE: u64 = 2 << 30;

/// A shader container in a file: as is, or packed in an SGD5 record.
pub(crate) enum Source<'a> {
    Raw { offset: usize, data: &'a [u8] },
    Packed(sgd5::Record<'a>),
}

impl Source<'_> {
    /// The container bytes; `None` if a packed record is corrupt.
    pub(crate) fn bytes(&self) -> Option<Cow<'_, [u8]>> {
        match self {
            Source::Raw { data: payload, .. } => Some(Cow::Borrowed(payload)),
            Source::Packed(packed) => packed.unpack().map(Cow::Owned),
        }
    }

    pub(crate) fn label(&self) -> String {
        match self {
            Source::Raw {
                offset: displacement,
                ..
            } => format!("@{displacement:#x}"),
            Source::Packed(packed) => {
                format!("@{:#x} {}", packed.offset, packed.name.unwrap_or("?"))
            }
        }
    }
}

/// The packed records of SGD5 data, and every container stored as is (the
/// executable keeps some records uncompressed), found by its magic.
pub(crate) fn sources(raw_bytes: &[u8]) -> Vec<Source<'_>> {
    let mut output: Vec<Source<'_>> = Vec::new();
    if sgd5::is_sgd5(raw_bytes) {
        output.extend(sgd5::records(raw_bytes).map(Source::Packed));
    }
    // Exactly the bytes the parser checked: what follows a container is not
    // part of it (nor of its hash).
    let raw_value = memchr::memmem::find_iter(raw_bytes, b"DXBC").filter_map(|displacement| {
        let size = Container::parse(&raw_bytes[displacement..]).ok()?.size;
        Some(Source::Raw {
            offset: displacement,
            data: &raw_bytes[displacement..displacement + size],
        })
    });
    output.extend(raw_value);
    output
}

#[derive(Default)]
struct Totals {
    containers: usize,
    with_dxil_part: usize,
    with_bitcode: usize,
    standard_layout: usize,
    xdat: usize,
    xbop: usize,
    kinds: BTreeMap<String, usize>,
    with_native: usize,
    native_stages: BTreeMap<HwStage, usize>,
    native_errors: BTreeMap<String, usize>,
    decoded: usize,
    instructions: usize,
    unnamed: BTreeMap<String, usize>,
    decode_errors: BTreeMap<&'static str, usize>,
    files_with_shaders: usize,
}

pub fn run(paths: Vec<PathBuf>, verbose: bool, disasm: bool) -> Result<()> {
    let paths = default_paths(paths)?;
    let mut totals = Totals::default();
    for root in &paths {
        for entry in walkdir::WalkDir::new(root)
            .into_iter()
            .filter_map(Result::ok)
        {
            if !entry.file_type().is_file() {
                continue;
            }
            let file_path = entry.path();
            if entry.metadata().map(|item| item.len()).unwrap_or(0) > MAX_FILE {
                eprintln!("skipping large file {}", file_path.display());
                continue;
            }
            let Ok(payload) = fs::read(file_path) else {
                continue;
            };
            let mut found_here = 0;
            for source in sources(&payload) {
                let Some(raw_bytes) = source.bytes() else {
                    eprintln!("corrupt record {}{}", file_path.display(), source.label());
                    continue;
                };
                let Ok(container) = Container::parse(&raw_bytes) else {
                    continue;
                };
                found_here += 1;
                totals.containers += 1;
                let dxil = container.part(FourCC::DXIL);
                totals.with_dxil_part += usize::from(dxil.is_some());
                let program = dxil.and_then(|this_dxil| DxilProgram::parse(this_dxil.data).ok());
                let mut listing = Vec::new();
                // Independent of the bitcode: titles may strip it.
                let native = match dxil.map(|this_dxil| native_programs(this_dxil.data)) {
                    Some(Ok(programs)) if !programs.is_empty() => {
                        totals.with_native += 1;
                        let mut list = Vec::new();
                        for this_program in &programs {
                            *totals.native_stages.entry(this_program.stage).or_default() += 1;
                            list.push(format!(
                                "{:?} {} B",
                                this_program.stage,
                                this_program.code.len()
                            ));
                            match gfx10::decode(&this_program.code) {
                                Ok(insts) => {
                                    totals.decoded += 1;
                                    totals.instructions += insts.len();
                                    for instruction in insts
                                        .iter()
                                        .filter(|instruction| instruction.name().is_none())
                                    {
                                        let lookup_key = format!(
                                            "{:?} {:#x}",
                                            instruction.encoding, instruction.opcode
                                        );
                                        *totals.unnamed.entry(lookup_key).or_default() += 1;
                                    }
                                    if disasm {
                                        // What a rule that replaces code is keyed by.
                                        listing.push(format!(
                                            "    code {} B, FNV-1a {:#018x}",
                                            this_program.code.len(),
                                            emit::code_key(&this_program.code)
                                        ));
                                        listing.extend(
                                            this_program
                                                .layout
                                                .iter()
                                                .map(|this_layout| format!("    {this_layout:?}")),
                                        );
                                        listing.extend(
                                            this_program
                                                .used
                                                .iter()
                                                .map(|this_used| format!("    {this_used:?}")),
                                        );
                                        listing.extend(insts.iter().map(|instruction| {
                                            format_instruction(instruction, this_program.wave64)
                                        }));
                                    }
                                }
                                Err(error) => {
                                    let reason = match error {
                                        ShaderError::Isa { reason, .. } => reason,
                                        _ => "other",
                                    };
                                    *totals.decode_errors.entry(reason).or_default() += 1;
                                    list.push(format!("({error})"));
                                }
                            }
                        }
                        format!(", native {}", list.join(" "))
                    }
                    Some(Err(error)) => {
                        *totals.native_errors.entry(error.to_string()).or_default() += 1;
                        format!(", native: {error}")
                    }
                    _ => String::new(),
                };
                let text_line = match &program {
                    Some(this_program) => {
                        totals.with_bitcode += 1;
                        let x = this_program.xbox_extras();
                        totals.standard_layout += usize::from(this_program.is_standard_layout());
                        totals.xdat += usize::from(x.xdat);
                        totals.xbop += usize::from(x.xbop);
                        *totals
                            .kinds
                            .entry(format!("{:?}", this_program.kind))
                            .or_default() += 1;
                        format!(
                            "{:?} sm{}.{} bitcode {} B, xdat {}, xbop {}",
                            this_program.kind,
                            this_program.shader_model.0,
                            this_program.shader_model.1,
                            this_program.bitcode.len(),
                            x.xdat,
                            x.xbop
                        )
                    }
                    None => "no parsable DXIL program".to_owned(),
                } + &native;
                if verbose {
                    println!("{}{}: {text_line}", file_path.display(), source.label());
                    for item in &listing {
                        println!("{item}");
                    }
                }
            }
            totals.files_with_shaders += usize::from(found_here > 0);
        }
    }
    println!(
        "containers found       {} (in {} files)",
        totals.containers, totals.files_with_shaders
    );
    println!("  with DXIL part       {}", totals.with_dxil_part);
    println!("  with LLVM bitcode    {}", totals.with_bitcode);
    println!("  PC-standard layout   {}", totals.standard_layout);
    println!("  XDAT prefix          {}", totals.xdat);
    println!("  xbop trailer         {}", totals.xbop);
    for (k, n) in &totals.kinds {
        println!("  {k:<20} {n}");
    }
    println!("  with native code     {}", totals.with_native);
    for (stage, n) in &totals.native_stages {
        println!("    {:<18} {n}", format!("{stage:?}"));
    }
    for (e, n) in &totals.native_errors {
        println!("  native unreadable    {n}: {e}");
    }
    if totals.with_native > 0 {
        println!(
            "  decoded programs     {} ({} instructions)",
            totals.decoded, totals.instructions
        );
        for (e, n) in &totals.decode_errors {
            println!("  decode failed        {n}: {e}");
        }
        let mut unnamed: Vec<_> = totals.unnamed.iter().collect();
        unnamed.sort_by_key(|&(_, item)| Reverse(*item));
        for (operation, n) in unnamed.iter().take(10) {
            println!("  opcode not in table  {operation} x{n}");
        }
    }
    if totals.containers == 0 {
        println!("(none found: shaders may sit in compressed or encrypted archives)");
    }
    Ok(())
}

fn format_instruction(instruction: &Instruction, wave64: bool) -> String {
    let data_words: Vec<_> = instruction
        .words
        .iter()
        .map(|data_word| format!("{data_word:08X}"))
        .collect();
    let contents = match instruction.name() {
        Some(_) => instruction.text(wave64),
        None => format!("<{:?} {:#x}>", instruction.encoding, instruction.opcode),
    };
    format!(
        "    {:06x}: {:<44} {contents}",
        instruction.offset,
        data_words.join(" ")
    )
}
