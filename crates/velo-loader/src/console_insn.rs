//! Instructions of the console's processor that the host's may lack, done in
//! software.
//!
//! The title was compiled for the console's processor (Zen 2) and uses some
//! of its instructions that other processors do not have: `clzero`, `rdpru`,
//! `monitorx` and `mwaitx`, SSE4a's `extrq` and `insertq`, and `rdpid` and
//! `clwb`, which older processors lack. On a host without one, the
//! instruction raises an illegal-instruction exception; [`emulate`], called
//! by the crate's vectored handler on the faulting thread, does its work on
//! the thread's context and steps over it. Everything else is left to the
//! caller (`ud2`, the title's own trap, among it).
//!
//! The handler runs very often: the title zeroes memory with a `clzero` loop
//! all through a frame, one exception per 64-byte line. So that loop is
//! recognised and done whole in one exception, and Windows is asked as little
//! as possible. Whether memory may be written is asked once per region and
//! remembered per thread ([`Regions`]): a `VirtualQuery` walks the pages of
//! the region it answers for and takes milliseconds in the title's large
//! heaps. Whether the page after the faulting instruction's may be read, once
//! per instruction address ([`Answers`]). Nothing on the path of every
//! exception allocates or blocks.
//!
//! The decoding, the bit-field arithmetic and the loop's arithmetic touch no
//! Windows interface; the rest is compiled for Windows only.

mod insertq_thunk;

use iced_x86::{Code, Decoder, DecoderError, DecoderOptions, OpKind, Register};
use std::ops::RangeInclusive;
use std::sync::atomic::AtomicU8;
#[cfg(windows)]
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed};
use std::time::Duration;
#[cfg(windows)]
use windows_sys::Win32::System::Diagnostics::Debug::{CONTEXT, FlushInstructionCache, M128A};
#[cfg(windows)]
use windows_sys::Win32::System::Memory::{
    MEM_COMMIT, MEMORY_BASIC_INFORMATION, PAGE_EXECUTE_READ, PAGE_EXECUTE_READWRITE,
    PAGE_EXECUTE_WRITECOPY, PAGE_GUARD, PAGE_NOCACHE, PAGE_READONLY, PAGE_READWRITE,
    PAGE_WRITECOMBINE, PAGE_WRITECOPY, VirtualProtect, VirtualQuery,
};
#[cfg(windows)]
use windows_sys::Win32::System::Performance::QueryPerformanceCounter;
#[cfg(windows)]
use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetCurrentProcessorNumber};

/// The host's page size: the faulting instruction's page is readable, the
/// next one need not be.
const PAGE: u64 = 0x1000;
/// The line `clzero` zeroes.
const LINE: u64 = 64;
/// The bytes decoded at `Rip`: the zeroing loop's four instructions at their
/// longest (15 bytes each).
const WINDOW: usize = 64;
/// The most bytes one exception zeroes in a loop; the loop resumes with the
/// next exception.
const ZERO_BUDGET: u64 = 1 << 30;
/// The answers a remembered region gives before it is forgotten, so that a
/// region freed or protected meanwhile does not stay writable for long.
const REGION_USES: u32 = 4096;
/// The answers a remembered next page gives before it is forgotten, so that
/// a page freed or protected meanwhile does not stay readable for long (#4362).
const ANSWER_USES: u32 = 4096;
/// The lengths a `clwb` with a memory operand can have.
const CLWB_LEN: RangeInclusive<u64> = 4..=15;
/// The bytes left in the faulting instruction's page from which the caller
/// tells a `clwb` (it reads no further than the page).
const CALLER_READS: u64 = 15;
/// The emulated count from which every power of two is reported.
const REPORT_FROM: u64 = 1 << 16;

/// The arithmetic flags in RFLAGS.
const CF: u32 = 1 << 0;
const PF: u32 = 1 << 2;
const AF: u32 = 1 << 4;
const ZF: u32 = 1 << 6;
const SF: u32 = 1 << 7;
const OF: u32 = 1 << 11;
const ARITHMETIC: u32 = CF | PF | AF | ZF | SF | OF;

/// The instructions handled, by what they do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Op {
    /// `clzero`; with an address-size prefix the address is EAX.
    Clzero {
        addr32: bool,
    },
    /// The title's zeroing loop at `Rip`: `clzero` (64-bit address), `add rax,
    /// 40h`, `cmp rax, limit`, `jb` back to the `clzero`. `limit` is a general
    /// register's number.
    ZeroLoop {
        limit: usize,
    },
    Rdpru,
    /// `rdpid`, into the general register of this number.
    Rdpid {
        reg: usize,
    },
    Monitorx,
    Mwaitx,
    /// `clwb`. `plain`: encoded as the caller's own handling knows it (`66`,
    /// a REX prefix or none, `0F AE`).
    Clwb {
        plain: bool,
    },
    /// SSE4a `extrq` on XMM register `dst`.
    Extrq {
        dst: usize,
        field: Field,
    },
    /// SSE4a `insertq` of XMM register `src`'s low bits into `dst`.
    Insertq {
        dst: usize,
        src: usize,
        field: Field,
    },
    /// A short jump where an instruction faulted: another thread put it over
    /// a `clwb` ([`jump_over`]) after this one faulted on it, so the thread
    /// resumes at the same address. Only the jump that function writes
    /// counts: two bytes, to the end of an instruction a `clwb` can be.
    Replaced,
}

/// Where an `extrq` or `insertq` takes its field's length and index from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Field {
    /// The two immediates, length first.
    Immediate { len: u8, index: u8 },
    /// The source register: its low quadword for `extrq`, its high one for
    /// `insertq` (see [`field_of`]).
    Register(usize),
}

impl Op {
    /// The name in the log, and the bit that says it was logged once.
    fn kind(self) -> (&'static str, u32) {
        match self {
            Op::Clzero { .. } => ("clzero", 1 << 0),
            Op::ZeroLoop { .. } => ("clzero loop", 1 << 1),
            Op::Rdpru => ("rdpru", 1 << 2),
            Op::Rdpid { .. } => ("rdpid", 1 << 3),
            Op::Monitorx => ("monitorx", 1 << 4),
            Op::Mwaitx => ("mwaitx", 1 << 5),
            Op::Clwb { .. } => ("clwb", 1 << 6),
            Op::Extrq { .. } => ("extrq", 1 << 7),
            Op::Insertq { .. } => ("insertq", 1 << 8),
            Op::Replaced => ("replaced clwb", 1 << 9),
        }
    }
}

/// What the bytes at an address are.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Decoded {
    /// None: nothing of this module's.
    op: Option<Op>,
    /// The address after the instruction, or after the loop's `jb`.
    next: u64,
    /// The bytes ended before the answer was certain: the instruction at
    /// the address, or the loop that may follow a `clzero`, runs past them.
    short: bool,
}

/// What the bytes at `ip` are, decoded in 64-bit mode.
fn classify(bytes: &[u8], ip: u64) -> Decoded {
    let mut decoder = Decoder::with_ip(64, bytes, ip, DecoderOptions::NONE);
    let instruction = decoder.decode();
    let short = decoder.last_error() == DecoderError::NoMoreBytes;
    let following = instruction.next_ip();
    let xmm = |number: u32| xmm_number(instruction.op_register(number));
    let operation = match instruction.code() {
        Code::Clzeroq => match zero_loop(&mut decoder, ip) {
            Tail::Loop { limit, end: finish } => {
                return Decoded {
                    op: Some(Op::ZeroLoop { limit }),
                    next: finish,
                    short: false,
                };
            }
            Tail::Not => Some(Op::Clzero { addr32: false }),
            Tail::Short => {
                return Decoded {
                    op: Some(Op::Clzero { addr32: false }),
                    next: following,
                    short: true,
                };
            }
        },
        Code::Clzerod => Some(Op::Clzero { addr32: true }),
        Code::Rdpru => Some(Op::Rdpru),
        Code::Rdpid_r64 => {
            gpr_number(instruction.op0_register()).map(|register| Op::Rdpid { reg: register })
        }
        Code::Monitorxq | Code::Monitorxd => Some(Op::Monitorx),
        Code::Mwaitx => Some(Op::Mwaitx),
        Code::Clwb_m8 if instruction.op0_kind() == OpKind::Memory => Some(Op::Clwb {
            plain: matches!(
                bytes,
                [0x66, 0x0f, 0xae, ..] | [0x66, 0x40..=0x4f, 0x0f, 0xae, ..]
            ),
        }),
        Code::Extrq_xmm_imm8_imm8 => xmm(0).map(|target| Op::Extrq {
            dst: target,
            field: Field::Immediate {
                len: instruction.immediate8(),
                index: instruction.immediate8_2nd(),
            },
        }),
        Code::Extrq_xmm_xmm => match (xmm(0), xmm(1)) {
            (Some(target), Some(source)) => Some(Op::Extrq {
                dst: target,
                field: Field::Register(source),
            }),
            _ => None,
        },
        Code::Insertq_xmm_xmm_imm8_imm8 => match (xmm(0), xmm(1)) {
            (Some(target), Some(source)) => Some(Op::Insertq {
                dst: target,
                src: source,
                field: Field::Immediate {
                    len: instruction.immediate8(),
                    index: instruction.immediate8_2nd(),
                },
            }),
            _ => None,
        },
        Code::Insertq_xmm_xmm => match (xmm(0), xmm(1)) {
            (Some(target), Some(source)) => Some(Op::Insertq {
                dst: target,
                src: source,
                field: Field::Register(source),
            }),
            _ => None,
        },
        Code::Jmp_rel8_64
            if instruction.len() == 2
                && CLWB_LEN.contains(&instruction.near_branch_target().wrapping_sub(ip)) =>
        {
            Some(Op::Replaced)
        }
        // What replaces a wait or a zeroing loop (`VELO_PATCH_*=1|auto` on CPUs lacking
        // hardware clzero/mwaitx): another thread wrote it after this one faulted on the old bytes.
        Code::Jmp_rel32_64 | Code::Pause if patches_live() => Some(Op::Replaced),
        Code::Nop_rm32 if instruction.len() == 3 && patches_live() => Some(Op::Replaced),
        _ => None,
    };
    Decoded {
        op: operation,
        next: following,
        short,
    }
}

/// What follows a `clzero`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tail {
    /// The zeroing loop, with its limit register's number and the address
    /// after its `jb`.
    Loop {
        limit: usize,
        end: u64,
    },
    Not,
    /// The bytes end before the loop could be told from other code.
    Short,
}

