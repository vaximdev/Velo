//! Static data of the title's moved out of its image, with room behind it.
//!
//! A table the title's code indexes has the size its build gave it, and its
//! neighbours in `.data` begin where it ends. To give it more elements it
//! is moved: a block of ours near the image takes its bytes, zeroes follow
//! them, and every instruction that addresses the table is aimed at the
//! block. The elements the title knows keep their places relative to each
//! other, so code that names one of them by its own address (an unrolled
//! loop over all of them) is as right as it was.
//!
//! What addresses a table is found in the code itself, not listed by the
//! caller: x86-64 code reaches static data through a RIP-relative operand,
//! so every 32-bit field of the code that, read as such a displacement,
//! lands in a moved range is a candidate, and the instruction around it
//! (decoded from the start of its function, which the image's function
//! table gives) says whether it is one. The caller says how many
//! references each range has in the build it was written for; with another
//! count nothing is moved. The same holds if anything else could reach a
//! range: an absolute pointer the image's relocations name, or an operand
//! that carries the range's offset from the image base as a displacement.
//!
//! What this cannot see is a range reached from an address outside it (a
//! member of a larger object, addressed from the object's start), and
//! pointers the title computes at run time and keeps: the caller answers
//! for those ([`Moved::extra`] takes the first kind, site by site).

use std::ops::Range;
use std::slice;

use iced_x86::{Decoder, DecoderOptions, Instruction, OpKind, Register};
#[cfg(windows)]
use windows_sys::Win32::System::Diagnostics::Debug::FlushInstructionCache;
#[cfg(windows)]
use windows_sys::Win32::System::Memory::{PAGE_EXECUTE_READWRITE, VirtualProtect};
#[cfg(windows)]
use windows_sys::Win32::System::Threading::GetCurrentProcess;

/// A range of the image's data to move.
#[derive(Debug, Clone, Copy)]
pub struct Moved {
    /// Where it is in the image, and its length there.
    pub rva: u32,
    pub len: u32,
    /// The bytes it gets in the block of ours, `len` or more: the rest is
    /// zeroes behind it.
    pub room: u32,
    /// How many instructions of the build address it.
    pub sites: u32,
    /// Instructions that reach it from an address outside it: the offset in
    /// the image of each one's RIP-relative operand's instruction. Each
    /// must use the address it forms for this range and nothing else.
    pub extra: &'static [u32],
    /// Displacements that reach it from a register holding an address
    /// outside it (`[object + index * n + disp]`, the object staying where
    /// it is): the offset in the image of each 32-bit field, and its value.
    pub fields: &'static [(u32, i32)],
}

#[derive(Debug, thiserror::Error)]
pub enum MoveError {
    #[error("the image's headers cannot be read")]
    Headers,
    #[error("range {0} (title+{1:#x}) has {2} references in this image, not {3}")]
    Sites(usize, u32, u32, u32),
    #[error("an absolute pointer at title+{0:#x} points into range {1}")]
    Pointer(u32, usize),
    #[error("the operand at title+{0:#x} may address range {1} from the image base")]
    ImageRelative(u32, usize),
    #[error("the instruction at title+{0:#x} named for range {1} has no RIP-relative operand")]
    Extra(u32, usize),
    #[error("no room near the image for {0:#x} bytes")]
    NoRoom(usize),
    #[error("the block of ours is out of reach of the reference at title+{0:#x}")]
    Reach(u32),
    #[error("the code at title+{0:#x} cannot be made writable")]
    Protect(u32),
}

/// What the image's headers say that the search needs.
struct Layout {
    /// Executable sections, as offsets in the image.
    code: Vec<Range<u32>>,
    /// The function table: (begin, end), sorted.
    functions: Vec<(u32, u32)>,
    /// Offsets in the image of its absolute 64-bit pointers.
    pointers: Vec<u32>,
}