/// Whether the instructions after the `clzero` at `at` (the decoder is past
/// it) are the rest of the zeroing loop.
fn zero_loop(decoder: &mut Decoder<'_>, location: u64) -> Tail {
    // Each step decodes one instruction and checks it; the bytes running out
    // at any step leave the answer open.
    let mut following = || {
        let instruction = decoder.decode();
        (decoder.last_error() != DecoderError::NoMoreBytes).then_some(instruction)
    };
    let Some(add) = following() else {
        return Tail::Short;
    };
    let adds = matches!(
        add.code(),
        Code::Add_rm64_imm8 | Code::Add_rm64_imm32 | Code::Add_RAX_imm32
    ) && add.op0_kind() == OpKind::Register
        && add.op0_register() == Register::RAX
        && add.try_immediate(1).is_ok_and(|value| value == LINE);
    if !adds {
        return Tail::Not;
    }
    let Some(cmp) = following() else {
        return Tail::Short;
    };
    let limit = match cmp.code() {
        Code::Cmp_rm64_r64 | Code::Cmp_r64_rm64
            if cmp.op0_kind() == OpKind::Register
                && cmp.op1_kind() == OpKind::Register
                && cmp.op0_register() == Register::RAX
                && cmp.op1_register() != Register::RAX =>
        {
            gpr_number(cmp.op1_register())
        }
        _ => None,
    };
    let Some(limit) = limit else { return Tail::Not };
    let Some(jb) = following() else {
        return Tail::Short;
    };
    if matches!(jb.code(), Code::Jb_rel8_64 | Code::Jb_rel32_64)
        && jb.near_branch_target() == location
    {
        Tail::Loop {
            limit,
            end: jb.next_ip(),
        }
    } else {
        Tail::Not
    }
}

/// A 64-bit general register's number in the encoding (RAX 0 to R15 15).
fn gpr_number(register: Register) -> Option<usize> {
    register.is_gpr64().then(|| register.number())
}

/// An XMM register's number, for the 16 a context holds.
fn xmm_number(register: Register) -> Option<usize> {
    (register.is_xmm() && register.number() < 16).then(|| register.number())
}

/// The mask of a field of this length (six bits; 0 means 64).
fn field_mask(length: u8) -> u64 {
    match length & 63 {
        0 => u64::MAX,
        n => (1 << n) - 1,
    }
}

/// `extrq`: the field of `value` at `index`, moved down to bit 0 and
/// zero-extended. A field that runs past bit 63 gives the bits up to 63.
fn extrq(value: u64, length: u8, index: u8) -> u64 {
    (value >> (index & 63)) & field_mask(length)
}

/// `insertq`: `dst` with its field at `index` replaced by the low bits of
/// `src`. The bits of a field that would run past bit 63 are dropped.
fn insertq(target: u64, source: u64, length: u8, index: u8) -> u64 {
    let bit_mask = field_mask(length);
    let location = index & 63;
    (target & !(bit_mask << location)) | ((source & bit_mask) << location)
}

/// A field's length and index as a register holds them: bits 5:0 and 13:8
/// of the quadword (`extrq`'s source's low one, `insertq`'s source's high
/// one).
fn field_of(control: u64) -> (u8, u8) {
    ((control & 63) as u8, ((control >> 8) & 63) as u8)
}

/// The arithmetic flags of `cmp a, b` (of `a - b`).
fn cmp_flags(number: u64, this_number: u64) -> u32 {
    let wrapping_sub_result = number.wrapping_sub(this_number);
    let mut flag_bits = 0;
    if number < this_number {
        flag_bits |= CF;
    }
    if (wrapping_sub_result as u8).count_ones().is_multiple_of(2) {
        flag_bits |= PF;
    }
    if (number ^ this_number ^ wrapping_sub_result) & 0x10 != 0 {
        flag_bits |= AF;
    }
    if wrapping_sub_result == 0 {
        flag_bits |= ZF;
    }
    if wrapping_sub_result >> 63 != 0 {
        flag_bits |= SF;
    }
    if ((number ^ this_number) & (number ^ wrapping_sub_result)) >> 63 != 0 {
        flag_bits |= OF;
    }
    flag_bits
}

/// A stretch of the zeroing loop's iterations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Run {
    /// Iterations run, 1 or more.
    iterations: u64,
    /// RAX after them.
    rax: u64,
    /// The arithmetic flags of the last one's `cmp`.
    flags: u32,
    /// That `cmp` found RAX below the limit: the loop goes on.
    more: bool,
}

/// The loop's next iterations from `rax`, `max` (1 or more) at most, as the
/// processor runs them: iteration k zeroes the line of `rax + 64k`, then
/// compares `rax + 64(k + 1)` with `limit`, going on while it is below. The
/// lines zeroed are the `iterations` lines from `rax`'s.
fn zero_loop_run(rax: u64, limit: u64, maximum: u64) -> Run {
    let begin = u128::from(rax);
    let text_line = u128::from(LINE);
    // The iteration whose `cmp` first finds RAX not below, counted without
    // wrapping. RAX cannot wrap before it (a wrap passes every limit), only
    // at it: then the wrapped value is compared, as the processor does, and
    // the loop may go on from there.
    let until_end = (u128::from(limit).saturating_sub(begin))
        .div_ceil(text_line)
        .max(1);
    let iterations = until_end.min(u128::from(maximum.max(1)));
    let later = (begin + text_line * iterations) as u64;
    Run {
        iterations: iterations as u64,
        rax: later,
        flags: cmp_flags(later, limit),
        more: later < limit,
    }
}

/// Writable regions Windows named, remembered by a thread.
#[derive(Debug, Clone, Copy)]
struct Regions {
    /// Start, end, answers left (0: the slot is empty).
    slots: [(u64, u64, u32); 4],
    /// The slot the next region takes.
    next: usize,
}

impl Regions {
    const EMPTY: Regions = Regions {
        slots: [(0, 0, 0); 4],
        next: 0,
    };

    /// The end of a remembered region that holds `at`; each answer is one of
    /// the region's [`REGION_USES`].
    fn find(&mut self, location: u64) -> Option<u64> {
        let slot = self
            .slots
            .iter_mut()
            .find(|(begin, finish, uses)| *uses > 0 && *begin <= location && location < *finish)?;
        slot.2 -= 1;
        Some(slot.1)
    }

    fn remember(&mut self, begin: u64, finish: u64) {
        let position_result = self
            .slots
            .iter()
            .position(|this_slot| this_slot.2 == 0)
            .unwrap_or(self.next % self.slots.len());
        if let Some(slot) = self.slots.get_mut(position_result) {
            *slot = (begin, finish, REGION_USES);
        }
        self.next = (position_result + 1) % self.slots.len();
    }
}

/// Answers Windows gave a thread about the page after an instruction's: the
/// instruction's address, whether that page is readable, and the answers left
/// (0: the slot is empty).
#[derive(Debug, Clone, Copy)]
struct Answers {
    slots: [(u64, bool, u32); 4],
    next: usize,
}

impl Answers {
    const EMPTY: Answers = Answers {
        slots: [(0, false, 0); 4],
        next: 0,
    };

    /// A remembered answer for `at`; each answer is one of its
    /// [`ANSWER_USES`], after which the slot is forgotten and the caller
    /// asks Windows again rather than trusting an aged positive.
    fn get(&mut self, location: u64) -> Option<bool> {
        let slot = self
            .slots
            .iter_mut()
            .find(|(a, _, uses)| *uses > 0 && *a == location)?;
        slot.2 -= 1;
        Some(slot.1)
    }

    fn put(&mut self, location: u64, readable: bool) {
        let i = self.next % self.slots.len();
        if let Some(slot) = self.slots.get_mut(i) {
            *slot = (location, readable, ANSWER_USES);
        }
        self.next = (i + 1) % self.slots.len();
    }
}

#[cfg(windows)]
thread_local! {
    static REGIONS: std::cell::Cell<Regions> = const { std::cell::Cell::new(Regions::EMPTY) };
    static ANSWERS: std::cell::Cell<Answers> = const { std::cell::Cell::new(Answers::EMPTY) };
}

/// Exceptions handled (diagnostics).
#[cfg(windows)]
static EMULATED: AtomicU64 = AtomicU64::new(0);
/// Questions to Windows about memory (diagnostics).
#[cfg(windows)]
static QUERIES: AtomicU64 = AtomicU64::new(0);
/// Bytes the zeroing loops zeroed (diagnostics).
#[cfg(windows)]
static ZEROED: AtomicU64 = AtomicU64::new(0);
/// The kinds of [`Op`] logged once, by [`Op::kind`]'s bits.
#[cfg(windows)]
static LOGGED: AtomicU32 = AtomicU32::new(0);
/// A thread is replacing a `clwb` (see [`jump_over`]).
#[cfg(windows)]
static REPLACING: AtomicBool = AtomicBool::new(false);

#[cfg(windows)]
pub(crate) fn configure() {
    insertq_thunk::configure();
}

/// Does the work of the instruction at `ctx.Rip` if it is one the console's
/// processor has and this one may lack. Returns -1
/// (`EXCEPTION_CONTINUE_EXECUTION`) when it did, `ctx` then holding the
/// state the instruction would have left; 0 when it did not, `ctx`
/// unchanged.
///
/// # Safety
/// `ctx` is the faulting thread's context, from the exception being dispatched.
#[cfg(windows)]
pub(crate) unsafe fn emulate(context: &mut CONTEXT) -> i32 {
    let rip = context.Rip;
    let mut raw_bytes = [0u8; WINDOW];
    let space_left = (PAGE - (rip & (PAGE - 1))).min(WINDOW as u64) as usize;
    // SAFETY: `room` bytes from `Rip` stay inside its page, which the
    // processor fetched the instruction from.
    unsafe { std::ptr::copy_nonoverlapping(rip as *const u8, raw_bytes.as_mut_ptr(), space_left) };
    let mut decoded = classify(raw_bytes.get(..space_left).unwrap_or(&[]), rip);
    if decoded.short && space_left < WINDOW && next_page_readable(rip) {
        // SAFETY: the rest of the window lies in the page after `Rip`'s,
        // which Windows said is readable.
        unsafe { std::ptr::copy_nonoverlapping(rip as *const u8, raw_bytes.as_mut_ptr(), WINDOW) };
        decoded = classify(&raw_bytes, rip);
    }
    let Some(operation) = decoded.op else {
        return if insertq_thunk::resumes(rip) { -1 } else { 0 };
    };
    let timing = patches_timing();
    let began = if timing { now_ticks() } else { 0 };
    let length = (decoded.next.wrapping_sub(rip) as usize).min(WINDOW);
    // SAFETY: forwarded from the caller.
    if !unsafe {
        apply(
            context,
            operation,
            decoded.next,
            raw_bytes.get(..length).unwrap_or(&[]),
        )
    } {
        return 0;
    }
    count_exception(operation);
    if timing {
        time_exception(operation, now_ticks().saturating_sub(began));
    }
    let (name, bit) = operation.kind();
    if LOGGED.fetch_or(bit, Relaxed) & bit == 0 {
        tracing::info!(
            at = format_args!("{rip:#x}"),
            "console instruction: emulating {name}"
        );
    }
    let count = EMULATED.fetch_add(1, Relaxed) + 1;
    if count >= REPORT_FROM && count.is_power_of_two() {
        tracing::debug!(
            emulated = count,
            memory_queries = QUERIES.load(Relaxed),
            zeroed_mib = ZEROED.load(Relaxed) >> 20,
            "console instructions"
        );
    }
    -1
}

/// Does `op`'s work on `ctx`, `next` the address after it, `code` its bytes
/// (the whole loop for [`Op::ZeroLoop`]). False when it cannot be done
/// (memory that may not be written), `ctx` then unchanged.
///
/// # Safety
/// As [`emulate`].
#[cfg(windows)]
unsafe fn apply(context: &mut CONTEXT, operation: Op, following: u64, code: &[u8]) -> bool {
    match operation {
        Op::Clzero { addr32 } => {
            let address = if addr32 {
                context.Rax & 0xffff_ffff
            } else {
                context.Rax
            };
            let text_line = address & !(LINE - 1);
            if writable_end(text_line).is_none() {
                return false;
            }
            // SAFETY: the line lies in a region Windows said is writable
            // (lines are aligned, regions are whole pages).
            unsafe { std::ptr::write_bytes(text_line as *mut u8, 0, LINE as usize) };
        }
        Op::ZeroLoop { limit } => {
            let Some(limit) = gpr(context, limit).map(|item| *item) else {
                return false;
            };
            // `VELO_PATCH_CLZERO`: replaced by plain stores (LIVE), the loop
            // does not fault again; this pass is still done here.
            match PATCH_CLZERO.load(Relaxed) {
                // SAFETY: the title's code, where the loop's `clzero` just faulted.
                LIVE => unsafe { patch_clzero(context.Rip, code) },
                REPORT => site_seen(
                    SITES_ZERO,
                    context.Rip,
                    clzero_refusal(context.Rip, code).is_none(),
                ),
                _ => {}
            }
            // SAFETY: forwarded from the caller.
            return unsafe { zero(context, limit, following) };
        }
        Op::Rdpru => {
            // MPERF and APERF; any other register reads as zero.
            let value = if context.Rcx as u32 <= 1 {
                let mut total = 0i64;
                // SAFETY: writes the counter to a local.
                unsafe { QueryPerformanceCounter(&mut total) };
                total as u64
            } else {
                0
            };
            context.Rax = value & 0xffff_ffff;
            context.Rdx = value >> 32;
        }
        Op::Rdpid { reg: register } => {
            // SAFETY: no arguments; reads the thread's processor number.
            let processor = unsafe { GetCurrentProcessorNumber() };
            let Some(r) = gpr(context, register) else {
                return false;
            };
            *r = u64::from(processor);
        }
        Op::Monitorx | Op::Mwaitx => {
            // `VELO_PATCH_WAITS`: without a prefix (3 bytes) the instruction
            // is replaced by a wait for nothing, as the emulation is (LIVE).
            match PATCH_WAITS.load(Relaxed) {
                // SAFETY: the title's code, where the instruction just faulted.
                LIVE => unsafe { patch_wait(operation, context.Rip, code) },
                REPORT => {
                    let fits = code.len() == 3 && !crosses_block(context.Rip, 3);
                    site_seen(SITES_WAIT, context.Rip, fits);
                }
                _ => {}
            }
            if operation == Op::Mwaitx {
                std::hint::spin_loop();
            }
        }
        Op::Clwb { plain } => {
            let length = following.saturating_sub(context.Rip) as usize;
            // SAFETY: the instruction's bytes, which the processor fetched.
            let replaced = unsafe { jump_over(context.Rip, length) };
            // One that stays faults at every execution, and the title
            // writes whole buffers back with a loop of them: the caller
            // does such a loop in one exception, so it is left to the
            // caller wherever the caller knows it: in its plain encoding,
            // with enough of the page left for the caller to read.
            if !replaced && plain && PAGE - (context.Rip & (PAGE - 1)) >= CALLER_READS {
                return false;
            }
        }
        Op::Extrq { dst: target, field } => {
            // SAFETY: an exception's context carries the XMM registers.
            let xmm = unsafe { &mut context.Anonymous.FltSave.XmmRegisters };
            let (length, index) = match field {
                Field::Immediate { len: length, index } => (length, index),
                Field::Register(source) => match xmm.get(source) {
                    Some(s) => field_of(s.Low),
                    None => return false,
                },
            };
            let Some(d) = xmm.get_mut(target) else {
                return false;
            };
            *d = M128A {
                Low: extrq(d.Low, length, index),
                High: 0,
            };
        }
        Op::Insertq {
            dst: target,
            src: source,
            field,
        } => {
            if let Field::Immediate { len: length, index } = field {
                unsafe {
                    insertq_thunk::patch(context.Rip, following, target, source, length, index)
                };
            }
            // SAFETY: as above.
            let xmm = unsafe { &mut context.Anonymous.FltSave.XmmRegisters };
            let Some(&s) = xmm.get(source) else {
                return false;
            };
            let (length, index) = match field {
                Field::Immediate { len: length, index } => (length, index),
                Field::Register(_) => field_of(s.High as u64),
            };
            let Some(d) = xmm.get_mut(target) else {
                return false;
            };
            *d = M128A {
                Low: insertq(d.Low, s.Low, length, index),
                High: 0,
            };
        }
        Op::Replaced => return true,
    }
    context.Rip = following;
    true
}

/// The zeroing loop at `ctx.Rip`, `end` the address after its `jb`: runs
/// it to its end, region by region, or until a line that may not be written
/// or [`ZERO_BUDGET`]; then `Rip` stays at the `clzero` and the loop goes on
/// from there (with a fault of the processor's own at a line it may not
/// write). False when not even the first line may be written.
///
/// # Safety
/// As [`emulate`].
#[cfg(windows)]
unsafe fn zero(context: &mut CONTEXT, limit: u64, finish: u64) -> bool {
    let mut rax = context.Rax;
    let mut flag_bits = None;
    let mut zeroed = 0u64;
    let mut finished = false;
    while zeroed < ZERO_BUDGET {
        let text_line = rax & !(LINE - 1);
        let Some(region_end) = writable_end(text_line) else {
            break;
        };
        let fits = region_end.saturating_sub(text_line) / LINE;
        let run = zero_loop_run(rax, limit, fits.min((ZERO_BUDGET - zeroed) / LINE));
        let raw_bytes = run.iterations * LINE;
        // SAFETY: `run.iterations` lines from `line`'s, which fit in the
        // writable region that holds it.
        unsafe { std::ptr::write_bytes(text_line as *mut u8, 0, raw_bytes as usize) };
        zeroed += raw_bytes;
        rax = run.rax;
        flag_bits = Some(run.flags);
        if !run.more {
            finished = true;
            break;
        }
    }
    let Some(flag_bits) = flag_bits else {
        return false;
    };
    ZEROED.fetch_add(zeroed, Relaxed);
    context.Rax = rax;
    context.EFlags = (context.EFlags & !ARITHMETIC) | flag_bits;
    if finished {
        context.Rip = finish;
    }
    true
}

/// The general register of this number in `ctx`.
#[cfg(windows)]
fn gpr(context: &mut CONTEXT, number: usize) -> Option<&mut u64> {
    Some(match number {
        0 => &mut context.Rax,
        1 => &mut context.Rcx,
        2 => &mut context.Rdx,
        3 => &mut context.Rbx,
        4 => &mut context.Rsp,
        5 => &mut context.Rbp,
        6 => &mut context.Rsi,
        7 => &mut context.Rdi,
        8 => &mut context.R8,
        9 => &mut context.R9,
        10 => &mut context.R10,
        11 => &mut context.R11,
        12 => &mut context.R12,
        13 => &mut context.R13,
        14 => &mut context.R14,
        15 => &mut context.R15,
        _ => return None,
    })
}

/// What Windows says of the region that holds `at`.
#[cfg(windows)]
fn query(location: u64) -> Option<MEMORY_BASIC_INFORMATION> {
    QUERIES.fetch_add(1, Relaxed);
    // SAFETY: the structure is plain data, which VirtualQuery fills.
    let mut information: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of::<MEMORY_BASIC_INFORMATION>();
    // SAFETY: asks about an address, any address, into a local.
    (unsafe { VirtualQuery(location as *const _, &mut information, size) } != 0)
        .then_some(information)
}

/// The end of the writable region that holds `at`, or None if `at` may not
/// be written. Writable: committed, read-write or execute-read-write (a
/// caching modifier aside; a guard page is not). Asks Windows only when the
/// thread remembers no such region.
#[cfg(windows)]
fn writable_end(location: u64) -> Option<u64> {
    let remembered = REGIONS.try_with(|r| {
        let mut regions = r.get();
        let finish = regions.find(location);
        r.set(regions);
        finish
    });
    if let Ok(Some(finish)) = remembered {
        return Some(finish);
    }
    let details = query(location)?;
    let protect = details.Protect & !(PAGE_NOCACHE | PAGE_WRITECOMBINE);
    if details.State != MEM_COMMIT
        || (protect != PAGE_READWRITE && protect != PAGE_EXECUTE_READWRITE)
    {
        return None;
    }
    let begin = details.BaseAddress as u64;
    let finish = begin.saturating_add(details.RegionSize as u64);
    let _ = REGIONS.try_with(|r| {
        let mut regions = r.get();
        regions.remember(begin, finish);
        r.set(regions);
    });
    Some(finish)
}