/// # Safety
/// `base` is a mapped PE32+ image.
unsafe fn layout(base: usize) -> Option<Layout> {
    // SAFETY: the headers of a mapped image, each read inside its first
    // page or where the headers say a directory lies.
    unsafe {
        let u16_at = |location: usize| ((base + location) as *const u16).read_unaligned();
        let u32_at = |location: usize| ((base + location) as *const u32).read_unaligned();
        if u16_at(0) != 0x5A4D {
            return None;
        }
        let pe = u32_at(0x3C) as usize;
        if u32_at(pe) != 0x4550 || u16_at(pe + 24) != 0x20B {
            return None;
        }
        let sections = u16_at(pe + 6) as usize;
        let optional = pe + 24;
        let first = optional + u16_at(pe + 20) as usize;
        let directory = |number: usize| {
            (
                u32_at(optional + 112 + 8 * number),
                u32_at(optional + 112 + 8 * number + 4),
            )
        };
        let mut code = Vec::new();
        for index in 0..sections {
            let location = first + 40 * index;
            if u32_at(location + 36) & 0x2000_0000 != 0 {
                code.push(u32_at(location + 12)..u32_at(location + 12) + u32_at(location + 8));
            }
        }
        let (table, size) = directory(3);
        let mut functions: Vec<(u32, u32)> = (0..size as usize / 12)
            .map(|index| {
                (
                    u32_at(table as usize + 12 * index),
                    u32_at(table as usize + 12 * index + 4),
                )
            })
            .filter(|&(item, this_item)| item < this_item)
            .collect();
        functions.sort_unstable();
        let (relocations, size) = directory(5);
        let mut pointers = Vec::new();
        let mut location = relocations as usize;
        let finish = location + size as usize;
        while location + 8 <= finish {
            let (page, block) = (u32_at(location), u32_at(location + 4) as usize);
            if block < 8 {
                break;
            }
            for index in (location + 8..location + block).step_by(2) {
                let record = u16_at(index);
                // IMAGE_REL_BASED_DIR64
                if record >> 12 == 10 {
                    pointers.push(page + (record & 0xFFF) as u32);
                }
            }
            location += block;
        }
        Some(Layout {
            code,
            functions,
            pointers,
        })
    }
}

/// The range of `ranges` (sorted by offset) that holds `rva`.
fn holder(spans: &[(u32, u32, usize)], image_offset: u32) -> Option<usize> {
    let partition_point_result = spans.partition_point(|&(begin, ..)| begin <= image_offset);
    let (begin, length, index) = *spans.get(partition_point_result.checked_sub(1)?)?;
    (image_offset - begin < length).then_some(index)
}

/// A reference found in the code: the displacement field (its offset in
/// the image), and the range it lands in.
#[derive(Debug, Clone, Copy)]
pub struct Site {
    pub field: u32,
    pub range: usize,
}