/// Whether the page after the one holding `rip` is readable, asked once per
/// address and thread.
#[cfg(windows)]
fn next_page_readable(rip: u64) -> bool {
    let remembered = ANSWERS.try_with(|a| {
        let mut answers = a.get();
        let readable = answers.get(rip);
        a.set(answers);
        readable
    });
    if let Ok(Some(readable)) = remembered {
        return readable;
    }
    let page = (rip & !(PAGE - 1)).wrapping_add(PAGE);
    let readable = query(page).is_some_and(|details| {
        let readable = [
            PAGE_READONLY,
            PAGE_READWRITE,
            PAGE_WRITECOPY,
            PAGE_EXECUTE_READ,
            PAGE_EXECUTE_READWRITE,
            PAGE_EXECUTE_WRITECOPY,
        ];
        details.State == MEM_COMMIT
            && details.Protect & PAGE_GUARD == 0
            && readable.contains(&(details.Protect & 0xff))
    });
    let _ = ANSWERS.try_with(|a| {
        let mut answers = a.get();
        answers.put(rip, readable);
        a.set(answers);
    });
    readable
}

/// Puts a short jump to the next instruction over the first two bytes of
/// the `len`-byte instruction at `at`, so that a `clwb` there does not fault
/// again. Another thread may be running the same code, so the two bytes
/// change in one atomic store, which it sees whole or not at all (one that
/// faulted before it finds the jump and resumes: [`Op::Replaced`]). One
/// thread replaces at a time, so that each gives the page back
/// the protection it found. False where any of this cannot be had: the
/// instruction is as it was.
///
/// # Safety
/// `len` bytes at `at` are code of the process.
#[cfg(windows)]
unsafe fn jump_over(location: u64, length: usize) -> bool {
    let Some(Ok(displacement)) = length.checked_sub(2).map(i8::try_from) else {
        return false;
    };
    let was = unsafe { (location as *const [u8; 2]).read_unaligned() };
    unsafe { rewrite(location, &was, &[0xeb, displacement as u8]) }.is_ok()
}

// ---------------------------------------------------------------------------
// CPUID-aware console instruction patching (CLZERO loops & MONITORX/MWAITX)
// Console instruction patching with hardware CPUID
// detection so AMD Zen CPUs (which execute CLZERO & MWAITX natively) skip
// patching with zero overhead, while Intel / non-Zen CPUs auto-patch on first
// fault instead of taking thousands of #UD exceptions per second.
// ---------------------------------------------------------------------------

const OFF: u8 = 0;
const REPORT: u8 = 1;
const LIVE: u8 = 2;

static PATCH_CLZERO: AtomicU8 = AtomicU8::new(OFF);
static PATCH_WAITS: AtomicU8 = AtomicU8::new(OFF);
static PATCH_MODES: [&AtomicU8; 2] = [&PATCH_CLZERO, &PATCH_WAITS];

fn patches_live() -> bool {
    PATCH_MODES
        .iter()
        .any(|patch_mode| patch_mode.load(std::sync::atomic::Ordering::Relaxed) == LIVE)
}

#[cfg(windows)]
fn patches_timing() -> bool {
    PATCH_MODES
        .iter()
        .any(|patch_mode| patch_mode.load(Relaxed) == REPORT)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Host {
    clzero: bool,
    mwaitx: bool,
    sse4a: bool,
    clwb: bool,
    rdpid: bool,
    rdpru: bool,
}

impl Host {
    const ALL: Host = Host {
        clzero: true,
        mwaitx: true,
        sse4a: true,
        clwb: true,
        rdpid: true,
        rdpru: true,
    };
}

#[cfg(target_arch = "x86_64")]
fn host_features() -> Host {
    use core::arch::x86_64::{__cpuid, __cpuid_count};
    let maximum = __cpuid(0).eax;
    let maximum_ext = __cpuid(0x8000_0000).eax;
    let ext1 = if maximum_ext >= 0x8000_0001 {
        __cpuid(0x8000_0001).ecx
    } else {
        0
    };
    let ext8 = if maximum_ext >= 0x8000_0008 {
        __cpuid(0x8000_0008).ebx
    } else {
        0
    };
    let (leaf7_ebx, leaf7_ecx) = if maximum >= 7 {
        let leaf = __cpuid_count(7, 0);
        (leaf.ebx, leaf.ecx)
    } else {
        (0, 0)
    };
    Host {
        clzero: ext8 & 1 != 0,
        mwaitx: ext1 & (1 << 29) != 0,
        sse4a: std::is_x86_feature_detected!("sse4a"),
        clwb: leaf7_ebx & (1 << 24) != 0,
        rdpid: leaf7_ecx & (1 << 22) != 0,
        rdpru: ext8 & (1 << 4) != 0,
    }
}

#[cfg(not(target_arch = "x86_64"))]
fn host_features() -> Host {
    Host {
        clzero: false,
        mwaitx: false,
        sse4a: false,
        clwb: false,
        rdpid: false,
        rdpru: false,
    }
}

/// Resolves `VELO_PATCH_CLZERO` / `VELO_PATCH_WAITS` with CPUID-aware `auto`
/// default: when unset or `auto`, enables `LIVE` only when the CPU lacks
/// hardware support for that instruction.
fn resolve_patch_mode(environment_value: Option<&str>, has_hw_support: bool) -> u8 {
    match environment_value
        .map(|this_environment_value| this_environment_value.trim().to_ascii_lowercase())
        .as_deref()
    {
        Some("0" | "off" | "false" | "no") => OFF,
        Some("report") => REPORT,
        Some("1" | "on" | "true" | "live") => LIVE,
        _ => {
            if has_hw_support {
                OFF
            } else {
                LIVE
            }
        }
    }
}

fn console_handler_needed(host: Host, modes: [u8; 2]) -> bool {
    host != Host::ALL || modes.iter().any(|&chosen_mode| chosen_mode != OFF)
}

#[cfg(windows)]
static STARTED: AtomicBool = AtomicBool::new(false);
#[cfg(windows)]
static SUMMARISED: AtomicBool = AtomicBool::new(false);
const PERIOD_LIVE: Duration = Duration::from_secs(60);
const PERIOD_REPORT: Duration = Duration::from_secs(5);
const LOUD_RATE: f64 = 100.0;

/// Initializes CPUID-aware console instruction patching before title code runs.
/// On AMD Zen CPUs (which support `clzero` and `monitorx`/`mwaitx` in hardware),
/// `auto` leaves both patches off with zero stub memory allocated and no timer
/// thread. On Intel or older CPUs lacking them, `auto` patches loops/waits on
/// first fault so they never fault again.
#[cfg(windows)]
pub fn patches_start(picture: usize) -> fn() {
    let host = host_features();
    let chosen_mode =
        |name: &str, hw: bool| resolve_patch_mode(std::env::var(name).ok().as_deref(), hw);
    let zero = chosen_mode("VELO_PATCH_CLZERO", host.clzero);
    let waits = chosen_mode("VELO_PATCH_WAITS", host.mwaitx);
    let modes = [zero, waits];
    if !console_handler_needed(host, modes) {
        tracing::info!(
            ?host,
            "console instruction patches: skipped (hardware support present or disabled)"
        );
        return log_exit_summary;
    }
    if zero == LIVE {
        match near(picture as u64) {
            Some(space_left) => ROOM_AT.store(space_left, Relaxed),
            None => tracing::warn!(
                "console instruction patches: no room for replacements near the title (refused, counted)"
            ),
        }
    }
    for (cell, this_mode) in PATCH_MODES.iter().zip(modes) {
        cell.store(this_mode, Relaxed);
    }
    let mut frequency = 0i64;
    // SAFETY: writes the frequency to a local.
    unsafe { windows_sys::Win32::System::Performance::QueryPerformanceFrequency(&mut frequency) };
    TICKS_PER_SECOND.store(frequency.max(1) as u64, Relaxed);
    let _ = START.set(now_ticks());
    STARTED.store(true, Relaxed);
    crate::crash::handle_console_insns_first();
    let summary = modes.contains(&REPORT);
    let (period, loud, label) = if summary {
        (PERIOD_REPORT, 0.0, "5 s")
    } else {
        (PERIOD_LIVE, LOUD_RATE, "60 s")
    };
    let _ = std::thread::Builder::new()
        .name("velo-console-patches".into())
        .spawn(move || {
            let mut since = Snap::now();
            loop {
                std::thread::sleep(period);
                let now = Snap::now();
                if exceptions_per_second(&since, &now) > loud {
                    tracing::info!("{}", patches_line(label, &since, &now));
                }
                since = now;
            }
        });
    unsafe extern "C" {
        fn atexit(f: extern "C" fn()) -> i32;
    }
    extern "C" fn at_exit() {
        let _ = std::panic::catch_unwind(log_exit_summary);
    }
    // SAFETY: registers a function of ours with the C runtime.
    unsafe { atexit(at_exit) };
    let name = |number: u8| ["off", "report", "1"][usize::from(number).min(2)];
    tracing::info!(
        ?host,
        clzero = name(zero),
        waits = name(waits),
        room = format_args!("{:#x}", ROOM_AT.load(Relaxed)),
        "console instruction patches: on"
    );
    log_exit_summary
}

#[cfg(not(windows))]
pub fn patches_start(_image: usize) -> fn() {
    log_exit_summary
}

/// Logs the whole run's console instruction exceptions, patches and refusals once.
#[cfg(windows)]
pub fn log_exit_summary() {
    if !STARTED.load(Relaxed) || SUMMARISED.swap(true, Relaxed) {
        return;
    }
    tracing::info!(
        "{}",
        patches_line("at exit (whole run)", &Snap::zero(), &Snap::now())
    );
}

#[cfg(not(windows))]
pub fn log_exit_summary() {}

const KINDS: usize = 10;
const KIND_REPLACED: usize = KINDS - 1;
#[cfg(windows)]
const KIND_NAMES: [&str; KINDS] = [
    "clzero",
    "clzero loop",
    "rdpru",
    "rdpid",
    "monitorx",
    "mwaitx",
    "clwb",
    "extrq",
    "insertq",
    "replaced meanwhile",
];
#[cfg(windows)]
static BY_KIND: [AtomicU64; KINDS] = [const { AtomicU64::new(0) }; KINDS];
#[cfg(windows)]
static TICKS_BY_KIND: [AtomicU64; KINDS] = [const { AtomicU64::new(0) }; KINDS];
#[cfg(windows)]
static TICKS_MOST: AtomicU64 = AtomicU64::new(0);
#[cfg(windows)]
static TICKS_PER_SECOND: AtomicU64 = AtomicU64::new(1);

#[cfg(windows)]
fn now_ticks() -> u64 {
    let mut t = 0i64;
    // SAFETY: writes the counter to a local.
    unsafe { QueryPerformanceCounter(&mut t) };
    t as u64
}

fn kind_index(operation: Op) -> usize {
    (operation.kind().1.trailing_zeros() as usize).min(KINDS - 1)
}

#[cfg(windows)]
fn count_exception(operation: Op) {
    BY_KIND[kind_index(operation)].fetch_add(1, Relaxed);
}

#[cfg(windows)]
fn time_exception(operation: Op, ticks: u64) {
    TICKS_BY_KIND[kind_index(operation)].fetch_add(ticks, Relaxed);
    TICKS_MOST.fetch_max(ticks, Relaxed);
}

#[cfg(windows)]
const SITES_ZERO: usize = 0;
#[cfg(windows)]
const SITES_WAIT: usize = 1;
#[cfg(windows)]
const SITE_KINDS: usize = 2;
#[cfg(windows)]
const SITE_SLOTS: usize = 512;
#[cfg(windows)]
static SITES: [[AtomicU64; SITE_SLOTS]; SITE_KINDS] =
    [const { [const { AtomicU64::new(0) }; SITE_SLOTS] }; SITE_KINDS];
#[cfg(windows)]
static SITE_COUNTS: [[AtomicU64; 3]; SITE_KINDS] =
    [const { [const { AtomicU64::new(0) }; 3] }; SITE_KINDS];

#[cfg(windows)]
fn site_seen(category: usize, location: u64, succeeded: bool) {
    let Some(table) = SITES.get(category) else {
        return;
    };
    let lookup_key = location | (u64::from(succeeded) << 63);
    let mut i = (location.wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 55) as usize % SITE_SLOTS;
    for _ in 0..SITE_SLOTS {
        let slot = &table[i];
        match slot.compare_exchange(0, lookup_key, Relaxed, Relaxed) {
            Ok(_) => {
                SITE_COUNTS[category][0].fetch_add(1, Relaxed);
                if succeeded {
                    SITE_COUNTS[category][1].fetch_add(1, Relaxed);
                }
                return;
            }
            Err(retained) if retained & !(1 << 63) == location => return,
            Err(_) => i = (i + 1) % SITE_SLOTS,
        }
    }
}

const REFUSALS: usize = 6;
const R_BYTES: usize = 0;
const R_CROSSES: usize = 1;
const R_REACH: usize = 2;
const R_FULL: usize = 3;
const R_BUSY: usize = 4;
const R_CHANGED: usize = 5;
#[cfg(windows)]
const REFUSAL_NAMES: [&str; REFUSALS] = [
    "bytes not as expected",
    "crosses 16 aligned bytes",
    "no room within reach",
    "room full",
    "another thread replacing",
    "bytes changed or page not writable",
];
#[cfg(windows)]
static REFUSED: [AtomicU64; REFUSALS] = [const { AtomicU64::new(0) }; REFUSALS];
#[cfg(windows)]
static REFUSED_AT: [AtomicU64; 8] = [const { AtomicU64::new(0) }; 8];
#[cfg(windows)]
static REFUSED_TAKEN: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
#[cfg(windows)]
static FIRST_PATCHED: [AtomicU64; SITE_KINDS] = [const { AtomicU64::new(0) }; SITE_KINDS];

#[cfg(windows)]
fn refuse(category: usize, reason: usize, location: u64) {
    site_seen(category, location, false);
    REFUSED[reason.min(REFUSALS - 1)].fetch_add(1, Relaxed);
    let add = REFUSED_TAKEN.fetch_add(1, Relaxed);
    if let Some(slot) = REFUSED_AT.get(add) {
        slot.store(location | ((reason as u64) << 56), Relaxed);
    }
}

#[cfg(windows)]
fn patched(category: usize, location: u64) {
    site_seen(category, location, true);
    SITE_COUNTS[category][2].fetch_add(1, Relaxed);
    let _ = FIRST_PATCHED[category].compare_exchange(0, location, Relaxed, Relaxed);
}

#[cfg(windows)]
static ROOM_AT: AtomicU64 = AtomicU64::new(0);
#[cfg(windows)]
static ROOM_USED: AtomicU64 = AtomicU64::new(0);
#[cfg(windows)]
const ROOM_LEN: u64 = 1 << 20;
const STUB_SLOT: u64 = 96;
const JUMP_LEN: u64 = 5;
const FETCH_BLOCK: u64 = 16;
const CACHE_LINE: u64 = 64;

#[cfg(windows)]
fn near(location: u64) -> Option<u64> {
    use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, VirtualAlloc};
    let location = location & !0xffff;
    (0x10_0000..0x7000_0000u64)
        .step_by(0x10_0000)
        .flat_map(|index| [location.checked_sub(index), location.checked_add(index)])
        .flatten()
        .find_map(|place| {
            // SAFETY: reserves free memory at that address or fails.
            let actual = unsafe {
                VirtualAlloc(
                    place as *const _,
                    ROOM_LEN as usize,
                    MEM_COMMIT | MEM_RESERVE,
                    PAGE_EXECUTE_READWRITE,
                )
            } as u64;
            (actual != 0).then_some(actual)
        })
}

#[cfg(windows)]
fn wait_patch(operation: Op) -> Option<[u8; 3]> {
    match operation {
        Op::Monitorx => Some([0x0f, 0x1f, 0x00]),
        Op::Mwaitx => Some([0xf3, 0x90, 0x90]),
        _ => None,
    }
}

fn jump(location: u64, destination: u64) -> Option<[u8; 5]> {
    let relative =
        i32::try_from((destination as i64).wrapping_sub((location as i64).wrapping_add(5))).ok()?;
    let [left, right, c, d] = relative.to_le_bytes();
    Some([0xe9, left, right, c, d])
}

fn crosses_block(location: u64, length: u64) -> bool {
    (location & (FETCH_BLOCK - 1)) + length > FETCH_BLOCK
}

fn word_for(location: u64) -> u64 {
    location.min((location & !(CACHE_LINE - 1)) + CACHE_LINE - 8)
}

fn with_bytes(data_word: u64, displacement: usize, updated: &[u8]) -> Option<u64> {
    let mut raw_bytes = data_word.to_le_bytes();
    raw_bytes
        .get_mut(displacement..displacement + updated.len())?
        .copy_from_slice(updated);
    Some(u64::from_le_bytes(raw_bytes))
}

fn clzero_stub(
    location: u64,
    stub: u64,
    cmp: [u8; 3],
) -> Option<([u8; STUB_SLOT as usize], usize)> {
    let against_rax = match cmp {
        [0x48 | 0x4c, 0x39, modrm] => modrm & 0xc7 == 0xc0 && (cmp[0] == 0x4c || modrm != 0xc0),
        [0x48 | 0x49, 0x3b, modrm] => modrm & 0xf8 == 0xc0 && (cmp[0] == 0x49 || modrm != 0xc0),
        _ => false,
    };
    if !against_rax {
        return None;
    }
    fn put(code: &mut [u8], number: &mut usize, raw_bytes: &[u8]) {
        if let Some(destination) = code.get_mut(*number..*number + raw_bytes.len()) {
            destination.copy_from_slice(raw_bytes);
        }
        *number += raw_bytes.len();
    }
    let mut code = [0u8; STUB_SLOT as usize];
    let mut n = 0;
    put(&mut code, &mut n, &[0x51]); // push rcx
    put(&mut code, &mut n, &[0x48, 0x89, 0xc1]); // mov rcx, rax
    put(&mut code, &mut n, &[0x48, 0x83, 0xe1, 0xc0]); // and rcx, -64
    for index in 0..8u8 {
        put(
            &mut code,
            &mut n,
            &[0x48, 0xc7, 0x41, index * 8, 0, 0, 0, 0],
        ); // mov qword [rcx + 8k], 0
    }
    put(&mut code, &mut n, &[0x59]); // pop rcx
    put(&mut code, &mut n, &[0x48, 0x83, 0xc0, 0x40]); // add rax, 40h
    put(&mut code, &mut n, &cmp);
    let back = i8::try_from(-(n as i64 + 2)).ok()?;
    put(&mut code, &mut n, &[0x72, back as u8]); // jb stub start
    let finish = stub + n as u64;
    put(&mut code, &mut n, &jump(finish, location + 12)?); // jmp after loop
    (n <= code.len()).then_some((code, n))
}

fn clzero_refusal(location: u64, code: &[u8]) -> Option<usize> {
    let &[
        0x0f,
        0x01,
        0xfc,
        0x48,
        0x83,
        0xc0,
        0x40,
        x,
        y,
        z,
        0x72,
        0xf4,
    ] = code
    else {
        return Some(R_BYTES);
    };
    if clzero_stub(location, location, [x, y, z]).is_none() {
        return Some(R_BYTES);
    }
    crosses_block(location, JUMP_LEN).then_some(R_CROSSES)
}

#[cfg(windows)]
struct Replacing;

#[cfg(windows)]
impl Replacing {
    fn take() -> Option<Replacing> {
        (!REPLACING.swap(true, std::sync::atomic::Ordering::Acquire)).then_some(Replacing)
    }
}

#[cfg(windows)]
impl Drop for Replacing {
    fn drop(&mut self) {
        REPLACING.store(false, std::sync::atomic::Ordering::Release);
    }
}

#[cfg(windows)]
unsafe fn patch_clzero(location: u64, code: &[u8]) {
    if let Some(reason) = clzero_refusal(location, code) {
        return refuse(SITES_ZERO, reason, location);
    }
    let (Some(was), [_, _, _, _, _, _, _, x, y, z, ..]) = (code.first_chunk::<5>(), code) else {
        return refuse(SITES_ZERO, R_BYTES, location);
    };
    let cmp = [*x, *y, *z];
    // SAFETY: forwarded from caller; the jump executes the equivalent zeroing loop.
    let positioned = unsafe {
        place_stub(location, was, |slot| {
            clzero_stub(location, slot, cmp).map(|(content, n)| (content, n, 0))
        })
    };
    match positioned {
        Ok(()) => patched(SITES_ZERO, location),
        Err(reason) => refuse(SITES_ZERO, reason, location),
    }
}