/// Decodes `[begin, end)` of the image and calls `each` with every
/// instruction. Padding between functions is skipped, and after bytes that
/// are no instruction the decoding goes on one byte further (code outside
/// the function table lies between its functions with nothing to say where
/// it starts).
///
/// # Safety
/// The range is mapped code of the image at `base`.
unsafe fn decode(
    base: usize,
    begin: u32,
    finish: u32,
    mut each: impl FnMut(&Instruction, &Decoder<'_>),
) {
    // SAFETY: by contract.
    let raw_bytes = unsafe {
        slice::from_raw_parts(
            (base + begin as usize) as *const u8,
            (finish - begin) as usize,
        )
    };
    let mut location = 0;
    let mut instruction = Instruction::default();
    while location < raw_bytes.len() {
        if raw_bytes[location] == 0xCC {
            location += 1;
            continue;
        }
        let mut decoder = Decoder::with_ip(
            64,
            &raw_bytes[location..],
            (base + begin as usize + location) as u64,
            DecoderOptions::NONE,
        );
        let mut good = 0;
        while decoder.can_decode() {
            decoder.decode_out(&mut instruction);
            if instruction.is_invalid() {
                break;
            }
            each(&instruction, &decoder);
            good = decoder.position();
        }
        location += good.max(1);
    }
}

/// Every reference of the image's code to the ranges of `moved`, checked
/// against the counts `moved` gives, with the lowest and highest offset the
/// ranges span and the image's executable sections.
///
/// # Safety
/// `base` is a PE32+ image laid out as mapped.
pub unsafe fn search(
    base: usize,
    moved: &[Moved],
) -> Result<(Vec<Site>, u32, u32, Vec<Range<u32>>), MoveError> {
    // SAFETY: a mapped image, by contract.
    let layout = unsafe { layout(base) }.ok_or(MoveError::Headers)?;
    let mut spans: Vec<(u32, u32, usize)> = moved
        .iter()
        .enumerate()
        .map(|(index, m)| (m.rva, m.len, index))
        .collect();
    spans.sort_unstable();
    let (lowest, highest) = match (spans.first(), spans.last()) {
        (Some(first), Some(latest)) => (first.0, latest.0 + latest.1),
        _ => return Ok((Vec::new(), 0, 0, layout.code)),
    };

    for &pointer in &layout.pointers {
        // SAFETY: a relocated pointer of the image.
        let unaligned = unsafe { ((base + pointer as usize) as *const u64).read_unaligned() };
        if let Some(span) = unaligned
            .checked_sub(base as u64)
            .and_then(|image_offset| holder(&spans, u32::try_from(image_offset).ok()?))
        {
            return Err(MoveError::Pointer(pointer, span));
        }
    }

    // Candidates: fields that as a RIP-relative displacement (with the
    // 0, 1, 2 or 4 bytes of an immediate behind them) or as an offset from
    // the image base land in a range.
    let mut candidates: Vec<u32> = Vec::new();
    for section in &layout.code {
        // SAFETY: a section of the mapped image.
        let code = unsafe {
            slice::from_raw_parts((base + section.start as usize) as *const u8, section.len())
        };
        for (index, pair) in code.windows(4).enumerate() {
            let value = u32::from_le_bytes([pair[0], pair[1], pair[2], pair[3]]);
            let following = section
                .start
                .wrapping_add(index as u32 + 4)
                .wrapping_add(value);
            // One compare for the common case: nowhere near.
            if following.wrapping_sub(lowest.wrapping_sub(4)) >= highest - lowest + 4
                && value.wrapping_sub(lowest) >= highest - lowest
            {
                continue;
            }
            if [0u32, 1, 2, 4]
                .iter()
                .any(|&tail| holder(&spans, following.wrapping_add(tail)).is_some())
                || holder(&spans, value).is_some()
            {
                candidates.push(section.start + index as u32);
            }
        }
    }

    // The instructions around them, function by function.
    let mut sites: Vec<Site> = Vec::new();
    let mut counts = vec![0u32; moved.len()];
    let mut done_until = 0u32;
    let mut c = 0;
    while c < candidates.len() {
        let option = candidates[c];
        if option < done_until {
            c += 1;
            continue;
        }
        let Some(section) = layout
            .code
            .iter()
            .find(|this_code| this_code.contains(&option))
        else {
            c += 1;
            continue;
        };
        let partition_point_result = layout
            .functions
            .partition_point(|&(begin, _)| begin <= option);
        let (begin, finish) = match partition_point_result
            .checked_sub(1)
            .map(|item| layout.functions[item])
        {
            Some((begin, finish)) if option < finish => (begin, finish),
            earlier => (
                earlier.map_or(section.start, |(_, finish)| finish.max(section.start)),
                layout
                    .functions
                    .get(partition_point_result)
                    .map_or(section.end, |&(begin, _)| begin.min(section.end)),
            ),
        };
        let mut image_relative = None;
        // SAFETY: code of the mapped image.
        unsafe {
            decode(base, begin, finish, |instruction, decoder| {
                let image_offset = (instruction.ip() - base as u64) as u32;
                if (0..instruction.op_count())
                    .all(|index| instruction.op_kind(index) != OpKind::Memory)
                {
                    return;
                }
                let offsets = decoder.get_constant_offsets(instruction);
                if instruction.is_ip_rel_memory_operand() {
                    let destination = instruction
                        .ip_rel_memory_address()
                        .wrapping_sub(base as u64);
                    if let Some(span) = u32::try_from(destination)
                        .ok()
                        .and_then(|destination| holder(&spans, destination))
                    {
                        if offsets.displacement_size() == 4 {
                            sites.push(Site {
                                field: image_offset + offsets.displacement_offset() as u32,
                                range: span,
                            });
                            counts[span] += 1;
                        }
                    }
                } else if instruction.memory_base() != Register::None
                    || instruction.memory_index() != Register::None
                {
                    let displacement = instruction.memory_displacement64();
                    if offsets.displacement_size() == 4 {
                        if let Some(span) = holder(&spans, displacement as u32) {
                            image_relative.get_or_insert((image_offset, span));
                        }
                    }
                }
            });
        }
        if let Some((image_offset, span)) = image_relative {
            return Err(MoveError::ImageRelative(image_offset, span));
        }
        done_until = finish;
        c += 1;
    }

    for (index, m) in moved.iter().enumerate() {
        if counts[index] != m.sites {
            return Err(MoveError::Sites(index, m.rva, counts[index], m.sites));
        }
    }

    // The instructions that reach a range from outside it, as the caller
    // names them.
    let mut outside: Vec<Site> = Vec::new();
    for (span, m) in moved.iter().enumerate() {
        for &location in m.extra {
            let mut field = None;
            // SAFETY: an instruction of the mapped image, by the table.
            unsafe {
                let raw_bytes = slice::from_raw_parts((base + location as usize) as *const u8, 15);
                let mut decoder = Decoder::with_ip(
                    64,
                    raw_bytes,
                    (base + location as usize) as u64,
                    DecoderOptions::NONE,
                );
                let instruction = decoder.decode();
                let offsets = decoder.get_constant_offsets(&instruction);
                if !instruction.is_invalid()
                    && instruction.is_ip_rel_memory_operand()
                    && offsets.displacement_size() == 4
                {
                    field = Some(location + offsets.displacement_offset() as u32);
                }
            }
            outside.push(Site {
                field: field.ok_or(MoveError::Extra(location, span))?,
                range: span,
            });
        }
        for &(field, value) in m.fields {
            // SAFETY: four bytes of the mapped image, by the table.
            if unsafe { ((base + field as usize) as *const i32).read_unaligned() } != value {
                return Err(MoveError::Extra(field, span));
            }
            outside.push(Site { field, range: span });
        }
    }
    sites.append(&mut outside);
    Ok((sites, lowest, highest, layout.code))
}

/// Moves each range of `moved` to memory of ours near the image and aims
/// the code that addresses it there. Returns where each range now is. On an
/// error nothing was changed, but for `Protect`: a code section that cannot
/// be made writable after others were, which leaves those aimed.
///
/// # Safety
/// `base` is the title's image, mapped, of the build `moved` was written
/// for; no title code runs yet, and none has run that could have kept an
/// address inside a range.
#[cfg(windows)]
pub unsafe fn move_data(base: usize, moved: &[Moved]) -> Result<Vec<usize>, MoveError> {
    // SAFETY: by contract.
    let (sites, lowest, highest, code) = unsafe { search(base, moved) }?;
    if moved.is_empty() {
        return Ok(Vec::new());
    }

    // The block: each range's bytes, zeroes behind them.
    // A range keeps its address modulo 64: the code stores to some of them
    // with instructions that fault on an address not aligned.
    let span = |this_moved: &Moved| {
        ((this_moved.rva & 63) as usize + this_moved.room.max(this_moved.len) as usize)
            .next_multiple_of(64)
    };
    let total: usize = moved.iter().map(span).sum();
    let block = crate::tls::near_block(base + lowest as usize, (highest - lowest) as usize, total)
        .map_err(|_| MoveError::NoRoom(total))? as usize;
    let mut homes = Vec::with_capacity(moved.len());
    let mut following = block;
    for item in moved {
        homes.push(following + (item.rva & 63) as usize);
        following += span(item);
    }
    let aimed: Vec<(u32, i32)> = sites
        .iter()
        .map(|site| {
            let delta = homes[site.range] as i64 - (base + moved[site.range].rva as usize) as i64;
            // SAFETY: a displacement field of the image's code, found above.
            let unaligned =
                unsafe { ((base + site.field as usize) as *const i32).read_unaligned() };
            i32::try_from(unaligned as i64 + delta)
                .map(|updated| (site.field, updated))
                .map_err(|_| MoveError::Reach(site.field))
        })
        .collect::<Result<_, _>>()?;

    // SAFETY: the image's code, made writable section by section for the
    // fields found in it and given its protection back; the ranges' bytes
    // copied before any instruction can address the block; no title code
    // runs, by contract.
    unsafe {
        for (m, &home) in moved.iter().zip(&homes) {
            std::ptr::copy_nonoverlapping(
                (base + m.rva as usize) as *const u8,
                home as *mut u8,
                m.len as usize,
            );
        }
        for section in &code {
            let begin = base + section.start as usize;
            let mut previous = 0u32;
            if VirtualProtect(
                begin as *const _,
                section.len(),
                PAGE_EXECUTE_READWRITE,
                &mut previous,
            ) == 0
            {
                return Err(MoveError::Protect(section.start));
            }
            for &(field, updated) in aimed.iter().filter(|(field, _)| section.contains(field)) {
                ((base + field as usize) as *mut i32).write_unaligned(updated);
            }
            VirtualProtect(begin as *const _, section.len(), previous, &mut previous);
            FlushInstructionCache(GetCurrentProcess(), begin as *const _, section.len());
        }
    }
    tracing::debug!(
        ranges = moved.len(),
        references = aimed.len(),
        block = format_args!("{block:#x}"),
        bytes = total,
        "title data: moved"
    );
    Ok(homes)
}

/// The end of each function of `starts` (offsets in the image), from the
/// image's function table, or for a leaf function (which the table does
/// not have) from its first `ret`; `None` where neither gives one.
///
/// # Safety
/// `base` is a mapped PE32+ image.
pub unsafe fn function_ends(base: usize, starts: &[u32]) -> Vec<Option<u32>> {
    // SAFETY: by contract.
    let Some(layout) = (unsafe { layout(base) }) else {
        return vec![None; starts.len()];
    };
    starts
        .iter()
        .map(|&start| {
            let partition_point_result = layout
                .functions
                .partition_point(|&(begin, _)| begin < start);
            layout
                .functions
                .get(partition_point_result)
                .filter(|&&(begin, _)| begin == start)
                .map(|&(_, finish)| finish)
                .or_else(|| {
                    // A leaf function has no entry: it ends with its first
                    // `ret`, if no function of the table lies in between.
                    let limit = layout
                        .functions
                        .get(partition_point_result)
                        .map_or(u32::MAX, |&(begin, _)| begin)
                        .min(start.saturating_add(256));
                    layout
                        .functions
                        .get(partition_point_result.wrapping_sub(1))
                        .is_none_or(|&(_, finish)| finish <= start)
                        .then_some(())?;
                    // SAFETY: mapped code of the image, by the caller's word
                    // that a function starts here.
                    let raw_bytes = unsafe {
                        slice::from_raw_parts(
                            (base + start as usize) as *const u8,
                            (limit - start) as usize,
                        )
                    };
                    let mut decoder =
                        Decoder::with_ip(64, raw_bytes, start as u64, DecoderOptions::NONE);
                    while decoder.can_decode() {
                        let instruction = decoder.decode();
                        if instruction.is_invalid() {
                            return None;
                        }
                        if instruction.mnemonic() == iced_x86::Mnemonic::Ret {
                            return Some(instruction.next_ip() as u32);
                        }
                    }
                    None
                })
        })
        .collect()
}