#[cfg(windows)]
unsafe fn place_stub<const S: usize>(
    location: u64,
    was: &[u8; 5],
    build: impl FnOnce(u64) -> Option<([u8; S], usize, usize)>,
) -> Result<(), usize> {
    if crosses_block(location, JUMP_LEN) {
        return Err(R_CROSSES);
    }
    let space_left = ROOM_AT.load(Relaxed);
    if space_left == 0
        || jump(location, space_left).is_none()
        || jump(location, space_left + ROOM_LEN).is_none()
    {
        return Err(R_REACH);
    }
    let Some(_held) = Replacing::take() else {
        return Err(R_BUSY);
    };
    if unsafe { (location as *const [u8; 5]).read_unaligned() } != *was {
        return Err(R_CHANGED);
    }
    let displacement = ROOM_USED.fetch_add(S as u64, Relaxed);
    if displacement + S as u64 > ROOM_LEN {
        return Err(R_FULL);
    }
    let slot = space_left + displacement;
    let (content, n, record) = build(slot).ok_or(R_BYTES)?;
    let to_stub = jump(location, slot + record as u64).ok_or(R_REACH)?;
    // SAFETY: our own stub room, written and flushed before the jump is patched in.
    unsafe {
        std::ptr::copy_nonoverlapping(content.as_ptr(), slot as *mut u8, n.min(S));
        FlushInstructionCache(GetCurrentProcess(), slot as *const _, n);
    }
    unsafe { rewrite_held(location, was, &to_stub) }
}

#[cfg(windows)]
unsafe fn patch_wait(operation: Op, location: u64, code: &[u8]) {
    let (&[left, right, c], Some(updated)) = (code, wait_patch(operation)) else {
        return refuse(SITES_WAIT, R_BYTES, location);
    };
    // SAFETY: forwarded from caller; replaces monitorx/mwaitx with nop/pause.
    match unsafe { rewrite(location, &[left, right, c], &updated) } {
        Ok(()) => patched(SITES_WAIT, location),
        Err(reason) => refuse(SITES_WAIT, reason, location),
    }
}

#[cfg(windows)]
unsafe fn rewrite(location: u64, was: &[u8], raw_bytes: &[u8]) -> Result<(), usize> {
    let Some(_held) = Replacing::take() else {
        return Err(R_BUSY);
    };
    unsafe { rewrite_held(location, was, raw_bytes) }
}

#[cfg(windows)]
unsafe fn rewrite_held(location: u64, was: &[u8], updated: &[u8]) -> Result<(), usize> {
    let length = updated.len();
    if length == 0 || length > 8 || was.len() != length {
        return Err(R_BYTES);
    }
    if crosses_block(location, length as u64) {
        return Err(R_CROSSES);
    }
    let data_word = word_for(location);
    let here = (location - data_word) as usize..(location - data_word) as usize + length;
    let mut previous = 0;
    let finished = unsafe {
        if VirtualProtect(
            data_word as *const _,
            8,
            PAGE_EXECUTE_READWRITE,
            &mut previous,
        ) == 0
        {
            false
        } else {
            let mut current_time = compare_exchange_8(data_word, 0, 0);
            let finished = loop {
                let raw_bytes = current_time.to_le_bytes();
                let current = &raw_bytes[here.clone()];
                if current == updated {
                    break true;
                }
                let Some(following) = (current == was)
                    .then(|| with_bytes(current_time, here.start, updated))
                    .flatten()
                else {
                    break false;
                };
                let visited = compare_exchange_8(data_word, current_time, following);
                if visited == current_time {
                    break true;
                }
                current_time = visited;
            };
            VirtualProtect(data_word as *const _, 8, previous, &mut previous);
            FlushInstructionCache(GetCurrentProcess(), data_word as *const _, 8);
            finished
        }
    };
    if finished { Ok(()) } else { Err(R_CHANGED) }
}

#[cfg(windows)]
unsafe fn compare_exchange_8(at: u64, current: u64, new: u64) -> u64 {
    let seen: u64;
    unsafe {
        std::arch::asm!(
            "lock cmpxchg qword ptr [{at}], {new}",
            at = in(reg) at,
            new = in(reg) new,
            inout("rax") current => seen,
            options(nostack),
        );
    }
    seen
}

#[cfg(windows)]
struct Snap {
    at: u64,
    kinds: [u64; KINDS],
    ticks: [u64; KINDS],
    queries: u64,
}

#[cfg(windows)]
impl Snap {
    fn now() -> Snap {
        Snap {
            at: now_ticks(),
            kinds: BY_KIND.each_ref().map(|item| item.load(Relaxed)),
            ticks: TICKS_BY_KIND.each_ref().map(|item| item.load(Relaxed)),
            queries: QUERIES.load(Relaxed),
        }
    }
    fn zero() -> Snap {
        Snap {
            at: START.get().copied().unwrap_or(0),
            kinds: [0; KINDS],
            ticks: [0; KINDS],
            queries: 0,
        }
    }
    fn seconds_to(&self, snapshot: &Snap) -> f64 {
        let tps = TICKS_PER_SECOND.load(Relaxed).max(1) as f64;
        (snapshot.at.saturating_sub(self.at) as f64 / tps).max(1e-3)
    }
}

#[cfg(windows)]
fn exceptions_per_second(snapshot: &Snap, destination: &Snap) -> f64 {
    let sum_result: u64 = (0..KINDS)
        .filter(|&index| index != KIND_REPLACED)
        .map(|index| destination.kinds[index].saturating_sub(snapshot.kinds[index]))
        .sum();
    sum_result as f64 / snapshot.seconds_to(destination)
}

#[cfg(windows)]
static START: std::sync::OnceLock<u64> = std::sync::OnceLock::new();

#[cfg(windows)]
fn patches_line(label: &str, snapshot: &Snap, destination: &Snap) -> String {
    let _ = START.get_or_init(now_ticks);
    let tps = TICKS_PER_SECOND.load(Relaxed).max(1) as f64;
    let seconds = snapshot.seconds_to(destination);
    let chosen_mode =
        |atomic_u8: &AtomicU8| ["off", "report", "1"][usize::from(atomic_u8.load(Relaxed)).min(2)];
    let kinds: Vec<String> = (0..KINDS)
        .filter(|&index| destination.kinds[index] > snapshot.kinds[index])
        .map(|index| {
            format!(
                "{} {:.0}",
                KIND_NAMES[index],
                (destination.kinds[index] - snapshot.kinds[index]) as f64 / seconds
            )
        })
        .collect();
    let ticks: u64 = (0..KINDS)
        .map(|index| destination.ticks[index].saturating_sub(snapshot.ticks[index]))
        .sum();
    let handler = if patches_timing() {
        format!(
            "handler {:.3} ms a second (longest one {:.1} us since the start)",
            ticks as f64 / tps * 1e3 / seconds,
            TICKS_MOST.load(Relaxed) as f64 / tps * 1e6,
        )
    } else {
        "handler time not measured".to_owned()
    };
    let sites = |number: usize, contents: &str| {
        let [visited, able, finished] = SITE_COUNTS[number]
            .each_ref()
            .map(|item| item.load(Relaxed));
        let first = FIRST_PATCHED[number].load(Relaxed);
        format!(
            "{contents} seen {visited} (could be replaced {able}, replaced {finished}{})",
            if first != 0 {
                format!(", first at {first:#x}")
            } else {
                String::new()
            }
        )
    };
    let rejected: Vec<String> = (0..REFUSALS)
        .filter_map(|index| {
            let load_result = REFUSED[index].load(Relaxed);
            (load_result != 0).then(|| format!("{} {load_result}", REFUSAL_NAMES[index]))
        })
        .collect();
    let first_refused: Vec<String> = REFUSED_AT
        .iter()
        .map(|refused_at| refused_at.load(Relaxed))
        .filter(|&item| item != 0)
        .map(|item| {
            format!(
                "{:#x} ({})",
                item & ((1 << 56) - 1),
                REFUSAL_NAMES[((item >> 56) as usize).min(REFUSALS - 1)]
            )
        })
        .collect();
    format!(
        "console instruction patches (VELO_PATCH_CLZERO={}, VELO_PATCH_WAITS={}) {label}: \
         exceptions a second by kind: {}; {handler}; memory queries a second {:.1} (since the start {}); \
         places: {}; {}; refused: {}; first refused: {}; replacement room {:#x}, {} of {} bytes used",
        chosen_mode(&PATCH_CLZERO),
        chosen_mode(&PATCH_WAITS),
        if kinds.is_empty() {
            "none".to_owned()
        } else {
            kinds.join(", ")
        },
        destination.queries.saturating_sub(snapshot.queries) as f64 / seconds,
        destination.queries,
        sites(SITES_ZERO, "zeroing loops"),
        sites(SITES_WAIT, "waits (monitorx/mwaitx)"),
        if rejected.is_empty() {
            "none".to_owned()
        } else {
            rejected.join(", ")
        },
        if first_refused.is_empty() {
            "none".to_owned()
        } else {
            first_refused.join(", ")
        },
        ROOM_AT.load(Relaxed),
        ROOM_USED.load(Relaxed).min(ROOM_LEN),
        ROOM_LEN,
    )
}

#[cfg(test)]
pub(crate) fn test_globals() -> std::sync::MutexGuard<'static, ()> {
    static GLOBALS: std::sync::Mutex<()> = std::sync::Mutex::new(());
    GLOBALS.lock().unwrap_or_else(|error| error.into_inner())
}

#[cfg(test)]
mod patch_tests {
    use super::*;

    const LOOP_39: [u8; 12] = [
        0x0f, 0x01, 0xfc, 0x48, 0x83, 0xc0, 0x40, 0x48, 0x39, 0xd0, 0x72, 0xf4,
    ];
    const LOOP_3B: [u8; 12] = [
        0x0f, 0x01, 0xfc, 0x48, 0x83, 0xc0, 0x40, 0x48, 0x3b, 0xc2, 0x72, 0xf4,
    ];

    fn with_cmp(cmp: [u8; 3]) -> [u8; 12] {
        let mut code = LOOP_39;
        code[7..10].copy_from_slice(&cmp);
        code
    }

    #[test]
    fn cpuid_auto_skips_when_hardware_supports_insn_and_enables_otherwise() {
        assert_eq!(resolve_patch_mode(None, true), OFF);
        assert_eq!(resolve_patch_mode(Some("auto"), true), OFF);
        assert_eq!(resolve_patch_mode(Some("0"), true), OFF);
        assert_eq!(resolve_patch_mode(Some("1"), true), LIVE);
        assert_eq!(resolve_patch_mode(Some("live"), true), LIVE);
        assert_eq!(resolve_patch_mode(Some("report"), true), REPORT);
        assert_eq!(resolve_patch_mode(None, false), LIVE);
        assert_eq!(resolve_patch_mode(Some("auto"), false), LIVE);
        assert_eq!(resolve_patch_mode(Some("0"), false), OFF);
        assert_eq!(resolve_patch_mode(Some("off"), false), OFF);
        assert_eq!(resolve_patch_mode(Some("report"), false), REPORT);
    }

    #[test]
    fn zen_hosts_need_no_handler_and_every_missing_feature_does() {
        let auto = |hw: bool| resolve_patch_mode(None, hw);
        let zen = Host::ALL;
        assert!(!console_handler_needed(
            zen,
            [auto(zen.clzero), auto(zen.mwaitx)]
        ));
        assert!(console_handler_needed(zen, [OFF, LIVE]));
        assert!(console_handler_needed(zen, [REPORT, OFF]));
        let missing: [fn(&mut Host); 6] = [
            |h| h.clzero = false,
            |h| h.mwaitx = false,
            |h| h.sse4a = false,
            |h| h.clwb = false,
            |h| h.rdpid = false,
            |h| h.rdpru = false,
        ];
        for lose in missing {
            let mut host = Host::ALL;
            lose(&mut host);
            assert!(console_handler_needed(host, [OFF, OFF]), "{host:?}");
        }
    }

    #[test]
    fn zeroing_loops_take_both_cmp_encodings_and_refuse_only_fetch_block_crossings() {
        for code in [
            LOOP_39,
            LOOP_3B,
            with_cmp([0x4c, 0x39, 0xc0]),
            with_cmp([0x49, 0x3b, 0xc0]),
        ] {
            for displacement in 0..64u64 {
                let location = 0x1000 + displacement;
                let expected = (displacement % 16 + 5 > 16).then_some(R_CROSSES);
                assert_eq!(
                    clzero_refusal(location, &code),
                    expected,
                    "{code:02x?} at {displacement}"
                );
            }
            let (stub, n) = clzero_stub(0x1000, 0x2000, [code[7], code[8], code[9]]).unwrap();
            assert_eq!(n, 87);
            assert_eq!(&stub[77..80], &code[7..10]);
        }
        assert_eq!(clzero_refusal(0x100b, &LOOP_3B), None);
        assert_eq!(clzero_refusal(0x100c, &LOOP_3B), Some(R_CROSSES));
        for against_itself in [[0x48, 0x39, 0xc0], [0x48, 0x3b, 0xc0]] {
            assert_eq!(
                clzero_refusal(0x1000, &with_cmp(against_itself)),
                Some(R_BYTES)
            );
        }
        for another in [
            [0x48, 0x3b, 0xd0],
            [0x48, 0x39, 0xd1],
            [0x4c, 0x3b, 0xc0],
            [0x49, 0x39, 0xc0],
        ] {
            assert_eq!(
                clzero_refusal(0x1000, &with_cmp(another)),
                Some(R_BYTES),
                "{another:02x?}"
            );
        }
        assert!(jump(0x1000, 0x9000_0000_0000).is_none(), "out of reach");
        assert_eq!(jump(0x1000, 0x1000), Some([0xe9, 0xfb, 0xff, 0xff, 0xff]));
    }

    #[test]
    fn rewritten_words_cover_the_bytes_inside_their_fetch_block() {
        for displacement in 0..64u64 {
            for length in 1..=8u64 {
                let location = 0x7000 + displacement;
                if crosses_block(location, length) {
                    assert!(displacement % 16 + length > 16);
                    continue;
                }
                let data_word = word_for(location);
                assert!(
                    data_word <= location && location + length <= data_word + 8,
                    "{displacement} {length}"
                );
                assert_eq!(data_word & !(CACHE_LINE - 1), location & !(CACHE_LINE - 1));
                let updated = [0xab; 8];
                let patched = with_bytes(
                    0,
                    (location - data_word) as usize,
                    &updated[..length as usize],
                )
                .unwrap();
                for (index, b) in patched.to_le_bytes().iter().enumerate() {
                    let inside = (data_word + index as u64) >= location
                        && (data_word + index as u64) < location + length;
                    assert_eq!(*b, if inside { 0xab } else { 0 });
                }
            }
        }
    }
}

#[cfg(all(test, windows))]
mod exec_tests {
    use super::*;
    use core::arch::x86_64::__m128i;
    use std::array;
    use std::mem;
    use std::ptr;
    use std::sync::OnceLock;
    use windows_sys::Win32::System::Memory::{MEM_RESERVE, VirtualAlloc};

    const ARENA_PAGES: u64 = 16;
    const PAGE_SIZE: u64 = 0x1_0000;
    pub(super) const RET: u8 = 0xc3;
    pub(super) const ARITHMETIC_SET: u64 = 0x202 | ARITHMETIC as u64;
    pub(super) const ARITHMETIC_CLEAR: u64 = 0x202;

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub(super) struct Machine {
        pub(super) xmm: [u128; 16],
        pub(super) gpr: [u64; 9],
        pub(super) flags: u64,
    }

    #[repr(align(16))]
    struct Context(CONTEXT);

    pub(super) struct Random(pub(super) u64);

    impl Random {
        pub(super) fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }
        fn wide(&mut self) -> u128 {
            u128::from(self.next()) << 64 | u128::from(self.next())
        }
        pub(super) fn machine(&mut self, flag_bits: u64) -> Machine {
            Machine {
                xmm: array::from_fn(|_| self.wide()),
                gpr: array::from_fn(|_| self.next()),
                flags: flag_bits,
            }
        }
    }

    fn arena() -> u64 {
        static ARENA: OnceLock<u64> = OnceLock::new();
        *ARENA.get_or_init(|| {
            let base = unsafe {
                VirtualAlloc(
                    ptr::null(),
                    (ARENA_PAGES * PAGE_SIZE) as usize,
                    MEM_COMMIT | MEM_RESERVE,
                    PAGE_EXECUTE_READWRITE,
                )
            } as u64;
            assert_ne!(base, 0);
            let space_left = near(base).expect("room near the test arena");
            ROOM_AT.store(space_left, Relaxed);
            base
        })
    }

    pub(super) fn page(index: u64) -> u64 {
        assert!(index < ARENA_PAGES);
        arena() + index * PAGE_SIZE
    }

    pub(super) fn write(location: u64, raw_bytes: &[u8]) {
        unsafe {
            ptr::copy_nonoverlapping(raw_bytes.as_ptr(), location as *mut u8, raw_bytes.len());
            FlushInstructionCache(GetCurrentProcess(), location as *const _, raw_bytes.len());
        }
    }

    fn read<const N: usize>(location: u64) -> [u8; N] {
        unsafe { (location as *const [u8; N]).read_unaligned() }
    }

    pub(super) fn run(site: u64, machine: &Machine) -> Machine {
        let mut m = *machine;
        let mut x: [__m128i; 16] = unsafe { mem::transmute(m.xmm) };
        unsafe {
            std::arch::asm!(
                "push {flags}",
                "popfq",
                "call {site}",
                "pushfq",
                "pop {flags}",
                site = in(reg) site,
                flags = inout(reg) m.flags,
                inout("xmm0") x[0],
                inout("xmm1") x[1],
                inout("xmm2") x[2],
                inout("xmm3") x[3],
                inout("xmm4") x[4],
                inout("xmm5") x[5],
                inout("xmm6") x[6],
                inout("xmm7") x[7],
                inout("xmm8") x[8],
                inout("xmm9") x[9],
                inout("xmm10") x[10],
                inout("xmm11") x[11],
                inout("xmm12") x[12],
                inout("xmm13") x[13],
                inout("xmm14") x[14],
                inout("xmm15") x[15],
                inout("rax") m.gpr[0],
                inout("rcx") m.gpr[1],
                inout("rdx") m.gpr[2],
                inout("rsi") m.gpr[3],
                inout("rdi") m.gpr[4],
                inout("r8") m.gpr[5],
                inout("r9") m.gpr[6],
                inout("r10") m.gpr[7],
                inout("r11") m.gpr[8],
            );
        }
        m.xmm = unsafe { mem::transmute::<[__m128i; 16], [u128; 16]>(x) };
        m
    }

    fn reference(operation: Op, machine: &Machine) -> Machine {
        let mut this_machine = *machine;
        match operation {
            Op::Extrq { dst: target, field } => {
                let (length, index) = match field {
                    Field::Immediate { len: length, index } => (length, index),
                    Field::Register(source) => field_of(this_machine.xmm[source] as u64),
                };
                this_machine.xmm[target] =
                    u128::from(extrq(this_machine.xmm[target] as u64, length, index));
            }
            Op::Insertq {
                dst: target,
                src: source,
                field,
            } => {
                let s = this_machine.xmm[source];
                let (length, index) = match field {
                    Field::Immediate { len: length, index } => (length, index),
                    Field::Register(_) => field_of((s >> 64) as u64),
                };
                this_machine.xmm[target] = u128::from(insertq(
                    this_machine.xmm[target] as u64,
                    s as u64,
                    length,
                    index,
                ));
            }
            _ => unreachable!(),
        }
        this_machine
    }

    fn decoded(code: &[u8], location: u64) -> Op {
        let mut window = [0x90u8; WINDOW];
        window[..code.len()].copy_from_slice(code);
        let classify_result = classify(&window, location);
        assert_eq!(classify_result.next, location + code.len() as u64);
        classify_result.op.unwrap()
    }

    fn context(location: u64, machine: &Machine) -> Box<Context> {
        let mut ctx = Box::new(Context(unsafe { mem::zeroed() }));
        ctx.0.Rip = location;
        let registers = unsafe { &mut ctx.0.Anonymous.FltSave.XmmRegisters };
        for (register, &v) in registers.iter_mut().zip(&machine.xmm) {
            *register = M128A {
                Low: v as u64,
                High: (v >> 64) as i64,
            };
        }
        ctx
    }

    fn xmm_of(context: &Context) -> [u128; 16] {
        let registers = unsafe { &context.0.Anonymous.FltSave.XmmRegisters };
        array::from_fn(|i| {
            u128::from(registers[i].Low) | u128::from(registers[i].High as u64) << 64
        })
    }

    #[test]
    fn the_harness_sees_a_clobbered_register_or_flag() {
        let _globals = test_globals();
        let site = page(1);
        let begin = Random(7).machine(ARITHMETIC_SET);
        write(site, &[RET]);
        assert_eq!(run(site, &begin), begin, "a bare return changes nothing");
        let clobbers: [&[u8]; 4] = [
            &[0x66, 0x0f, 0xef, 0xff, RET],
            &[0x66, 0x45, 0x0f, 0xef, 0xff, RET],
            &[0x48, 0x83, 0xc0, 0x00, RET],
            &[0x48, 0xff, 0xc1, RET],
        ];
        for code in clobbers {
            write(site, code);
            assert_ne!(run(site, &begin), begin, "{code:02x?}");
        }
    }

    #[test]
    fn rewrites_land_whole_at_every_offset_and_never_across_a_fetch_block() {
        let _globals = test_globals();
        let text_line = page(1) + 0x400;
        let pattern: [u8; 192] = array::from_fn(|i| i as u8 ^ 0x5a);
        for length in [2usize, 3, 5] {
            for displacement in 0..64u64 {
                write(text_line - 64, &pattern);
                let location = text_line + displacement;
                let was: Vec<u8> = read::<8>(location)[..length].to_vec();
                let raw_bytes: Vec<u8> = (0..length).map(|index| 0xe0 + index as u8).collect();
                let wrong: Vec<u8> = was.iter().map(|this_was| this_was ^ 1).collect();
                let rejected = unsafe { rewrite(location, &wrong, &raw_bytes) };
                let result = unsafe { rewrite(location, &was, &raw_bytes) };
                let mut expected = pattern;
                if displacement % 16 + length as u64 > 16 {
                    assert_eq!(rejected, Err(R_CROSSES));
                    assert_eq!(result, Err(R_CROSSES), "{length} at {displacement}");
                } else {
                    assert_eq!(rejected, Err(R_CHANGED));
                    assert_eq!(result, Ok(()), "{length} at {displacement}");
                    let begin = 64 + displacement as usize;
                    expected[begin..begin + length].copy_from_slice(&raw_bytes);
                }
                assert_eq!(
                    read::<192>(text_line - 64),
                    expected,
                    "{length} at {displacement}"
                );
            }
        }
    }

    std::arch::global_asm!(
        ".text",
        ".p2align 4",
        ".globl velo_test_insertq_site",
        "velo_test_insertq_site:",
        ".byte 0xf2, 0x41, 0x0f, 0x78, 0xc1, 0x08, 0x10",
        "ret",
        ".p2align 4",
        ".byte 0x90, 0x90, 0x90, 0x90, 0x90, 0x90, 0x90, 0x90, 0x90, 0x90, 0x90",
        ".globl velo_test_insertq_crossing",
        "velo_test_insertq_crossing:",
        ".byte 0xf2, 0x0f, 0x78, 0xca, 0x08, 0x10",
        "ret",
    );

    unsafe extern "C" {
        fn velo_test_insertq_site();
        fn velo_test_insertq_crossing();
    }

    #[test]
    fn an_insertq_in_image_code_becomes_a_call_to_its_thunk_where_it_first_faults() {
        let _globals = test_globals();
        insertq_thunk::configure();
        let site = velo_test_insertq_site as *const () as u64;
        let insertq = [0xf2, 0x41, 0x0f, 0x78, 0xc1, 0x08, 0x10];
        assert_eq!(read::<7>(site), insertq);
        let operation = decoded(&insertq, site);
        let begin = Random(0x1234_5678).machine(ARITHMETIC_SET);
        let expected = reference(operation, &begin);
        let mut ctx = context(site, &begin);
        assert_eq!(unsafe { emulate(&mut ctx.0) }, -1);
        assert_eq!(ctx.0.Rip, site + 7);
        assert_eq!(xmm_of(&ctx), expected.xmm);
        assert_eq!(read::<1>(site), [0xe8], "a call to the thunk");
        assert_eq!(read::<2>(site + 5), [0x66, 0x90], "a nop over the rest");
        assert_eq!(run(site, &begin), expected);
        let another = Random(99).machine(ARITHMETIC_CLEAR);
        assert_eq!(run(site, &another), reference(operation, &another));
        let mut again = context(site, &begin);
        assert_eq!(
            unsafe { emulate(&mut again.0) },
            -1,
            "a thread that faulted before the call"
        );
        assert_eq!(again.0.Rip, site, "resumes at the call");
        assert_eq!(xmm_of(&again), begin.xmm);

        let crossing = velo_test_insertq_crossing as *const () as u64;
        let raw_bytes = [0xf2, 0x0f, 0x78, 0xca, 0x08, 0x10];
        assert_eq!(crossing % 16, 11);
        let mut ctx = context(crossing, &begin);
        assert_eq!(unsafe { emulate(&mut ctx.0) }, -1);
        assert_eq!(ctx.0.Rip, crossing + 6);
        assert_eq!(
            xmm_of(&ctx),
            reference(decoded(&raw_bytes, crossing), &begin).xmm
        );
        assert_eq!(
            read::<6>(crossing),
            raw_bytes,
            "across 16 bytes it stays emulated"
        );
    }

    #[test]
    fn sse4a_outside_an_image_or_in_register_form_stays_emulated() {
        let _globals = test_globals();
        insertq_thunk::configure();
        let begin = Random(3).machine(ARITHMETIC_SET);
        let base = page(2);
        let forms: [&[u8]; 4] = [
            &[0xf2, 0x41, 0x0f, 0x78, 0xc1, 0x08, 0x10],
            &[0x66, 0x41, 0x0f, 0x78, 0xc1, 0x08, 0x04],
            &[0xf2, 0x45, 0x0f, 0x79, 0xca],
            &[0x66, 0x0f, 0x79, 0xca],
        ];
        for (index, code) in forms.into_iter().enumerate() {
            let site = base + 0x100 * index as u64;
            write(site, code);
            let mut ctx = context(site, &begin);
            assert_eq!(unsafe { emulate(&mut ctx.0) }, -1);
            assert_eq!(ctx.0.Rip, site + code.len() as u64);
            assert_eq!(
                xmm_of(&ctx),
                reference(decoded(code, site), &begin).xmm,
                "{code:02x?}"
            );
            assert_eq!(
                &read::<7>(site)[..code.len()],
                code,
                "{code:02x?} left in place"
            );
        }
    }

    fn zeroing_loop() -> [u8; 12] {
        [
            0x0f, 0x01, 0xfc, 0x48, 0x83, 0xc0, 0x40, 0x48, 0x3b, 0xc2, 0x72, 0xf4,
        ]
    }

    #[test]
    fn a_zeroing_loop_comparing_with_3b_is_replaced_and_its_stub_zeroes_the_same() {
        let _globals = test_globals();
        PATCH_CLZERO.store(LIVE, Relaxed);
        let base = page(3);
        let buffer = page(4);
        let filled = [0xaa_u8; 512];
        let looped: Vec<u8> = [&zeroing_loop()[..], &[RET]].concat();
        let site = base + 0x10b;
        let crossing = base + 0x20c;
        let native_site = base + 0x800;
        write(site, &looped);
        write(crossing, &looped);
        write(native_site, &looped);
        let mut begin = Random(99).machine(ARITHMETIC_CLEAR);
        begin.gpr[0] = buffer;
        begin.gpr[2] = buffer + 256;
        for location in [site, crossing] {
            write(buffer, &filled);
            let mut ctx = context(location, &begin);
            ctx.0.Rax = buffer;
            ctx.0.Rdx = buffer + 256;
            assert_eq!(unsafe { emulate(&mut ctx.0) }, -1);
            assert_eq!(ctx.0.Rip, location + 12);
            assert_eq!(ctx.0.Rax, buffer + 256);
            assert_eq!(read::<256>(buffer), [0; 256]);
        }
        assert_eq!(read::<1>(site), [0xe9], "patched inside its 16 bytes");
        assert_eq!(
            read::<12>(crossing),
            zeroing_loop(),
            "a jump across 16 bytes is refused"
        );
        write(buffer, &filled);
        let patched = run(site, &begin);
        assert_eq!(read::<256>(buffer), [0; 256]);
        assert_eq!(read::<256>(buffer + 256), [0xaa; 256]);
        assert_eq!(patched.gpr[0], buffer + 256);
        if host_features().clzero {
            write(buffer, &filled);
            let native = run(native_site, &begin);
            assert_eq!(patched, native);
            assert_eq!(read::<256>(buffer), [0; 256]);
        }
        PATCH_CLZERO.store(OFF, Relaxed);
    }

    #[test]
    fn a_clwb_inside_its_fetch_block_is_jumped_over_and_one_across_is_left_to_the_caller() {
        let _globals = test_globals();
        let clwb = [0x66, 0x0f, 0xae, 0x30];
        let site = page(5) + 0x107;
        write(site, &[&clwb[..], &[RET]].concat());
        let mut begin = Random(5).machine(ARITHMETIC_SET);
        begin.gpr[0] = page(6);
        let mut ctx = context(site, &begin);
        ctx.0.Rax = page(6);
        assert_eq!(unsafe { emulate(&mut ctx.0) }, -1);
        assert_eq!(ctx.0.Rip, site + 4);
        assert_eq!(read::<4>(site), [0xeb, 0x02, 0xae, 0x30]);
        assert_eq!(run(site, &begin), begin);

        let across = page(5) + 0x20f;
        write(across, &[&clwb[..], &[RET]].concat());
        let mut ctx = context(across, &begin);
        assert_eq!(unsafe { emulate(&mut ctx.0) }, 0);
        assert_eq!(ctx.0.Rip, across);
        assert_eq!(read::<4>(across), clwb);
    }

    #[test]
    fn a_host_with_every_instruction_starts_nothing() {
        let _globals = test_globals();
        let host = host_features();
        println!("host {host:?}");
        let auto = [host.clzero, host.mwaitx].map(|hw| resolve_patch_mode(None, hw));
        assert_eq!(console_handler_needed(host, auto), host != Host::ALL);
        let unset = ["VELO_PATCH_CLZERO", "VELO_PATCH_WAITS"]
            .iter()
            .all(|name| std::env::var_os(name).is_none());
        if host != Host::ALL || !unset || STARTED.load(Relaxed) {
            println!("not a host with every instruction and no overrides; start not exercised");
            return;
        }
        let consumed = ROOM_USED.load(Relaxed);
        let modes = PATCH_MODES.map(|patch_mode| patch_mode.load(Relaxed));
        let summary = patches_start(0);
        assert!(!STARTED.load(Relaxed));
        assert_eq!(ROOM_USED.load(Relaxed), consumed);
        assert_eq!(
            PATCH_MODES.map(|patch_mode| patch_mode.load(Relaxed)),
            modes
        );
        summary();
        assert!(
            !SUMMARISED.load(Relaxed),
            "nothing to summarise when nothing started"
        );
    }
}
