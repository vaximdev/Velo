use super::guides::surfaces;
use super::indirect;
use super::indirect::Count;
use crate::dlss;
use crate::host;
use crate::host::HostList;
use crate::host::QueueFence;
use crate::queue;
use crate::queues::GRAPHICS;
use crate::rrraw;
use crate::rrraw::SIBLING_ABSENT;
use std::array;
use std::collections::VecDeque;
use std::env;
use std::fmt;
use std::mem;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, MutexGuard, OnceLock};
use velo_shader::emit;
use velo_shader::emit::RrRtBlend;

pub const DWELL_PRESENTS: u64 = 120;
pub const SETTLE_TOKENS: u32 = 8;
pub const CONFIRM_FRAMES: u32 = 3;
pub const MIXED_LIMIT: u32 = 32;
pub const SHORT_FALLS: u32 = 3;
pub const DEFAULT_KEEP: u16 = 0x444;
pub const KEEP_BITS: u16 = 0xfff;
const RING: usize = 4;

pub const OPAQUE: u64 = 0xfd83_93c7_f4e0_e3da;
pub const WATER: u64 = 0x0494_59e0_c78e_0d50;
pub const WATER_SSR: u64 = 0x1127_6d0c_8bbe_180a;
pub const CULL: u64 = 0x03e3_e267_83a5_799b;
pub const MATERIAL: u64 = 0xf0c9_1b4d_2578_f5bf;
pub const PROGRAMS: [u64; 5] = [OPAQUE, WATER, WATER_SSR, CULL, MATERIAL];
const EVERY_FRAME: [u64; 2] = [OPAQUE, MATERIAL];

/// The bit of one of the five programs in the row masks: its place in `PROGRAMS`, zero for any other program.
pub const fn program_bit(program: u64) -> u8 {
    let mut index = 0;
    while index < PROGRAMS.len() {
        if PROGRAMS[index] == program {
            return 1 << index;
        }
        index += 1;
    }
    0
}

pub const RESOLVE: u64 = 0x4031_c6c0_5fa7_ec48;
pub const WATER_RESOLVE: u64 = 0x441c_0b39_40dd_fa2d;
pub const ALPHA_RESOLVE: u64 = 0x1069_ceb5_74bc_92ca;
pub const SSR_VARIANT: u64 = 0x7168_dd78_1ca7_efb9;
pub const COMPUTE_TRACE: u64 = 0x6338_1c32_50b2_87fa;
pub const SPATIAL_FILTER: u64 = 0xff6f_df23_ce0b_9048;
pub const STOCK_ONLY: [u64; 6] = [
    0x7188_3e40_620a_567a,
    0x6547_aeee_f562_cc81,
    0xac0a_990d_1e41_00f9,
    0x3499_2f2b_65a7_89a5,
    0x6fad_2980_c277_4c90,
    0xdce0_85c0_7b94_14b6,
];

/// What a compute program means to the raw chain when it dispatches.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    Prepass,
    Cull,
    Resolve,
    Water,
    Alpha,
    StockOnly,
    SsrVariant,
    ComputeTrace,
    ComputeForm,
    Sibling,
}

/// The stock-only list after `+hash` and `-hash` amendments separated by commas; a bare hash adds.
pub fn amend_stock_only(listed: &[u64], amendments: &str) -> Result<Vec<u64>, String> {
    let mut list = listed.to_vec();
    for data_word in amendments
        .split(',')
        .map(str::trim)
        .filter(|data_word| !data_word.is_empty())
    {
        let (remove, digits) = match data_word.strip_prefix('-') {
            Some(digits) => (true, digits),
            None => (false, data_word.strip_prefix('+').unwrap_or(data_word)),
        };
        let digest = (digits.len() == 16)
            .then(|| u64::from_str_radix(digits, 16).ok())
            .flatten()
            .ok_or_else(|| {
                data_word
                    .chars()
                    .filter(char::is_ascii_alphanumeric)
                    .take(17)
                    .collect::<String>()
            })?;
        list.retain(|listed| *listed != digest);
        if !remove {
            list.push(digest);
        }
    }
    Ok(list)
}

pub fn role_in(program: u64, stock_only: &[u64]) -> Option<Role> {
    if stock_only.contains(&program) {
        return Some(Role::StockOnly);
    }
    match program {
        OPAQUE => Some(Role::Prepass),
        CULL => Some(Role::Cull),
        RESOLVE => Some(Role::Resolve),
        WATER_RESOLVE => Some(Role::Water),
        ALPHA_RESOLVE => Some(Role::Alpha),
        SSR_VARIANT => Some(Role::SsrVariant),
        COMPUTE_TRACE => Some(Role::ComputeTrace),
        SPATIAL_FILTER => Some(Role::ComputeForm),
        another if PROGRAMS.contains(&another) => Some(Role::Sibling),
        _ => None,
    }
}

/// How the title drives the raw state on this boot: `Hooks` asks `issue_token` once per frame and obeys it, `Full` asks and
/// stays stock whatever the answer, `Beer` is raw on every frame and never asks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TitleMode {
    Hooks,
    Full,
    Beer,
}

impl TitleMode {
    const ALL: [Self; 3] = [Self::Hooks, Self::Full, Self::Beer];

    /// The hook bits a complete report of this mode carries: both where the title asks per frame, none where it never asks.
    pub const fn hooks(self) -> u8 {
        match self {
            Self::Hooks | Self::Full => ArmReport::ALL_HOOKS,
            Self::Beer => 0,
        }
    }
}

impl fmt::Display for TitleMode {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Hooks => "hooks",
            Self::Full => "full",
            Self::Beer => "beer",
        })
    }
}

/// What the title-state owner checked and placed for a raw boot: one bit per matched site
/// (bit 0 is site 1), one bit per placed hook (bit 0 the frame hook, bit 1 the tracing stub) and the title mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ArmReport {
    pub sites: u8,
    pub hooks: u8,
    pub title: TitleMode,
    pub reason: &'static str,
}

impl ArmReport {
    pub const ALL_SITES: u8 = 0x7f;
    pub const ALL_HOOKS: u8 = 0b11;

    /// Whether every site matched and the placed hooks are exactly those of the title mode.
    pub fn complete(&self) -> bool {
        self.sites == Self::ALL_SITES && self.hooks == self.title.hooks()
    }

    fn bits(self) -> u32 {
        u32::from(self.sites) | u32::from(self.hooks) << 8 | (self.title as u32) << 16
    }

    fn from_bits(bit_pattern: u32) -> Self {
        let title = TitleMode::ALL
            .into_iter()
            .find(|title| *title as u32 == bit_pattern >> 16)
            .unwrap_or(TitleMode::Hooks);
        Self {
            sites: bit_pattern as u8,
            hooks: (bit_pattern >> 8) as u8,
            title,
            reason: "ok",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Off,
    Arm,
    Wanted,
}

pub fn parse_mode(value: Option<&str>) -> Mode {
    match value.map(str::trim) {
        Some("1") => Mode::Wanted,
        Some(contents) if contents.eq_ignore_ascii_case("arm") => Mode::Arm,
        _ => Mode::Off,
    }
}

/// Why a keep mask cannot be used.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeepError {
    NotHex12,
    AllZero,
    NeedsDiagnostics,
}

impl fmt::Display for KeepError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::NotHex12 => "not_12_bit_hex",
            Self::AllZero => "all_zero",
            Self::NeedsDiagnostics => "needs_diagnostics_build",
        })
    }
}

pub fn parse_keep(contents: &str) -> Result<u16, KeepError> {
    let contents = contents.trim();
    let digits = contents
        .strip_prefix("0x")
        .or_else(|| contents.strip_prefix("0X"))
        .unwrap_or(contents);
    if digits.is_empty()
        || digits.len() > 3
        || !digits.bytes().all(|digit| digit.is_ascii_hexdigit())
    {
        return Err(KeepError::NotHex12);
    }
    match u16::from_str_radix(digits, 16) {
        Ok(0) => Err(KeepError::AllZero),
        Ok(bit_mask) => Ok(bit_mask & KEEP_BITS),
        Err(_) => Err(KeepError::NotHex12),
    }
}

/// A deliberate failure for a negative control.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fault {
    Energy,
    Tint,
    Stamp,
    Sibling { prefix: u64, digits: u32 },
}

pub fn parse_fault(contents: &str) -> Option<Fault> {
    match contents.trim() {
        "energy" => Some(Fault::Energy),
        "tint" => Some(Fault::Tint),
        "stamp" => Some(Fault::Stamp),
        another => {
            let hex = another.strip_prefix("sibling:")?;
            let digits = u32::try_from(hex.len())
                .ok()
                .filter(|digits| (1..=16).contains(digits))?;
            let prefix = u64::from_str_radix(hex, 16)
                .ok()
                .filter(|_| hex.bytes().all(|byte| byte.is_ascii_hexdigit()))?;
            Some(Fault::Sibling { prefix, digits })
        }
    }
}

fn faulted(fault: Option<Fault>, digest: u64, result: SiblingResult) -> SiblingResult {
    match fault {
        Some(Fault::Sibling { prefix, digits }) if digest >> (64 - 4 * digits) == prefix => {
            Err(Refusal::Fault)
        }
        _ => result,
    }
}

pub fn parse_guides(contents: &str) -> Option<bool> {
    match contents.trim().to_ascii_lowercase().as_str() {
        "surfaces" => Some(true),
        "off" | "none" | "0" | "false" => Some(false),
        _ => None,
    }
}

pub fn parse_switch(contents: &str) -> Option<bool> {
    match contents.trim() {
        "1" => Some(true),
        "0" => Some(false),
        _ => None,
    }
}

/// The per-frame settings every raw consumer reads from the token, so one frame never mixes two.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Knobs {
    pub keep: u16,
    pub guides: bool,
    pub specmv: bool,
}

impl Knobs {
    pub const BOOT: Self = Self {
        keep: DEFAULT_KEEP,
        guides: true,
        specmv: false,
    };

    pub fn from_env(
        diagnostics: bool,
        keep: Option<&str>,
        guides: Option<&str>,
        specmv: Option<&str>,
    ) -> (Self, Option<KeepError>) {
        use super::guides::surfaces::{GuidePolicy, boot_guide_policy};

        let requested = keep.map(parse_keep);
        let guides = boot_guide_policy(true, guides) == GuidePolicy::Surfaces;
        if !diagnostics {
            let rejected = match requested {
                Some(Ok(bit_mask)) if bit_mask != Self::BOOT.keep => {
                    Some(KeepError::NeedsDiagnostics)
                }
                Some(Err(reason)) => Some(reason),
                _ => None,
            };
            return (
                Self {
                    guides,
                    ..Self::BOOT
                },
                rejected,
            );
        }
        let knobs = Self {
            keep: requested.and_then(Result::ok).unwrap_or(Self::BOOT.keep),
            guides,
            specmv: specmv.and_then(parse_switch).unwrap_or(Self::BOOT.specmv),
        };
        (knobs, requested.and_then(Result::err))
    }

    /// Without diagnostics, a live request may only repeat the boot settings.
    fn selectable(self, diagnostics: bool, request: Request) -> bool {
        diagnostics
            || (request.keep.is_none_or(|keep| keep == self.keep)
                && request.guides.is_none_or(|guides| guides == self.guides)
                && request.specmv.is_none_or(|specmv| specmv == self.specmv))
    }
}

/// One hot-swap request for the raw chain, staged whole; `None` leaves a setting as it is.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Request {
    pub wanted: Option<bool>,
    pub keep: Option<u16>,
    pub guides: Option<bool>,
    pub specmv: Option<bool>,
}

impl Request {
    fn over(self, earlier: Self) -> Self {
        Self {
            wanted: self.wanted.or(earlier.wanted),
            keep: self.keep.or(earlier.keep),
            guides: self.guides.or(earlier.guides),
            specmv: self.specmv.or(earlier.specmv),
        }
    }
}

/// Why a hot-swap request for the raw chain was refused whole.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StageRefusal {
    NotArmed,
    Diagnostics,
    TitleFull,
    TitleBeer,
}

impl fmt::Display for StageRefusal {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::NotArmed => "not_armed",
            Self::Diagnostics => "diagnostics",
            Self::TitleFull => "title_full",
            Self::TitleBeer => "title_beer",
        })
    }
}

/// The stock-or-raw decision for one title frame, keyed by the title's reflection frame counter.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Token {
    pub title_frame: u32,
    pub serial: u16,
    pub raw: bool,
    pub issued: bool,
    pub knobs: Knobs,
}

impl Token {
    pub const STOCK: Self = Self {
        title_frame: 0,
        serial: 0,
        raw: false,
        issued: false,
        knobs: Knobs {
            keep: 0,
            guides: false,
            specmv: false,
        },
    };

    pub fn pack(self) -> u64 {
        u64::from(self.title_frame)
            | u64::from(self.serial) << 32
            | u64::from(self.knobs.keep & KEEP_BITS) << 48
            | u64::from(self.knobs.guides) << 60
            | u64::from(self.knobs.specmv) << 61
            | u64::from(self.raw) << 62
            | u64::from(self.issued) << 63
    }

    pub fn unpack(data_word: u64) -> Self {
        Self {
            title_frame: data_word as u32,
            serial: (data_word >> 32) as u16,
            raw: data_word >> 62 & 1 == 1,
            issued: data_word >> 63 == 1,
            knobs: Knobs {
                keep: (data_word >> 48) as u16 & KEEP_BITS,
                guides: data_word >> 60 & 1 == 1,
                specmv: data_word >> 61 & 1 == 1,
            },
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HostPass {
    Energy,
    Water,
    Alpha,
    Distance,
}

impl HostPass {
    pub const ALL: [Self; 4] = [Self::Energy, Self::Water, Self::Alpha, Self::Distance];

    pub fn name(self) -> &'static str {
        match self {
            Self::Energy => "energy",
            Self::Water => "water",
            Self::Alpha => "alpha",
            Self::Distance => "distance",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    CachedOnly,
    Abi(&'static str),
    NoDxil,
    PsoRefused,
    BoundOther,
    SameAsStock,
    NoSlot,
    Fault,
}

impl fmt::Display for Refusal {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::CachedOnly => formatter.write_str("cached_only"),
            Self::Abi(field) => write!(formatter, "abi:{field}"),
            Self::NoDxil => formatter.write_str("no_dxil"),
            Self::PsoRefused => formatter.write_str("pso_refused"),
            Self::BoundOther => formatter.write_str("bound_other"),
            Self::SameAsStock => formatter.write_str("same_as_stock"),
            Self::NoSlot => formatter.write_str("no_slot"),
            Self::Fault => formatter.write_str("fault"),
        }
    }
}

pub type SiblingResult = Result<(), Refusal>;

struct Shown(SiblingResult);

impl fmt::Display for Shown {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.0 {
            Ok(()) => formatter.write_str("ok"),
            Err(refusal) => refusal.fmt(formatter),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Taint {
    TokenMismatch,
    TitleDisobeyed,
    Stamp,
    SsrVariant,
    Binding,
    Unverified,
    Unevaluated,
    Split,
    Refused(&'static str),
}

impl fmt::Display for Taint {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TokenMismatch => formatter.write_str("token_mismatch"),
            Self::TitleDisobeyed => formatter.write_str("title_disobeyed"),
            Self::Stamp => formatter.write_str("stamp"),
            Self::SsrVariant => formatter.write_str("ssr_variant"),
            Self::Binding => formatter.write_str("binding"),
            Self::Unverified => formatter.write_str("unverified"),
            Self::Unevaluated => formatter.write_str("unevaluated"),
            Self::Split => formatter.write_str("split"),
            Self::Refused(reason) => reason
                .chars()
                .map(|character| {
                    if character.is_ascii_alphanumeric() {
                        character
                    } else {
                        '_'
                    }
                })
                .try_for_each(|c| fmt::Write::write_char(formatter, c)),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Piece {
    HostPso(HostPass),
    Sibling(u64, Refusal),
    Keep(u16, Refusal),
    OwnCompactionOff,
    Unconfirmed,
    Refusing(Taint),
}

impl fmt::Display for Piece {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::HostPso(pass) => write!(formatter, "host_pso:{}", pass.name()),
            Self::Sibling(digest, refusal) => write!(formatter, "sibling:{digest:016x}:{refusal}"),
            Self::Keep(bit_mask, refusal) => write!(formatter, "keep:{bit_mask:03x}:{refusal}"),
            Self::OwnCompactionOff => formatter.write_str("own_compaction_off"),
            Self::Unconfirmed => formatter.write_str("unconfirmed"),
            Self::Refusing(taint) => write!(formatter, "refusing:{taint}"),
        }
    }
}

/// Why a token is stock; `None` on a raw token.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reason {
    None,
    NotArmed,
    NotWanted,
    SiblingPending,
    NotReady(Piece),
    RrBroken,
    RrNotDenoising,
    RrRefused,
    StampPending,
    Tainted(Taint),
    Dwell,
    Confirming,
}

impl Reason {
    fn automatic(self) -> bool {
        matches!(
            self,
            Self::NotReady(_)
                | Self::RrBroken
                | Self::RrNotDenoising
                | Self::RrRefused
                | Self::Tainted(_)
        )
    }
}

impl fmt::Display for Reason {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::None => formatter.write_str("none"),
            Self::NotArmed => formatter.write_str("not_armed"),
            Self::NotWanted => formatter.write_str("not_wanted"),
            Self::SiblingPending => formatter.write_str("sibling_pending"),
            Self::NotReady(piece) => write!(formatter, "not_ready:{piece}"),
            Self::RrBroken => formatter.write_str("rr_broken"),
            Self::RrNotDenoising => formatter.write_str("rr_not_denoising"),
            Self::RrRefused => formatter.write_str("rr_refused"),
            Self::StampPending => formatter.write_str("stamp_pending"),
            Self::Tainted(taint) => write!(formatter, "tainted:{taint}"),
            Self::Dwell => formatter.write_str("dwell"),
            Self::Confirming => formatter.write_str("confirming"),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Ledger {
    host: [Option<bool>; 4],
    siblings: [Option<SiblingResult>; 5],
    keeps: Vec<(u16, SiblingResult)>,
    refused: Option<Piece>,
}

impl Ledger {
    const fn new() -> Self {
        Self {
            host: [None; 4],
            siblings: [None; 5],
            keeps: Vec::new(),
            refused: None,
        }
    }

    fn host(&mut self, pass: HostPass, created: bool) {
        self.host[pass as usize] = Some(created);
        if !created {
            self.refused.get_or_insert(Piece::HostPso(pass));
        }
    }

    fn unavailable(&mut self, piece: Piece) {
        self.refused = Some(piece);
    }

    fn retry(&mut self) -> bool {
        let retried = matches!(self.refused, Some(Piece::Unconfirmed | Piece::Refusing(_)));
        if retried {
            self.refused = None;
        }
        retried
    }

    fn sibling(&mut self, digest: u64, keep: u16, boot_keep: u16, result: SiblingResult) {
        if digest == CULL {
            match self
                .keeps
                .iter_mut()
                .find(|(bit_mask, _)| *bit_mask == keep)
            {
                Some((_, retained)) => *retained = retained.and(result),
                None => self.keeps.push((keep, result)),
            }
            if let (true, Err(refusal)) = (keep == boot_keep, result) {
                self.refused.get_or_insert(Piece::Sibling(digest, refusal));
            }
            return;
        }
        let Some(index) = PROGRAMS.iter().position(|program| *program == digest) else {
            return;
        };
        let retained = &mut self.siblings[index];
        *retained = Some(retained.unwrap_or(Ok(())).and(result));
        if let Err(refusal) = result {
            self.refused.get_or_insert(Piece::Sibling(digest, refusal));
        }
    }

    fn keep(&self, keep: u16) -> Option<SiblingResult> {
        self.keeps
            .iter()
            .find(|(bit_mask, _)| *bit_mask == keep)
            .map(|(_, result)| *result)
    }

    fn readiness(&self, keep: u16) -> Reason {
        if let Some(piece) = self.refused {
            return Reason::NotReady(piece);
        }
        if let Some(pass) = HostPass::ALL
            .into_iter()
            .find(|pass| self.host[*pass as usize] != Some(true))
        {
            return Reason::NotReady(Piece::HostPso(pass));
        }
        match self.keep(keep) {
            Some(Ok(())) => {}
            Some(Err(refusal)) => return Reason::NotReady(Piece::Keep(keep, refusal)),
            None => return Reason::SiblingPending,
        }
        let created = |digest: u64| {
            PROGRAMS
                .iter()
                .position(|program| *program == digest)
                .and_then(|index| self.siblings[index])
                == Some(Ok(()))
        };
        if EVERY_FRAME.into_iter().all(created) {
            Reason::None
        } else {
            Reason::SiblingPending
        }
    }

    fn siblings_made(&self, keep: u16) -> u32 {
        let others = self
            .siblings
            .iter()
            .filter(|retained| **retained == Some(Ok(())))
            .count() as u32;
        others + u32::from(self.keep(keep) == Some(Ok(())))
    }

    fn host_made(&self) -> u32 {
        self.host
            .iter()
            .filter(|created| **created == Some(true))
            .count() as u32
    }
}

/// What the title thread samples once per token.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Inputs {
    pub presents: u64,
    pub rr_denoising: bool,
    pub rr_broken: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TokenCheck {
    Match,
    Lagged,
    Mismatch,
}

/// What one upscaler evaluate needs from the chain and owes it back.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Eval {
    pub raw: bool,
    pub reset: bool,
}

impl Eval {
    pub const STOCK: Self = Self {
        raw: false,
        reset: false,
    };
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counters {
    pub raw_tokens: u64,
    pub stock_tokens: u64,
    pub transitions: u64,
    pub falls: u64,
    pub tainted_frames: u64,
    pub token_mismatches: u64,
    pub token_lags: u64,
    pub raw_frames_without_rr: u64,
    pub own_resets: u64,
    pub mixed_frames: u64,
    pub compute_form_frames: u64,
    pub dither_splits: u64,
    pub dither_transition_splits: u64,
    pub dither_value_misses: u64,
    pub dither_keyed: u64,
    pub dither_guessed: u64,
    /// Where the newest token stood at dither time against the token of the prepass that followed: one behind, same, one ahead, two ahead, anything else.
    pub dither_lead: [u64; 5],
    pub unreadable_binds: u64,
    /// Frames a boot whose title holds the raw state bound stock, each one a shown mix.
    pub held_title_stock_frames: u64,
}

impl Counters {
    pub const ZERO: Self = Self {
        raw_tokens: 0,
        stock_tokens: 0,
        transitions: 0,
        falls: 0,
        tainted_frames: 0,
        token_mismatches: 0,
        token_lags: 0,
        raw_frames_without_rr: 0,
        own_resets: 0,
        mixed_frames: 0,
        compute_form_frames: 0,
        dither_splits: 0,
        dither_transition_splits: 0,
        dither_value_misses: 0,
        dither_keyed: 0,
        dither_guessed: 0,
        dither_lead: [0; 5],
        unreadable_binds: 0,
        held_title_stock_frames: 0,
    };
}

/// What the render path saw of one title frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sight {
    Prepass,
    Resolve,
    StockOnly,
    SsrVariant,
    PartialTrace,
    ComputeForm,
    Blocked,
    Sibling,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Seen {
    prepass: bool,
    resolve: bool,
    stock_only: bool,
    partial: bool,
    compute_form: bool,
    blocked: bool,
    evaluated: bool,
    judged: bool,
    programs: u8,
    siblings: u8,
    epoch: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Dither {
    token: Token,
    newest: u16,
    transition: bool,
    by_value: bool,
    sibling: bool,
}

impl Seen {
    const fn new(epoch: u64) -> Self {
        Self {
            prepass: false,
            resolve: false,
            stock_only: false,
            partial: false,
            compute_form: false,
            blocked: false,
            evaluated: false,
            judged: false,
            programs: 0,
            siblings: 0,
            epoch,
        }
    }

    fn any(self) -> bool {
        self.prepass
            || self.resolve
            || self.stock_only
            || self.partial
            || self.compute_form
            || self.blocked
    }

    fn clean(self) -> bool {
        self.prepass && self.resolve && !self.stock_only && !self.partial && !self.blocked
    }
}

/// The app-frame sequence is independent of title counters and generated presents.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct BootFrame {
    pub generation: u64,
    pub sequence: u64,
    pub id: u64,
    pub token: Token,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct BeerPasses {
    programs: u8,
    siblings: u8,
    rays: bool,
    energy: u32,
    layers: u32,
    layer_attempts: u32,
}

impl BeerPasses {
    fn ready(self) -> bool {
        self.energy == 1
            && EVERY_FRAME
                .into_iter()
                .all(|program| self.siblings & program_bit(program) != 0)
    }

    fn note(&mut self, note: BootNote) -> Option<Taint> {
        match note {
            BootNote::Dispatch { program, sibling } => {
                let bit = program_bit(program);
                self.programs |= bit;
                if !sibling {
                    return Some(Taint::Refused(SIBLING_ABSENT));
                }
                self.siblings |= bit;
            }
            BootNote::Producer(Producer::Rays) => self.rays = true,
            BootNote::Producer(Producer::Energy) if self.rays => self.energy += 1,
            BootNote::Producer(Producer::Energy) => {
                return Some(Taint::Refused(
                    "opaque ray words did not submit before the energy resolve",
                ));
            }
            BootNote::Producer(Producer::Layer { recorded }) => {
                self.layer_attempts += 1;
                self.layers += u32::from(recorded);
            }
        }
        None
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct BeerWork {
    frame: BootFrame,
    recorded: BeerPasses,
    completed: BeerPasses,
    hit: bool,
    reconstructed: bool,
    stamp: Option<bool>,
    stamp_logged: Option<(bool, bool, u32, u32)>,
    pending_reports: usize,
    failure: Option<Taint>,
}

impl BeerWork {
    fn evaluated(self) -> bool {
        self.hit && self.reconstructed && self.failure.is_none()
    }

    fn raw(self) -> bool {
        self.evaluated()
            && self.completed.ready()
            && self.stamp == Some(true)
            && self.pending_reports == 0
    }

    fn present_row(self) -> Row {
        let engaged = self.raw();
        let prepared = if self.pending_reports == 0 {
            self.completed.ready()
        } else {
            self.recorded.ready()
        };
        let reason = if let Some(failure) = self.failure {
            Reason::Tainted(failure)
        } else if engaged {
            Reason::None
        } else if self.evaluated() && prepared && self.stamp != Some(false) {
            Reason::StampPending
        } else {
            Reason::RrRefused
        };
        Row {
            token: self.frame.token.raw,
            reason,
            programs_seen: self.recorded.programs,
            siblings_mask: self.recorded.siblings,
            siblings_bound: self.recorded.siblings.count_ones(),
            energy_dispatches: self.recorded.energy,
            layer_dispatches: self.recorded.layers,
            hit_bound: self.hit,
            stamp_mismatch: u32::from(self.stamp == Some(false)),
            frames_without_rr: u32::from(!self.reconstructed),
            engaged,
            tainted: u32::from(self.failure.is_some()),
            taint: self.failure,
            ..Row::UNARMED
        }
    }

    fn layer_counts(&self) -> (u32, u32) {
        (self.completed.layers, self.completed.layer_attempts)
    }

    fn log_stamp_verdict(&mut self) {
        if let Some(matched) = self.stamp
            && self.pending_reports == 0
        {
            let raw = self.raw();
            let (layers_ok, layers_attempted) = self.layer_counts();
            let verdict = (matched, raw, layers_ok, layers_attempted);
            if self.stamp_logged.replace(verdict) == Some(verdict) {
                return;
            }
            tracing::info!(
                frame = self.frame.sequence,
                generation = self.frame.generation,
                serial = self.frame.id,
                matched,
                raw,
                energy = self.completed.energy,
                layers_ok,
                layers_attempted,
                hit = self.hit,
                reconstructed = self.reconstructed,
                siblings = self.completed.siblings,
                "VELO_RR_RAW_STAMP_VERDICT"
            );
        }
    }
}

struct Beer {
    generation: u64,
    next_id: u64,
    reset_pending: bool,
    frames: VecDeque<BeerWork>,
    reports: VecDeque<BootReport>,
}

struct BootReport {
    frame: BootFrame,
    note: BootNote,
    count: Option<(QueueFence, Count)>,
}

#[derive(Clone, Copy)]
pub(crate) enum BootNote {
    Dispatch { program: u64, sibling: bool },
    Producer(Producer),
}

impl Beer {
    const fn new() -> Self {
        Self {
            generation: 1,
            next_id: 0,
            reset_pending: true,
            frames: VecDeque::new(),
            reports: VecDeque::new(),
        }
    }

    fn frame(&mut self, sequence: u64, knobs: Knobs) -> BootFrame {
        self.frame_in(self.generation, sequence, knobs)
    }

    fn frame_in(&mut self, generation: u64, sequence: u64, knobs: Knobs) -> BootFrame {
        if let Some(workload) = self.frames.iter().rev().find(|workload| {
            workload.frame.sequence == sequence && workload.frame.generation == generation
        }) {
            return workload.frame;
        }
        self.next_id += 1;
        let token = Token {
            title_frame: sequence as u32,
            serial: self.next_id as u16,
            raw: true,
            issued: true,
            knobs,
        };
        let frame = BootFrame {
            generation,
            sequence,
            id: self.next_id,
            token,
        };
        self.frames
            .retain(|workload| workload.frame.sequence.saturating_add(64) >= sequence);
        self.frames.push_back(BeerWork {
            frame,
            recorded: BeerPasses::default(),
            completed: BeerPasses::default(),
            hit: false,
            reconstructed: false,
            stamp: None,
            stamp_logged: None,
            pending_reports: 0,
            failure: None,
        });
        frame
    }

    fn poll_reports(&mut self) {
        while let Some(following) = self.reports.front() {
            let ran = match &following.count {
                Some((fence, total)) => {
                    if host::capture_completed(fence.queue) < fence.value {
                        break;
                    }
                    total.nonempty()
                }
                None => Some(true),
            };
            let summary = self.reports.pop_front().unwrap();
            let Some(workload) = self.work(summary.frame) else {
                continue;
            };
            workload.pending_reports -= 1;
            if ran.is_none() {
                workload
                    .failure
                    .get_or_insert(Taint::Refused("the raw indirect count readback failed"));
            }
            if ran == Some(true)
                && let Some(failure) = workload.completed.note(summary.note)
            {
                workload.failure.get_or_insert(failure);
            }
            workload.log_stamp_verdict();
        }
    }

    fn completed_stamp(&mut self, identifier: u64, matched: bool) -> Option<&mut BeerWork> {
        let workload = self
            .frames
            .iter_mut()
            .find(|workload| workload.frame.id == identifier)?;
        workload.stamp = Some(workload.stamp.unwrap_or(true) && matched);
        if !matched {
            workload.failure.get_or_insert(Taint::Stamp);
        }
        Some(workload)
    }

    fn work(&mut self, frame: BootFrame) -> Option<&mut BeerWork> {
        self.frames
            .iter_mut()
            .find(|workload| workload.frame == frame)
    }
}

static BEER: Mutex<Beer> = Mutex::new(Beer::new());

fn beer() -> MutexGuard<'static, Beer> {
    BEER.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

pub(crate) fn boot_mode() -> bool {
    BEER_BOOT.load(Relaxed)
}

pub(crate) fn boot_surfaces() -> bool {
    boot_mode() && boot_knobs().guides
}

pub(crate) fn boot_frame() -> Option<BootFrame> {
    boot_mode().then(|| beer().frame(queue::presented() + 1, boot_knobs()))
}

pub(crate) fn boot_generation() -> u64 {
    beer().generation
}

pub(crate) fn reset_boot_generation() {
    if boot_mode() {
        let mut beer = beer();
        beer.generation += 1;
        beer.reset_pending = true;
        surfaces::clear();
    }
}

pub(crate) fn boot_eval_reset() -> bool {
    mem::take(&mut beer().reset_pending)
}

fn submitted_boot_frame(beer: &mut Beer, frame: BootFrame) -> BootFrame {
    beer.frame_in(frame.generation, queue::presented() + 1, frame.token.knobs)
}

#[derive(Clone, Copy)]
pub(crate) enum Producer {
    Rays,
    Energy,
    Layer { recorded: bool },
}

/// Credit native work in submission order. A GPU-driven count contributes only
/// after its fence completes and the exact count proves work was dispatched.
pub(crate) fn boot_note(host_list: &HostList, frame: BootFrame, note: BootNote) {
    let total = indirect::condition();
    host_list.after_signal(move |fence| {
        if fence.queue != GRAPHICS || fence.value == u64::MAX {
            return;
        }
        let mut beer = beer();
        let frame = submitted_boot_frame(&mut beer, frame);
        if let Some(workload) = beer.work(frame) {
            let _ = workload.recorded.note(note);
            workload.pending_reports += 1;
            beer.reports.push_back(BootReport {
                frame,
                note,
                count: total.map(|total| (fence, total)),
            });
            beer.poll_reports();
        }
    });
}

pub(crate) fn boot_producer(host_list: &HostList, frame: BootFrame, producer: Producer) {
    boot_note(host_list, frame, BootNote::Producer(producer));
}

pub(crate) fn poll_boot_reports() {
    if boot_mode() {
        beer().poll_reports();
    }
}

pub(crate) fn boot_refused(frame: BootFrame, reason: &'static str) {
    if let Some(workload) = beer().work(frame) {
        workload.failure.get_or_insert(Taint::Refused(reason));
    }
}

pub(crate) fn boot_evaluated(frame: BootFrame, hit: bool, reconstructed: bool, submitted: bool) {
    let mut beer = beer();
    let frame = if submitted {
        submitted_boot_frame(&mut beer, frame)
    } else {
        frame
    };
    if let Some(workload) = beer.work(frame) {
        workload.hit = hit;
        workload.reconstructed = reconstructed;
    }
    if !(hit && reconstructed) && frame.generation == beer.generation {
        beer.reset_pending = true;
    }
}

pub(crate) fn stamp_serial(serial: u16) -> u64 {
    if boot_mode()
        && let Some(workload) = beer()
            .frames
            .iter()
            .rev()
            .find(|workload| workload.frame.token.serial == serial)
    {
        return workload.frame.id;
    }
    u64::from(serial)
}

/// The recorded evaluate may have started before the previous present. Associate
/// the stamp readback with the app frame the command list actually entered.
pub(crate) fn submitted_stamp_serial(serial: u64) -> u64 {
    if boot_mode() {
        let mut beer = beer();
        if let Some(frame) = beer
            .frames
            .iter()
            .find(|workload| workload.frame.id == serial)
            .map(|workload| workload.frame)
        {
            return submitted_boot_frame(&mut beer, frame).id;
        }
    }
    serial
}

pub(crate) fn stamped(serial: u64, matched: bool) {
    if boot_mode() {
        let mut beer = beer();
        if let Some(workload) = beer.completed_stamp(serial, matched) {
            // The original present may already have logged while its fence was pending.
            workload.log_stamp_verdict();
        }
        return;
    }
    if matched {
        return;
    }
    let serial = serial as u16;
    let mut chain = chain();
    let slot = usize::from(serial) % RING;
    if !chain.ring[slot].raw || chain.ring[slot].serial != serial {
        return;
    }
    chain.seen[slot].blocked = true;
    if chain.shown_token == Some(chain.ring[slot]) {
        chain.shown = Some((false, Reason::Tainted(Taint::Stamp)));
    }
    let tainted = chain.current.serial == serial && chain.taint(Taint::Stamp);
    drop(chain);
    count_taint(Taint::Stamp, tainted);
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Chain {
    armed: bool,
    title: TitleMode,
    diagnostics: bool,
    staged: Option<Request>,
    wanted: bool,
    knobs: Knobs,
    boot_keep: u16,
    keep_asked: Option<u16>,
    keep_refused: Option<(u16, Refusal)>,
    ledger: Ledger,
    broken: bool,
    dwell_until: Option<u64>,
    fall_pending: Option<Reason>,
    ring: [Token; RING],
    seen: [Seen; RING],
    judged: Option<Taint>,
    asked: bool,
    epoch: u64,
    clean_run: u32,
    mixed_run: u32,
    raw_run: u32,
    short_falls: u32,
    confirm: u32,
    serial: u16,
    frame: u64,
    current: Token,
    reason: Reason,
    last_reason: Reason,
    streak: u32,
    reset_pending: bool,
    reset_in_eval: bool,
    evaluating: Option<u16>,
    shown: Option<(bool, Reason)>,
    shown_token: Option<Token>,
    dither: Option<Dither>,
    dither_by_guess: bool,
    consumed: Option<Token>,
    prepass_frame: u64,
    resolved_frame: u64,
    frame_tainted: bool,
    falls: Vec<(Reason, u64)>,
    counters: Counters,
}

impl Chain {
    const fn new() -> Self {
        Self {
            armed: false,
            title: TitleMode::Hooks,
            diagnostics: cfg!(feature = "diagnostics"),
            staged: None,
            wanted: false,
            knobs: Knobs::BOOT,
            boot_keep: DEFAULT_KEEP,
            keep_asked: None,
            keep_refused: None,
            ledger: Ledger::new(),
            broken: false,
            dwell_until: None,
            fall_pending: None,
            ring: [Token::STOCK; RING],
            seen: [Seen::new(0); RING],
            judged: None,
            asked: false,
            epoch: 0,
            clean_run: 0,
            mixed_run: 0,
            raw_run: 0,
            short_falls: 0,
            confirm: CONFIRM_FRAMES,
            serial: 0,
            frame: 0,
            current: Token::STOCK,
            reason: Reason::NotArmed,
            last_reason: Reason::NotArmed,
            streak: 0,
            reset_pending: false,
            reset_in_eval: false,
            evaluating: None,
            shown: None,
            shown_token: None,
            dither: None,
            dither_by_guess: false,
            consumed: None,
            prepass_frame: 0,
            resolved_frame: 0,
            frame_tainted: false,
            falls: Vec::new(),
            counters: Counters::ZERO,
        }
    }

    fn arm(&mut self, armed: bool, desired: bool, knobs: Knobs) {
        self.armed = armed;
        self.wanted = armed && desired;
        self.knobs = knobs;
        self.boot_keep = knobs.keep;
        self.reason = if armed {
            Reason::NotWanted
        } else {
            Reason::NotArmed
        };
        self.last_reason = self.reason;
    }

    fn stage(&mut self, request: Request) -> Result<(), StageRefusal> {
        if let Some(refusal) = self.probe().refusal(request) {
            return Err(refusal);
        }
        if let Some(keep) = request.keep {
            self.keep_refused = None;
            self.keep_asked = (self.knobs.keep != keep).then_some(keep);
        }
        self.staged = Some(self.staged.map_or(request, |earlier| request.over(earlier)));
        Ok(())
    }

    fn publish(&mut self) {
        let Some(request) = self.staged else {
            return;
        };
        if let Some(keep) = request.keep.filter(|keep| *keep != self.knobs.keep) {
            match self.ledger.keep(keep) {
                None => return,
                Some(Err(refusal)) => {
                    self.keep_refused = Some((keep, refusal));
                    self.keep_asked = None;
                    self.staged = None;
                    return;
                }
                Some(Ok(())) => self.knobs.keep = keep,
            }
        }
        self.keep_asked = None;
        self.staged = None;
        self.knobs.guides = request.guides.unwrap_or(self.knobs.guides);
        self.knobs.specmv = request.specmv.unwrap_or(self.knobs.specmv);
        if let Some(desired) = request.wanted {
            self.set_wanted(desired).ok();
        }
    }

    fn standing(&mut self, inputs: Inputs) -> Reason {
        if !self.armed {
            return Reason::NotArmed;
        }
        if !self.wanted {
            return Reason::NotWanted;
        }
        let readiness = self.ledger.readiness(self.knobs.keep);
        if readiness != Reason::None {
            return readiness;
        }
        if self.broken {
            return Reason::RrBroken;
        }
        if !inputs.rr_denoising {
            return Reason::RrNotDenoising;
        }
        self.fall_pending.take().unwrap_or(Reason::None)
    }

    fn decide(&mut self, inputs: Inputs) -> Reason {
        self.broken |= inputs.rr_broken;
        let standing = self.standing(inputs);
        if standing == Reason::NotWanted || standing == Reason::NotArmed {
            self.dwell_until = None;
            self.fall_pending = None;
            return standing;
        }
        if standing.automatic() && (self.asked || self.dwell_until.is_some()) {
            self.dwell_until = Some(inputs.presents + DWELL_PRESENTS);
        }
        if standing != Reason::None {
            return standing;
        }
        match self.dwell_until {
            Some(until) if inputs.presents < until => Reason::Dwell,
            _ => {
                self.dwell_until = None;
                Reason::None
            }
        }
    }

    fn count_fall(&mut self, cause: Reason) {
        self.counters.falls += 1;
        if let Reason::Tainted(taint) = cause {
            self.short_falls = if self.raw_run < SETTLE_TOKENS {
                self.short_falls + 1
            } else {
                1
            };
            if self.short_falls >= SHORT_FALLS {
                self.ledger.unavailable(Piece::Refusing(taint));
            }
        }
        match self.falls.iter_mut().find(|(reason, _)| *reason == cause) {
            Some((_, total)) => *total += 1,
            None => self.falls.push((cause, 1)),
        }
    }

    fn judge(&mut self, slot: usize) {
        let (token, visited) = (self.ring[slot], self.seen[slot]);
        if !token.issued || visited.judged {
            return;
        }
        self.seen[slot].judged = true;
        if !visited.any() {
            return;
        }
        if !visited.clean() {
            self.counters.mixed_frames += 1;
        }
        if visited.clean() && visited.compute_form {
            self.counters.compute_form_frames += 1;
        }
        if token.raw {
            let taint = match visited {
                _ if visited.clean() && visited.evaluated => return,
                _ if visited.clean() => Taint::Unevaluated,
                Seen {
                    resolve: true,
                    prepass: false,
                    stock_only: false,
                    partial: false,
                    ..
                } => Taint::Unverified,
                _ => Taint::TitleDisobeyed,
            };
            if self.taint(taint) {
                self.judged = Some(taint);
            }
        } else if self.asked && visited.epoch == self.epoch {
            self.clean_run = if visited.clean() {
                self.clean_run.saturating_add(1)
            } else {
                0
            };
            self.mixed_run = if visited.clean() {
                0
            } else {
                self.mixed_run + 1
            };
            if self.mixed_run >= MIXED_LIMIT {
                self.ledger.unavailable(Piece::Unconfirmed);
            }
        }
    }

    fn slot_of(&self, observed: u32) -> Option<usize> {
        (0..RING)
            .filter(|slot| self.ring[*slot].issued && self.ring[*slot].title_frame == observed)
            .min_by_key(|slot| self.serial.wrapping_sub(self.ring[*slot].serial))
    }

    fn token_of(&self, observed: Option<u32>) -> Token {
        observed
            .and_then(|observed| self.slot_of(observed))
            .map_or(self.current, |slot| self.ring[slot])
    }

    fn sight(&mut self, observed: Option<u32>, sight: Sight) -> Token {
        if !self.current.issued {
            return Token::STOCK;
        }
        let slot = match observed {
            Some(observed) => self.slot_of(observed),
            None => Some(usize::from(self.current.serial) % RING),
        };
        let Some(slot) = slot else {
            self.counters.token_mismatches += 1;
            self.taint(Taint::TokenMismatch);
            return Token::STOCK;
        };
        let visited = &mut self.seen[slot];
        match sight {
            Sight::Prepass => visited.prepass = true,
            Sight::Resolve => visited.resolve = true,
            Sight::StockOnly | Sight::SsrVariant => visited.stock_only = true,
            Sight::PartialTrace => visited.partial = true,
            Sight::ComputeForm => visited.compute_form = true,
            Sight::Blocked => visited.blocked = true,
            Sight::Sibling => {}
        }
        self.ring[slot]
    }

    fn frame_of(&self, token: Token) -> u64 {
        self.frame
            .wrapping_sub(u64::from(self.serial.wrapping_sub(token.serial)))
    }

    fn ring_values(&self) -> [Option<u32>; RING] {
        array::from_fn(|back| {
            let token =
                self.ring[usize::from(self.serial.wrapping_sub((RING - 1 - back) as u16)) % RING];
            token.issued.then_some(token.title_frame)
        })
    }

    fn issue(&mut self, title_frame: u32, inputs: Inputs) -> Token {
        let was = self.current;
        let same_entry = was.issued && was.title_frame == title_frame;
        if !same_entry {
            self.judge(usize::from(self.serial.wrapping_add(1)) % RING);
            self.publish();
        }
        let reason = self.decide(inputs);
        let requested = reason == Reason::None;
        if requested != self.asked {
            self.asked = requested;
            self.epoch = self.epoch.wrapping_add(1);
            self.clean_run = 0;
            self.mixed_run = 0;
        }
        let reason = if requested && self.clean_run < self.confirm {
            Reason::Confirming
        } else {
            reason
        };
        let raw_value = reason == Reason::None;
        if same_entry && was.raw == raw_value && was.knobs == self.knobs {
            self.reason = reason;
            if !raw_value {
                self.last_reason = reason;
            }
            return was;
        }
        if was.raw && !raw_value && reason != Reason::NotWanted {
            self.count_fall(reason);
        }
        if same_entry {
            self.judge(usize::from(self.serial.wrapping_add(1)) % RING);
            self.ring[usize::from(was.serial) % RING] = Token::STOCK;
            self.seen[usize::from(was.serial) % RING] = Seen::new(self.epoch);
        }
        self.serial = self.serial.wrapping_add(1);
        self.frame += 1;
        self.raw_run = if raw_value {
            self.raw_run.saturating_add(1)
        } else {
            0
        };
        let token = Token {
            title_frame,
            serial: self.serial,
            raw: raw_value,
            issued: true,
            knobs: self.knobs,
        };
        let modified =
            was.issued && (was.raw != raw_value || (raw_value && was.knobs != token.knobs));
        if modified {
            self.counters.transitions += 1;
            self.reset_pending = true;
            self.streak = 1;
        } else {
            self.streak = self.streak.saturating_add(1);
        }
        if raw_value {
            self.counters.raw_tokens += 1;
        } else {
            self.counters.stock_tokens += 1;
            self.counters.held_title_stock_frames +=
                u64::from(self.title == TitleMode::Beer && !same_entry);
            self.last_reason = reason;
        }
        self.ring[usize::from(self.serial) % RING] = token;
        self.seen[usize::from(self.serial) % RING] = Seen::new(self.epoch);
        self.current = token;
        self.reason = reason;
        self.frame_tainted = false;
        token
    }

    #[cfg(test)]
    fn self_issue(&mut self, observed: u32, inputs: Inputs, dither: bool) -> Option<Token> {
        let unexplained = self.title == TitleMode::Beer
            && !(dither && self.dither_by_guess)
            && self.slot_of(observed).is_none();
        unexplained.then(|| self.issue(observed, inputs))
    }

    fn taint(&mut self, taint: Taint) -> bool {
        if !self.current.raw {
            return false;
        }
        self.fall_pending.get_or_insert(Reason::Tainted(taint));
        self.reset_pending = true;
        self.streak = 0;
        if !self.frame_tainted {
            self.frame_tainted = true;
            self.counters.tainted_frames += 1;
        }
        true
    }

    fn holds(&self, token: Token) -> bool {
        token.issued && self.ring[usize::from(token.serial) % RING] == token
    }

    fn bind(&mut self, program: u64, observed: u32) -> Token {
        let bit = program_bit(program);
        if bit == 0 || !self.current.issued {
            return Token::STOCK;
        }
        let token = if program == OPAQUE {
            match self.check_prepass(observed) {
                TokenCheck::Mismatch => Token::STOCK,
                TokenCheck::Match | TokenCheck::Lagged => self
                    .slot_of(observed)
                    .map_or(Token::STOCK, |slot| self.ring[slot]),
            }
        } else {
            self.sight(Some(observed), Sight::Sibling)
        };
        if !token.issued {
            return token;
        }
        let slot = usize::from(token.serial) % RING;
        self.seen[slot].programs |= bit;
        if program == OPAQUE {
            self.prepass_frame = self.prepass_frame.max(self.frame_of(token));
            self.settle_dither(slot);
        }
        token
    }

    fn previous(&self) -> Token {
        let serial = self.serial.wrapping_sub(1);
        let token = self.ring[usize::from(serial) % RING];
        if token.issued && token.serial == serial {
            token
        } else {
            Token::STOCK
        }
    }

    fn bind_unreadable(&mut self, program: u64) -> bool {
        if program_bit(program) == 0 || !self.current.issued {
            return false;
        }
        self.seen[usize::from(self.current.serial) % RING].blocked = true;
        self.counters.unreadable_binds += 1;
        self.taint(Taint::Binding)
    }

    fn bind_dither(&mut self, observed: Option<u32>) -> Token {
        if !self.current.issued {
            return Token::STOCK;
        }
        let previous = self.previous();
        let valued = observed
            .filter(|_| !self.dither_by_guess)
            .and_then(|observed| self.slot_of(observed))
            .map(|slot| self.ring[slot]);
        let token = match valued {
            Some(token) => token,
            None if self.current.raw && !previous.raw => previous,
            None => self.current,
        };
        match valued {
            Some(_) => self.counters.dither_keyed += 1,
            None => self.counters.dither_guessed += 1,
        }
        self.dither = Some(Dither {
            token,
            newest: self.serial,
            transition: valued.is_none() && self.current.raw != previous.raw,
            by_value: valued.is_some(),
            sibling: false,
        });
        token
    }

    fn settle_dither(&mut self, slot: usize) {
        let Some(dither) = self.dither.take() else {
            return;
        };
        let frame = self.ring[slot];
        let bit = program_bit(MATERIAL);
        self.seen[slot].programs |= bit;
        if dither.sibling {
            self.seen[slot].siblings |= bit;
        }
        let lead = match dither.newest.wrapping_sub(frame.serial) {
            u16::MAX => 0,
            ahead @ 0..=2 => usize::from(ahead) + 1,
            _ => 4,
        };
        self.counters.dither_lead[lead] += 1;
        if dither.by_value && dither.token != frame {
            self.counters.dither_value_misses += 1;
            self.dither_by_guess = true;
        }
        if dither.token.raw == frame.raw {
            return;
        }
        if dither.transition && frame.raw {
            self.counters.dither_transition_splits += 1;
            return;
        }
        self.seen[slot].partial = true;
        self.counters.dither_splits += 1;
        self.taint(Taint::Split);
    }

    fn bound(&mut self, program: u64, token: Token) {
        if program == MATERIAL {
            if let Some(dither) = self.dither.as_mut().filter(|dither| dither.token == token) {
                dither.sibling = true;
            }
        } else if self.holds(token) {
            self.seen[usize::from(token.serial) % RING].siblings |= program_bit(program);
        }
    }

    fn resolved(&mut self, observed: u32, readable: bool) -> Token {
        let token = self.sight(
            Some(observed),
            if readable {
                Sight::Resolve
            } else {
                Sight::Blocked
            },
        );
        self.consumed = token.issued.then_some(token);
        if token.issued {
            self.resolved_frame = self.frame_of(token);
        }
        token
    }

    fn clock(&self) -> Option<u64> {
        next_clock(self.prepass_frame, self.resolved_frame)
    }

    fn evaluating_token(&self) -> Token {
        self.evaluating
            .map(|serial| self.ring[usize::from(serial) % RING])
            .filter(|token| token.raw && self.evaluating == Some(token.serial))
            .unwrap_or(Token::STOCK)
    }

    fn masks(&self) -> (u8, u8) {
        let token = self
            .shown_token
            .filter(|token| self.holds(*token))
            .unwrap_or(self.current);
        let visited = self.seen[usize::from(token.serial) % RING];
        (visited.programs, visited.siblings)
    }

    fn row(&self) -> Row {
        let (token, reason) = self.shown.unwrap_or((self.current.raw, self.reason));
        let (programs_seen, siblings_mask) = self.masks();
        Row {
            token,
            reason,
            programs_seen,
            siblings_mask,
            siblings_bound: siblings_mask.count_ones(),
            engaged: self.current.raw,
            totals: self.counters,
            ..Row::UNARMED
        }
    }

    fn check_prepass(&mut self, observed: u32) -> TokenCheck {
        let current = self.current;
        if !current.issued {
            return TokenCheck::Match;
        }
        let token = self.sight(Some(observed), Sight::Prepass);
        if token == current {
            return TokenCheck::Match;
        }
        if token.issued {
            self.counters.token_lags += 1;
            return TokenCheck::Lagged;
        }
        TokenCheck::Mismatch
    }

    fn holds_raw(&self, token: Token) -> bool {
        token.raw && self.holds(token)
    }

    fn shown_as(&self, raw_value: bool) -> (bool, Reason) {
        match (raw_value, self.current.raw) {
            (true, _) => (true, Reason::None),
            (false, true) => (false, self.last_reason),
            (false, false) => (false, self.reason),
        }
    }

    fn begin_eval(&mut self, consumed: Token) -> Eval {
        let reset = mem::take(&mut self.reset_pending) || self.reset_in_eval;
        self.reset_in_eval = reset;
        let raw_value = self.holds_raw(consumed);
        self.evaluating = raw_value.then_some(consumed.serial);
        self.shown = Some(self.shown_as(raw_value));
        self.shown_token = self.holds(consumed).then_some(consumed);
        Eval {
            raw: raw_value,
            reset,
        }
    }

    fn other_upscaler_ran(&mut self, consumed: Token) {
        let raw_value = self.holds_raw(consumed);
        self.shown = Some(self.shown_as(raw_value));
        self.shown_token = self.holds(consumed).then_some(consumed);
        if raw_value {
            self.seen[usize::from(consumed.serial) % RING].evaluated = true;
            self.fall_pending.get_or_insert(Reason::RrRefused);
            self.reset_pending = true;
            self.streak = 0;
            self.counters.raw_frames_without_rr += 1;
        }
    }

    fn evaluated(&mut self, reconstructed: Option<bool>) -> bool {
        if let Some(serial) = self.evaluating.take() {
            let slot = usize::from(serial) % RING;
            self.seen[slot].evaluated |= self.ring[slot].serial == serial;
        }
        let own_reset = mem::take(&mut self.reset_in_eval);
        if own_reset {
            match reconstructed {
                Some(_) => self.counters.own_resets += 1,
                None => self.reset_pending = true,
            }
        }
        let raw_value = self.shown.is_some_and(|(raw_value, _)| raw_value);
        if raw_value && reconstructed != Some(true) {
            self.fall_pending.get_or_insert(Reason::RrRefused);
            self.reset_pending = true;
            self.streak = 0;
            if reconstructed == Some(false) {
                self.counters.raw_frames_without_rr += 1;
            }
        }
        !own_reset
    }

    fn set_wanted(&mut self, desired: bool) -> Result<(), &'static str> {
        if !self.armed {
            return Err("rr_raw needs a boot armed with VELO_RR_RAW=1 or VELO_RR_RAW=arm");
        }
        match (self.title, desired) {
            (TitleMode::Full, true) => return Err("title_full"),
            (TitleMode::Beer, false) => return Err("title_beer"),
            _ => {}
        }
        if self.wanted != desired {
            self.wanted = desired;
            self.dwell_until = None;
            self.fall_pending = None;
        }
        if desired && self.ledger.retry() {
            self.short_falls = 0;
            self.mixed_run = 0;
            self.dwell_until = None;
            self.fall_pending = None;
        }
        Ok(())
    }

    fn probe(&self) -> Probe {
        Probe {
            armed: self.armed,
            wanted: self.wanted,
            engaged: self.current.raw,
            streak: self.streak,
            reason: if self.current.raw {
                self.last_reason
            } else {
                self.reason
            },
            knobs: self.current_knobs(),
            keep_asked: self.keep_asked,
            keep_refused: self.keep_refused,
            diagnostics: self.diagnostics,
            title: self.title,
            staged: self.staged.is_some(),
        }
    }

    fn current_knobs(&self) -> Knobs {
        if self.current.issued {
            self.current.knobs
        } else {
            self.knobs
        }
    }
}

/// What the hot swap reads to settle and acknowledge an `rr_raw` request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Probe {
    pub armed: bool,
    pub wanted: bool,
    pub engaged: bool,
    pub streak: u32,
    pub reason: Reason,
    pub knobs: Knobs,
    pub keep_asked: Option<u16>,
    pub keep_refused: Option<(u16, Refusal)>,
    pub diagnostics: bool,
    pub title: TitleMode,
    pub staged: bool,
}

impl Probe {
    pub const UNARMED: Self = Self {
        armed: false,
        wanted: false,
        engaged: false,
        streak: 0,
        reason: Reason::NotArmed,
        knobs: Knobs::BOOT,
        keep_asked: None,
        keep_refused: None,
        diagnostics: cfg!(feature = "diagnostics"),
        title: TitleMode::Hooks,
        staged: false,
    };

    /// Whether the chain has held the asked state for the settle count of consecutive clean tokens, with no request still staged.
    pub fn settled(&self, want_raw: bool) -> bool {
        self.armed && !self.staged && self.engaged == want_raw && self.streak >= SETTLE_TOKENS
    }

    /// Why this boot refuses the request whole, if it does.
    pub fn refusal(&self, request: Request) -> Option<StageRefusal> {
        if !self.armed {
            return Some(StageRefusal::NotArmed);
        }
        match (self.title, request.wanted) {
            (TitleMode::Full, Some(true)) => return Some(StageRefusal::TitleFull),
            (TitleMode::Beer, Some(_)) => return Some(StageRefusal::TitleBeer),
            _ => {}
        }
        (!self.knobs.selectable(self.diagnostics, request)).then_some(StageRefusal::Diagnostics)
    }
}

fn next_clock(prepass: u64, resolved: u64) -> Option<u64> {
    match (prepass, resolved) {
        (0, 0) => None,
        _ if prepass > resolved => Some(prepass),
        _ => Some(resolved + 1),
    }
}

/// One value per token still in the ring, found again only by the token that stored it.
pub struct PerToken<T> {
    slots: [Option<(u16, T)>; RING],
}

impl<T> PerToken<T> {
    pub const fn new() -> Self {
        Self {
            slots: [const { None }; RING],
        }
    }

    pub fn put(&mut self, token: Token, value: T) {
        self.slots[usize::from(token.serial) % RING] = Some((token.serial, value));
    }

    pub fn get(&self, token: Token) -> Option<&T> {
        self.slots[usize::from(token.serial) % RING]
            .as_ref()
            .filter(|(serial, _)| *serial == token.serial)
            .map(|(_, value)| value)
    }

    pub fn clear(&mut self) {
        self.slots = [const { None }; RING];
    }
}

/// The raw fields of one flicker row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Row {
    pub token: bool,
    pub reason: Reason,
    /// One bit per program of `PROGRAMS`, in that order, that was dispatched under the token whose image the present shows.
    pub programs_seen: u8,
    /// The same bits for the programs that bound their raw sibling under that token.
    pub siblings_mask: u8,
    pub siblings_bound: u32,
    pub energy_dispatches: u32,
    pub layer_dispatches: u32,
    pub hit_bound: bool,
    pub stamp_mismatch: u32,
    pub token_mismatch: u32,
    pub title_disobeyed: u32,
    pub tainted: u32,
    pub ssr_variant: u32,
    pub frames_without_rr: u32,
    pub words: Option<Words>,
    /// Whether the newest issued token is raw, which is what a hot-swap acknowledgement reports as engaged.
    pub engaged: bool,
    /// The last taint that tainted a frame since the previous present.
    pub taint: Option<Taint>,
    /// The counters of the whole boot as they stood at this present.
    pub totals: Counters,
}

/// One late count from the opt-in word-counting host pass, tagged with the serial of the token it ran under.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Words {
    pub serial: u16,
    pub sentinel: u32,
    pub canon_nan: u32,
}

struct Measured<T>(Option<T>);

impl<T: fmt::Display> fmt::Display for Measured<T> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.0 {
            Some(value) => value.fmt(formatter),
            None => formatter.write_str("none"),
        }
    }
}

impl Row {
    pub const UNARMED: Self = Self {
        token: false,
        reason: Reason::NotArmed,
        programs_seen: 0,
        siblings_mask: 0,
        siblings_bound: 0,
        energy_dispatches: 0,
        layer_dispatches: 0,
        hit_bound: false,
        stamp_mismatch: 0,
        token_mismatch: 0,
        title_disobeyed: 0,
        tainted: 0,
        ssr_variant: 0,
        frames_without_rr: 0,
        words: None,
        engaged: false,
        taint: None,
        totals: Counters::ZERO,
    };
}

impl fmt::Display for Row {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "raw_token={} raw_reason={} raw_siblings_bound={} raw_energy_dispatches={} raw_layer_dispatches={} \
             raw_hit_bound={} raw_stamp_mismatch={} raw_token_mismatch={} raw_title_disobeyed={} raw_tainted={} \
             raw_ssr_variant={} raw_frames_without_rr={} raw_sentinel_words={} raw_canon_nan_words={} \
             raw_words_serial={} raw_programs_seen={} raw_siblings_mask={} raw_engaged={} raw_taint={} \
             raw_transitions_total={} raw_tainted_total={} raw_frames_without_rr_total={} raw_dither_keyed={} \
             raw_dither_guessed={} raw_dither_behind1={} raw_dither_same={} raw_dither_ahead1={} raw_dither_ahead2={} \
             raw_dither_other={} raw_dither_splits={} raw_dither_transition_splits={} raw_dither_value_misses={} \
             raw_held_title_stock_total={}",
            u8::from(self.token),
            self.reason,
            self.siblings_bound,
            self.energy_dispatches,
            self.layer_dispatches,
            u8::from(self.hit_bound),
            self.stamp_mismatch,
            self.token_mismatch,
            self.title_disobeyed,
            self.tainted,
            self.ssr_variant,
            self.frames_without_rr,
            Measured(self.words.map(|data_words| data_words.sentinel)),
            Measured(self.words.map(|data_words| data_words.canon_nan)),
            Measured(self.words.map(|data_words| data_words.serial)),
            self.programs_seen,
            self.siblings_mask,
            u8::from(self.engaged),
            Measured(self.taint),
            self.totals.transitions,
            self.totals.tainted_frames,
            self.totals.raw_frames_without_rr,
            self.totals.dither_keyed,
            self.totals.dither_guessed,
            self.totals.dither_lead[0],
            self.totals.dither_lead[1],
            self.totals.dither_lead[2],
            self.totals.dither_lead[3],
            self.totals.dither_lead[4],
            self.totals.dither_splits,
            self.totals.dither_transition_splits,
            self.totals.dither_value_misses,
            self.totals.held_title_stock_frames,
        )
    }
}

struct Present {
    energy: AtomicU32,
    layers: AtomicU32,
    hit_bound: AtomicU32,
    stamp_mismatch: AtomicU32,
    token_mismatch: AtomicU32,
    title_disobeyed: AtomicU32,
    tainted: AtomicU32,
    ssr_variant: AtomicU32,
    without_rr: AtomicU32,
}

static PRESENT: Present = Present {
    energy: AtomicU32::new(0),
    layers: AtomicU32::new(0),
    hit_bound: AtomicU32::new(0),
    stamp_mismatch: AtomicU32::new(0),
    token_mismatch: AtomicU32::new(0),
    title_disobeyed: AtomicU32::new(0),
    tainted: AtomicU32::new(0),
    ssr_variant: AtomicU32::new(0),
    without_rr: AtomicU32::new(0),
};

static WORDS: Mutex<Option<Words>> = Mutex::new(None);

static ARMED: AtomicBool = AtomicBool::new(false);
static CURRENT: AtomicU64 = AtomicU64::new(0);
static KEEP_ASKED: AtomicU32 = AtomicU32::new(u32::MAX);
static WANTED: AtomicU8 = AtomicU8::new(WANTED_FROM_BOOT);
static CHAIN: Mutex<Chain> = Mutex::new(Chain::new());
static READINESS_SAID: Mutex<Option<Reason>> = Mutex::new(None);
static TAINT_SAID: Mutex<Option<Taint>> = Mutex::new(None);
static TAINT_SHOWN: Mutex<Option<Taint>> = Mutex::new(None);
static ARM_BITS: AtomicU32 = AtomicU32::new(0);
static ARM_DECIDED: AtomicBool = AtomicBool::new(false);
static BEER_BOOT: AtomicBool = AtomicBool::new(false);

const WANTED_FROM_BOOT: u8 = 0;
const WANTED_OFF: u8 = 1;
const WANTED_ON: u8 = 2;

fn chain() -> MutexGuard<'static, Chain> {
    CHAIN
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn mode() -> Mode {
    static MODE: OnceLock<Mode> = OnceLock::new();
    *MODE.get_or_init(|| parse_mode(env::var("VELO_RR_RAW").ok().as_deref()))
}

fn boot_knobs() -> Knobs {
    static KNOBS: OnceLock<Knobs> = OnceLock::new();
    *KNOBS.get_or_init(|| {
        let read = |name: &str| env::var(name).ok();
        let keep = read("VELO_RR_RAW_KEEP");
        let (knobs, rejected) = Knobs::from_env(
            cfg!(feature = "diagnostics"),
            keep.as_deref(),
            read("VELO_RR_RAW_GUIDES").as_deref(),
            read("VELO_RR_RAW_SPECMV").as_deref(),
        );
        if let Some(why) = rejected {
            tracing::warn!(
                "{}",
                keep_refused_line(keep.as_deref().unwrap_or_default(), why, knobs.keep)
            );
        }
        knobs
    })
}

/// The keep mask this boot starts with (`VELO_RR_RAW_KEEP`, else the default).
pub fn boot_keep() -> u16 {
    boot_knobs().keep
}

/// Whether raw programs and passes are to be made: the flag asked for them and arming has not failed.
pub fn preparing() -> bool {
    requested() && preparing_for(true, armed(), ARM_DECIDED.load(Relaxed))
}

fn preparing_for(requested: bool, armed: bool, arm_decided: bool) -> bool {
    requested && (armed || !arm_decided)
}

fn keep_refused_line(requested: &str, why: KeepError, consumed: u16) -> String {
    let requested: String = requested
        .chars()
        .filter(|character| character.is_ascii_alphanumeric())
        .take(8)
        .collect();
    format!("VELO_RR_RAW_KEEP_REFUSED asked={requested} reason={why} keep={consumed:03x}")
}

fn arm_line(
    succeeded: bool,
    summary: ArmReport,
    siblings: u32,
    host_pipeline_state: u32,
    reason: &str,
) -> String {
    format!(
        "VELO_RR_RAW_ARM ok={} sites={:07b} hooks={:02b} title={} siblings={siblings}/5 host_pso={host_pipeline_state}/4 reason={}",
        u8::from(succeeded),
        summary.sites & ArmReport::ALL_SITES,
        summary.hooks & ArmReport::ALL_HOOKS,
        summary.title,
        reason.replace(char::is_whitespace, "_"),
    )
}

fn sibling_line(digest: u64, keep: u16, result: SiblingResult) -> String {
    if digest == CULL {
        format!(
            "VELO_RR_RAW_SIBLING hash={digest:016x} keep={keep:03x} result={}",
            Shown(result)
        )
    } else {
        format!(
            "VELO_RR_RAW_SIBLING hash={digest:016x} result={}",
            Shown(result)
        )
    }
}

/// Whether `VELO_RR_RAW` asks for an armed boot (`1` or `arm`).
pub fn requested() -> bool {
    mode() != Mode::Off
}

/// Whether this boot is armed: the flag asked for it and the title-state report was complete.
#[inline]
pub fn armed() -> bool {
    ARMED.load(Relaxed)
}

/// Arms the raw chain for this boot from the title-state report; false leaves every token stock.
pub fn arm(summary: ArmReport) -> bool {
    arm_when(requested(), summary)
}

fn arm_when(requested: bool, report: ArmReport) -> bool {
    if !requested {
        return false;
    }
    let armed = report.complete();
    let reason = if armed { "ok" } else { report.reason };
    let desired = wanted_at_boot(mode(), report.title);
    let (siblings, host_pso) = {
        let mut chain = chain();
        chain.title = report.title;
        chain.arm(armed, desired, boot_knobs());
        (
            chain.ledger.siblings_made(chain.boot_keep),
            chain.ledger.host_made(),
        )
    };
    ARM_BITS.store(report.bits(), Relaxed);
    BEER_BOOT.store(armed && report.title == TitleMode::Beer && desired, Relaxed);
    if armed {
        WANTED.store(if desired { WANTED_ON } else { WANTED_OFF }, Relaxed);
    }
    ARMED.store(armed, Relaxed);
    ARM_DECIDED.store(true, Relaxed);
    tracing::info!("{}", arm_line(armed, report, siblings, host_pso, reason));
    if armed {
        say_readiness(&chain());
    }
    if armed && emit::rr_rt_blend() != RrRtBlend::Off {
        tracing::info!("Beer RR overrides VELO_RR_RT_BLEND while raw reflections are enabled");
    }
    armed
}

/// Decides the title frame that publishes this reflection frame counter; true asks the title for the raw state, which the frame token follows only after `CONFIRM_FRAMES` frames were seen in it.
pub fn issue_token(title_frame: u32) -> bool {
    if !armed() {
        return false;
    }
    issue_with(|chain, inputs| Some(chain.issue(title_frame, inputs)))
}

fn wanted_at_boot(chosen_mode: Mode, title: TitleMode) -> bool {
    match title {
        TitleMode::Hooks => chosen_mode == Mode::Wanted,
        TitleMode::Full => false,
        TitleMode::Beer => chosen_mode != Mode::Off,
    }
}

fn issue_with(issue: impl FnOnce(&mut Chain, Inputs) -> Option<Token>) -> bool {
    let inputs = Inputs {
        presents: queue::presented(),
        rr_denoising: dlss::rr_denoising(),
        rr_broken: dlss::rr_broken(),
    };
    let (token, judged, requested, compute_form, desired) = {
        let mut chain = chain();
        let earlier = chain.counters.compute_form_frames;
        let token = issue(&mut chain, inputs);
        let counted = chain.counters.compute_form_frames;
        (
            token,
            chain.judged.take(),
            chain.asked,
            (counted != earlier).then_some(counted),
            chain.wanted,
        )
    };
    let Some(token) = token else {
        return requested;
    };
    CURRENT.store(token.pack(), Relaxed);
    WANTED.store(if desired { WANTED_ON } else { WANTED_OFF }, Relaxed);
    if let Some(frames) = compute_form.filter(|frames| frames.is_power_of_two()) {
        tracing::info!("VELO_RR_RAW_COMPUTE_FORM frames={frames}");
    }
    if let Some(taint) = judged {
        count_taint(taint, true);
    }
    requested
}

/// The decision the last `issue_token` returned and how many times it has changed this boot.
pub fn decision() -> (bool, u64) {
    if !armed() {
        return (false, 0);
    }
    if boot_mode() {
        return (true, boot_generation());
    }
    let chain = chain();
    (chain.asked, chain.epoch)
}

/// Whether raw is wanted right now (`VELO_RR_RAW=1` at boot, or the last `rr_raw` hot swap).
pub fn wanted() -> bool {
    match WANTED.load(Relaxed) {
        WANTED_ON => true,
        WANTED_OFF => false,
        _ => mode() == Mode::Wanted,
    }
}

/// The token of the frame being recorded; stock on an unarmed boot.
#[inline]
pub fn frame_token() -> Token {
    if !armed() {
        return Token::STOCK;
    }
    boot_frame().map_or_else(|| Token::unpack(CURRENT.load(Relaxed)), |frame| frame.token)
}

/// The keep mask a hot swap asked for whose cull program is not made yet.
#[inline]
pub fn keep_asked() -> Option<u16> {
    u16::try_from(KEEP_ASKED.load(Relaxed)).ok()
}

fn say_readiness(chain: &Chain) {
    if !armed() {
        return;
    }
    let readiness = chain.ledger.readiness(chain.knobs.keep);
    if readiness == Reason::SiblingPending
        || matches!(readiness, Reason::NotReady(Piece::HostPso(_)) if chain.ledger.refused.is_none())
    {
        return;
    }
    let mut said = READINESS_SAID
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if *said == Some(readiness) {
        return;
    }
    *said = Some(readiness);
    let report = ArmReport::from_bits(ARM_BITS.load(Relaxed));
    let ready = readiness == Reason::None;
    let reason = if ready {
        "ok".to_owned()
    } else {
        readiness.to_string()
    };
    tracing::info!(
        "{}",
        arm_line(
            ready,
            report,
            chain.ledger.siblings_made(chain.knobs.keep),
            chain.ledger.host_made(),
            &reason
        )
    );
}

/// Records how making the raw program of `hash` went; one refusal keeps the boot stock.
pub fn note_sibling(hash: u64, keep: u16, result: SiblingResult) {
    if !preparing() {
        return;
    }
    let result = faulted(fault(), hash, result);
    tracing::info!("{}", sibling_line(hash, keep, result));
    let mut chain = chain();
    chain.ledger.sibling(hash, keep, boot_keep(), result);
    if hash == CULL && chain.keep_asked == Some(keep) {
        KEEP_ASKED.store(u32::MAX, Relaxed);
    }
    say_readiness(&chain);
}

/// Records whether the host pass's pipeline was made; a failure keeps the boot stock.
pub fn note_host_pso(pass: HostPass, created: bool) {
    if !preparing() {
        return;
    }
    let mut chain = chain();
    chain.ledger.host(pass, created);
    say_readiness(&chain);
}

/// Keeps the boot stock because the capture stamps need the host's own acceleration structure compaction, which is off.
pub fn note_own_compaction_off() {
    if !preparing() {
        return;
    }
    let mut chain = chain();
    chain.ledger.unavailable(Piece::OwnCompactionOff);
    say_readiness(&chain);
}

/// Records that a program bound its raw sibling under this token, for the row of the present that shows it.
pub fn note_bound(program: u64, token: Token) {
    if !armed() {
        return;
    }
    chain().bound(program, token);
}

/// The token a dispatch of one of the four programs that carry the frame counter binds under, found by that counter; the
/// program is recorded on the token. A counter that could not be read binds stock, is counted and taints a raw frame.
pub fn bind(program: u64, observed: Option<u32>) -> Token {
    if !armed() {
        return Token::STOCK;
    }
    let Some(observed) = observed else {
        let tainted = chain().bind_unreadable(program);
        count_taint(Taint::Binding, tainted);
        return Token::STOCK;
    };
    let (token, split, line) = {
        let mut chain = chain();
        let (earlier, was_tainted) = (chain.counters, chain.frame_tainted);
        let token = chain.bind(program, observed);
        if chain.counters.token_mismatches != earlier.token_mismatches {
            count_stray(&chain, Some(observed), was_tainted);
        }
        let later = chain.counters;
        (
            token,
            (later.dither_splits != earlier.dither_splits).then_some(chain.current.raw),
            dither_line(earlier, later),
        )
    };
    if let Some(tainted) = split {
        count_taint(Taint::Split, tainted);
    }
    if let Some(line) = line {
        tracing::warn!("{line}");
    }
    token
}

const DITHER_LINES: u64 = 8;
const DITHER_PERIOD: u64 = 1024;

fn dither_line(earlier: Counters, later: Counters) -> Option<String> {
    let settled = |counters: Counters| counters.dither_lead.iter().sum::<u64>();
    let events = later.dither_splits + later.dither_transition_splits + later.dither_value_misses;
    let kind = if settled(later) == settled(earlier) {
        return None;
    } else if later.dither_splits != earlier.dither_splits {
        "split"
    } else if later.dither_transition_splits != earlier.dither_transition_splits {
        "transition"
    } else if later.dither_value_misses != earlier.dither_value_misses {
        "value_miss"
    } else if settled(later) == 1 {
        "first"
    } else if settled(later) % DITHER_PERIOD == 0 {
        "count"
    } else {
        return None;
    };
    let [behind1, same, ahead1, ahead2, another] = later.dither_lead;
    (matches!(kind, "first" | "count") || events <= DITHER_LINES).then(|| {
        format!(
            "VELO_RR_RAW_DITHER kind={kind} keyed={} guessed={} behind1={behind1} same={same} ahead1={ahead1} ahead2={ahead2} \
             other={another} splits={} transition_splits={} value_misses={}",
            later.dither_keyed,
            later.dither_guessed,
            later.dither_splits,
            later.dither_transition_splits,
            later.dither_value_misses,
        )
    })
}

/// The token the dither binds under. It carries no frame counter of its own: it takes the token of the value its table
/// holds when one explains it, else it is raw only when the newest two tokens are, and the next opaque prepass checks it.
pub fn bind_dither(observed: Option<u32>) -> Token {
    if !armed() {
        return Token::STOCK;
    }
    chain().bind_dither(observed)
}

pub(crate) fn forget_resolve() {
    chain().consumed = None;
}

/// Records the opaque resolve of the frame that published this counter; the next evaluate runs under the token returned.
pub fn resolved(observed: u32, readable: bool) -> Token {
    if !armed() {
        return Token::STOCK;
    }
    let token = {
        let mut chain = chain();
        let (strays, was_tainted) = (chain.counters.token_mismatches, chain.frame_tainted);
        let token = chain.resolved(observed, readable);
        if !readable {
            chain.consumed = None;
        }
        if chain.counters.token_mismatches != strays {
            count_stray(&chain, Some(observed), was_tainted);
        }
        token
    };
    if token.raw && !readable {
        taint(Taint::Binding);
    }
    token
}

/// The frame number the trace recorded after this present must carry: the newest prepass seen, or the frame after the last resolve.
pub fn clock() -> Option<u64> {
    if !armed() {
        return None;
    }
    chain().clock()
}

/// The raw token of the evaluate begun last; stock when that evaluate is not raw.
pub fn evaluating() -> Token {
    if !armed() {
        return Token::STOCK;
    }
    chain().evaluating_token()
}

pub fn note_energy() {
    if !armed() {
        return;
    }
    PRESENT.energy.fetch_add(1, Relaxed);
}

pub fn note_layer() {
    if !armed() {
        return;
    }
    PRESENT.layers.fetch_add(1, Relaxed);
}

/// Whether `VELO_RR_RAW_WORDS=1` asks the host passes to count sentinel and canonical-NaN words on an armed boot.
pub fn words_asked() -> bool {
    static ASKED: OnceLock<bool> = OnceLock::new();
    armed()
        && *ASKED.get_or_init(|| {
            env::var("VELO_RR_RAW_WORDS")
                .ok()
                .as_deref()
                .and_then(parse_switch)
                == Some(true)
        })
}

/// Reports a count of all-ones and canonical-NaN words read back from the host pass of the token with this serial.
pub fn note_words(data_words: Words) {
    if armed() {
        *WORDS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(data_words);
    }
}

pub fn note_hit_bound(bound: bool) {
    if !armed() {
        return;
    }
    PRESENT.hit_bound.fetch_or(1 + u32::from(!bound), Relaxed);
}

/// Taints the frame being recorded: counted, RR is reset on the next evaluate and the next token is stock.
pub fn taint(taint: Taint) {
    if !armed() {
        return;
    }
    let tainted = chain().taint(taint);
    count_taint(taint, tainted);
}

fn count_taint(taint: Taint, tainted: bool) {
    let counted = match taint {
        Taint::TokenMismatch => Some(&PRESENT.token_mismatch),
        Taint::TitleDisobeyed => Some(&PRESENT.title_disobeyed),
        Taint::Stamp => Some(&PRESENT.stamp_mismatch),
        Taint::SsrVariant => Some(&PRESENT.ssr_variant),
        Taint::Binding
        | Taint::Unverified
        | Taint::Unevaluated
        | Taint::Split
        | Taint::Refused(_) => None,
    };
    if let Some(counted) = counted {
        counted.fetch_add(1, Relaxed);
    }
    if tainted {
        PRESENT.tainted.fetch_add(1, Relaxed);
        *TAINT_SHOWN
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(taint);
    }
    let mut said = TAINT_SAID
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if *said != Some(taint) {
        *said = Some(taint);
        match taint {
            Taint::Refused(why) => {
                tracing::warn!("VELO_RR_RAW_TAINT what=refused why=\"{why}\" tainted={tainted}")
            }
            other => tracing::warn!("VELO_RR_RAW_TAINT what={other} tainted={tainted}"),
        }
    }
}

/// The token of the title frame that published this reflection frame counter; the latest token when no value is given or no token in the ring has it.
pub fn token_of(observed: Option<u32>) -> Token {
    if !armed() {
        return Token::STOCK;
    }
    chain().token_of(observed)
}

/// Records what the render path saw on the frame that published this reflection frame counter, and returns that frame's token.
pub fn note_sight(observed: Option<u32>, sight: Sight) -> Token {
    if !armed() {
        return Token::STOCK;
    }
    let token = {
        let mut chain = chain();
        let (strays, was_tainted) = (chain.counters.token_mismatches, chain.frame_tainted);
        let token = chain.sight(observed, sight);
        if chain.counters.token_mismatches != strays {
            count_stray(&chain, observed, was_tainted);
        }
        token
    };
    if token.raw {
        match sight {
            Sight::StockOnly | Sight::PartialTrace => taint(Taint::TitleDisobeyed),
            Sight::SsrVariant => taint(Taint::SsrVariant),
            Sight::Blocked => taint(Taint::Binding),
            Sight::Prepass | Sight::Resolve | Sight::ComputeForm | Sight::Sibling => {}
        }
    }
    token
}

fn stray_line(number: u64, value: Option<u32>, ring: [Option<u32>; RING]) -> String {
    let displayed =
        |value: Option<u32>| value.map_or_else(|| "-".to_owned(), |value| value.to_string());
    format!(
        "VELO_RR_RAW_UNEXPLAINED n={number} value={} ring={}",
        displayed(value),
        ring.map(displayed).join(",")
    )
}

fn count_stray(chain: &Chain, observed: Option<u32>, was_tainted: bool) {
    PRESENT.token_mismatch.fetch_add(1, Relaxed);
    if chain.frame_tainted && !was_tainted {
        PRESENT.tainted.fetch_add(1, Relaxed);
    }
    if chain.counters.token_mismatches <= 8 {
        tracing::warn!(
            "{}",
            stray_line(
                chain.counters.token_mismatches,
                observed,
                chain.ring_values()
            )
        );
    }
}

fn stock_only() -> &'static [u64] {
    static LIST: OnceLock<Vec<u64>> = OnceLock::new();
    LIST.get_or_init(|| {
        let requested = env::var("VELO_RR_RAW_STOCK_ONLY").ok();
        let list = amend_stock_only(&STOCK_ONLY, requested.as_deref().unwrap_or_default())
            .unwrap_or_else(|word| {
                tracing::warn!("VELO_RR_RAW_STOCK_ONLY_REFUSED word={word}");
                STOCK_ONLY.to_vec()
            });
        tracing::info!("{}", stock_only_line(&list));
        list
    })
}

fn stock_only_line(list: &[u64]) -> String {
    let displayed: Vec<String> = list.iter().map(|digest| format!("{digest:016x}")).collect();
    format!(
        "VELO_RR_RAW_STOCK_ONLY n={} list={}",
        list.len(),
        displayed.join(",")
    )
}

/// What the program with this hash means to the raw chain; none on an unarmed boot and for every other program.
pub fn role_of(program: u64) -> Option<Role> {
    if !armed() {
        return None;
    }
    role_in(program, stock_only())
}

/// The count of tokens issued up to this one: a frame number that never wraps, for a token still in the ring.
pub fn frame_of(token: Token) -> u64 {
    if !armed() || !token.issued {
        return 0;
    }
    chain().frame_of(token)
}

/// The fault `VELO_RR_RAW_FAULT` asks for; always none without the diagnostics feature.
pub fn fault() -> Option<Fault> {
    if !cfg!(feature = "diagnostics") {
        return None;
    }
    static FAULT: OnceLock<Option<Fault>> = OnceLock::new();
    *FAULT.get_or_init(|| {
        env::var("VELO_RR_RAW_FAULT")
            .ok()
            .as_deref()
            .and_then(parse_fault)
    })
}

/// Compares the frame counter in the opaque prepass constants with the tokens in the ring.
pub fn check_prepass(observed_title_frame: u32) -> TokenCheck {
    if !armed() {
        return TokenCheck::Match;
    }
    let mut chain = chain();
    let (strays, was_tainted) = (chain.counters.token_mismatches, chain.frame_tainted);
    let check = chain.check_prepass(observed_title_frame);
    if chain.counters.token_mismatches != strays {
        count_stray(&chain, Some(observed_title_frame), was_tainted);
    }
    check
}

/// Whether the upscaler evaluate that follows the last opaque resolve reads raw colour, and whether the chain asks it to reset history.
pub fn begin_eval(reconstruction_capable: bool) -> Eval {
    if !armed() {
        return Eval::STOCK;
    }
    let mut chain = chain();
    let consumed = chain.consumed.take().unwrap_or(Token::STOCK);
    if reconstruction_capable {
        return chain.begin_eval(consumed);
    }
    let earlier = chain.counters.raw_frames_without_rr;
    chain.other_upscaler_ran(consumed);
    if chain.counters.raw_frames_without_rr != earlier {
        PRESENT.without_rr.fetch_add(1, Relaxed);
    }
    Eval::STOCK
}

/// Reports how the evaluate ended; false means the result must not count as an RR fallback.
pub fn evaluated(reconstructed: Option<bool>) -> bool {
    if !armed() {
        return true;
    }
    let mut chain = chain();
    let earlier = chain.counters.raw_frames_without_rr;
    let counts = chain.evaluated(reconstructed);
    if reconstructed != Some(true) {
        PRESENT.hit_bound.store(0, Relaxed);
        PRESENT.energy.store(0, Relaxed);
        if chain.shown.is_some_and(|(raw_value, _)| raw_value) {
            chain.shown = Some((false, Reason::RrRefused));
        }
    }
    if chain.counters.raw_frames_without_rr != earlier {
        PRESENT.without_rr.fetch_add(1, Relaxed);
    }
    counts
}

/// Validates and stages a whole hot-swap request under one lock; it takes effect, with its reset, at the next distinct title frame.
pub fn stage(request: Request) -> Result<(), StageRefusal> {
    if !armed() {
        return Err(StageRefusal::NotArmed);
    }
    let mut chain = chain();
    chain.stage(request)?;
    KEEP_ASKED.store(chain.keep_asked.map_or(u32::MAX, u32::from), Relaxed);
    Ok(())
}

pub fn probe() -> Probe {
    if !armed() {
        return Probe::UNARMED;
    }
    let mut probe = chain().probe();
    if boot_mode() {
        let beer = beer();
        let submitted = queue::presented();
        if let Some(workload) = beer
            .frames
            .iter()
            .filter(|workload| {
                workload.frame.generation == beer.generation
                    && workload.frame.sequence <= submitted
                    && workload.stamp.is_some()
            })
            .max_by_key(|workload| workload.frame.sequence)
        {
            probe.engaged = workload.raw();
            probe.reason = workload.failure.map_or(
                if workload.raw() {
                    Reason::None
                } else {
                    Reason::RrRefused
                },
                Reason::Tainted,
            );
            let mut sequence = workload.frame.sequence;
            while beer.frames.iter().any(|previous| {
                previous.frame.generation == beer.generation
                    && previous.frame.sequence == sequence
                    && previous.raw()
            }) {
                probe.streak += 1;
                sequence = sequence.saturating_sub(1);
            }
        } else {
            probe.reason = Reason::Confirming;
        }
    }
    probe
}

pub fn counters() -> Counters {
    chain().counters
}

/// Takes the raw fields of the present that just ended; none on a boot that is not armed.
pub fn present_row() -> Option<Row> {
    if !armed() {
        return None;
    }
    if boot_mode() {
        rrraw::poll_stamps();
        let beer = beer();
        let sequence = queue::presented();
        let workload = beer
            .frames
            .iter()
            .rev()
            .find(|workload| workload.frame.sequence == sequence);
        return Some(Row {
            words: WORDS
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .take(),
            ..workload
                .copied()
                .map_or(Row::UNARMED, BeerWork::present_row)
        });
    }
    let take = |counter: &AtomicU32| counter.swap(0, Relaxed);
    let table_row = chain().row();
    Some(Row {
        energy_dispatches: take(&PRESENT.energy),
        layer_dispatches: take(&PRESENT.layers),
        hit_bound: take(&PRESENT.hit_bound) == 1,
        stamp_mismatch: take(&PRESENT.stamp_mismatch),
        token_mismatch: take(&PRESENT.token_mismatch),
        title_disobeyed: take(&PRESENT.title_disobeyed),
        tainted: take(&PRESENT.tainted),
        ssr_variant: take(&PRESENT.ssr_variant),
        frames_without_rr: take(&PRESENT.without_rr),
        words: WORDS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take(),
        taint: TAINT_SHOWN
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take(),
        ..table_row
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ops::RangeInclusive;
    use std::sync::mpsc;
    use std::thread;
    use std::time::Duration;

    #[test]
    fn cull_has_its_own_role_but_keeps_the_sibling_bit() {
        assert_eq!(role_in(CULL, &STOCK_ONLY), Some(Role::Cull));
        assert_eq!(role_in(CULL, &[]), Some(Role::Cull));
        assert_eq!(role_in(CULL, &[CULL]), Some(Role::StockOnly));
        assert_eq!(program_bit(CULL), 1 << 3);
    }

    #[test]
    fn beer_present_row_takes_word_counts_when_enabled() {
        const CASE: &str = "VELO_TEST_RR_RAW_BOOT_WORDS";
        if std::env::var_os(CASE).is_none() {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", thread::current().name().unwrap(), "--nocapture"])
                .env(CASE, "1")
                .env("VELO_RR_RAW", "1")
                .env("VELO_RR_RAW_TITLE", "beer")
                .env("VELO_RR_RAW_WORDS", "1")
                .output()
                .unwrap();
            let stdout = String::from_utf8_lossy(&output.stdout);
            assert!(
                output.status.success() && stdout.contains("1 passed;"),
                "{stdout}{}",
                String::from_utf8_lossy(&output.stderr)
            );
            return;
        }

        assert!(arm(ArmReport {
            sites: ArmReport::ALL_SITES,
            hooks: 0,
            title: TitleMode::Beer,
            reason: "ok",
        }));
        assert!(boot_mode());
        assert!(words_asked());
        let frame = beer().frame(crate::queue::presented(), Knobs::BOOT);
        let data_words = Words {
            serial: frame.token.serial,
            sentinel: 12,
            canon_nan: 0,
        };
        note_words(data_words);
        let table_row = present_row().unwrap();
        assert!(table_row.token);
        assert_eq!(table_row.words, Some(data_words));
        assert!(
            table_row
                .to_string()
                .contains("raw_sentinel_words=12 raw_canon_nan_words=0")
        );
        assert_eq!(present_row().unwrap().words, None);
    }

    const STEADY: Inputs = Inputs {
        presents: 0,
        rr_denoising: true,
        rr_broken: false,
    };

    fn at(presents: u64) -> Inputs {
        Inputs { presents, ..STEADY }
    }

    fn ready_ledger(chain: &mut Chain) {
        for pass in HostPass::ALL {
            chain.ledger.host(pass, true);
        }
        let keep = chain.boot_keep;
        for digest in [OPAQUE, MATERIAL, CULL] {
            chain.ledger.sibling(digest, keep, keep, Ok(()));
        }
    }

    fn armed_chain(desired: bool) -> Chain {
        let mut chain = Chain::new();
        chain.arm(true, desired, Knobs::BOOT);
        chain.confirm = 0;
        chain
    }

    fn confirming_chain() -> Chain {
        let mut chain = armed_chain(true);
        chain.confirm = CONFIRM_FRAMES;
        ready_ledger(&mut chain);
        chain
    }

    fn clean_frame(chain: &mut Chain, record: u32) -> Token {
        let token = chain.issue(record, at(u64::from(record)));
        chain.sight(Some(record), Sight::Prepass);
        chain.sight(Some(record), Sight::Resolve);
        chain.seen[usize::from(token.serial) % RING].evaluated = token.raw;
        token
    }

    fn evaluate(chain: &mut Chain, token: Token) {
        chain.begin_eval(token);
        chain.evaluated(Some(true));
    }

    fn engaged_chain() -> Chain {
        let mut chain = armed_chain(true);
        ready_ledger(&mut chain);
        assert!(chain.issue(1, STEADY).raw);
        chain
    }

    #[test]
    fn rr_raw_beer_boot_uses_host_sequence_without_title_bytes() {
        let mut beer = Beer::new();
        let first = beer.frame(70_001, Knobs::BOOT);
        assert!(first.token.raw);
        assert_eq!(beer.frame(70_001, Knobs::BOOT), first);
        assert_ne!(beer.frame(70_002, Knobs::BOOT), first);
        beer.generation += 1;
        let resized = beer.frame(70_002, Knobs::BOOT);
        assert_eq!(resized.generation, first.generation + 1);
        assert!(resized.token.raw);
    }

    #[test]
    fn a_pooled_binding_refuses_the_opaque_pass_and_taints_the_frame() {
        use super::super::{
            Bound, ConstantSlice, Opaque, SHARED_BINDING, boot_opaque, energy, output_view,
            trace_grid,
        };
        use crate::descriptor::View;
        use crate::resource::HostTexture;
        use std::sync::Arc;
        use windows::Win32::Graphics::Direct3D12::*;
        use windows::Win32::Graphics::Dxgi::Common::*;

        let host = crate::host::host().unwrap();
        let mut test_setup = energy::tests::Fixture::on_device(host.device.clone());
        let extent = [4, 4];
        let read_layout = D3D12_BARRIER_LAYOUT_SHADER_RESOURCE.0 as u32;
        let uav_layout = crate::barriers::LAYOUT_UNORDERED_ACCESS;
        let bind = |texture, layout, pooled| Bound {
            copy: Arc::new(if pooled {
                HostTexture::new_pooled_for_test(texture, layout)
            } else {
                HostTexture::new_for_test(texture, layout)
            }),
            words: None,
            title: std::ptr::null(),
        };
        let samples = test_setup.texture(
            extent,
            DXGI_FORMAT_R11G11B10_FLOAT,
            4,
            &[0; 64],
            energy::GUIDES_READ,
            false,
        );
        let exposure = test_setup.texture(
            [1, 1],
            DXGI_FORMAT_R32_FLOAT,
            4,
            &[0; 4],
            energy::GUIDES_READ,
            false,
        );
        let material = test_setup.texture(
            extent,
            DXGI_FORMAT_R8G8B8A8_UNORM,
            4,
            &[0; 64],
            energy::GUIDES_READ,
            false,
        );
        let ray_grid = trace_grid(extent);
        let ray_bytes = vec![0; (ray_grid[0] * ray_grid[1] * 4) as usize];
        let rays = test_setup.texture(
            ray_grid,
            DXGI_FORMAT_R32_UINT,
            4,
            &ray_bytes,
            energy::GUIDES_READ,
            false,
        );
        let output = test_setup.texture(
            extent,
            DXGI_FORMAT_R32_UINT,
            4,
            &[0; 64],
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            true,
        );

        for (index, (input, pooled_output)) in [(true, false), (false, true), (false, false)]
            .into_iter()
            .enumerate()
        {
            let frame = {
                let mut beer = beer();
                let frame = beer.frame(u64::MAX - index as u64, Knobs::BOOT);
                let workload = beer.work(frame).unwrap();
                workload.completed.energy = 1;
                workload.completed.siblings = program_bit(OPAQUE) | program_bit(MATERIAL);
                workload.stamp = Some(true);
                workload.hit = true;
                workload.reconstructed = true;
                assert!(workload.raw());
                frame
            };
            let list = host.new_list().unwrap();
            let pooled = input || pooled_output;
            let result = boot_opaque(&list, frame, || {
                let samples = bind(samples.clone(), read_layout, input)
                    .into_input(crate::resource::host_copy)?;
                let output = |pooled| {
                    output_view(
                        &list,
                        View::Unordered(1, 0, None),
                        |_| Some(bind(output.clone(), uav_layout, pooled)),
                        false,
                    )
                    .map(|(output, _)| output)
                };
                Ok(Opaque {
                    samples,
                    rays: rays.clone(),
                    title_rays: None,
                    material: bind(material.clone(), read_layout, false),
                    exposure: bind(exposure.clone(), read_layout, false),
                    outputs: [output(pooled_output)?, output(false)?],
                    scales: ConstantSlice::Cpu([0; 8]),
                    frame: ConstantSlice::Cpu([0; super::super::FRAME_BYTES]),
                    extent,
                })
            });
            assert_eq!(result, if pooled { Err(SHARED_BINDING) } else { Ok(()) });
            assert_eq!(list.untouched(), pooled);
            assert_eq!(beer().work(frame).unwrap().raw(), !pooled);
            list.close();
        }
    }

    #[test]
    fn own_layer_outputs_record_water_and_alpha_successes() {
        use super::super::{
            Bound, LAYER_OUTPUTS, Layered, boot_layer, energy, layer_outputs, layers, output_view,
        };
        use crate::descriptor::View;
        use crate::resource::HostTexture;
        use std::sync::Arc;
        use windows::Win32::Graphics::Direct3D12::*;
        use windows::Win32::Graphics::Dxgi::Common::*;

        let host = crate::host::host().unwrap();
        let list = host.new_list().unwrap();
        let mut test_setup = energy::tests::Fixture::on_device(host.device.clone());
        let extent = [4, 4];
        let mut bind = |format, write| {
            let (current_state, layout) = if write {
                (
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                    D3D12_BARRIER_LAYOUT_UNORDERED_ACCESS,
                )
            } else {
                (energy::GUIDES_READ, D3D12_BARRIER_LAYOUT_SHADER_RESOURCE)
            };
            let texture = test_setup.texture(extent, format, 4, &[0; 64], current_state, write);
            Bound {
                copy: Arc::new(HostTexture::new_for_test(texture, layout.0 as u32)),
                words: None,
                title: std::ptr::null(),
            }
        };
        let samples = bind(DXGI_FORMAT_R11G11B10_FLOAT, false);
        let owners = bind(DXGI_FORMAT_R32_UINT, false);
        let outputs = layer_outputs(LAYER_OUTPUTS.map(|(_, slot)| {
            output_view(
                &list,
                View::Unordered(slot as usize, 0, None),
                |_| Some(bind(DXGI_FORMAT_R32_UINT, true)),
                true,
            )
        }))
        .unwrap();
        test_setup.run();

        let frame = beer().frame(u64::MAX - 10, Knobs::BOOT);
        for layer in [layers::Layer::Water, layers::Layer::Alpha] {
            boot_layer(
                &list,
                frame,
                layer,
                Ok(Layered {
                    samples: samples.clone(),
                    owners: owners.clone(),
                    outputs: outputs.clone(),
                    extent,
                }),
            )
            .unwrap();
        }
        assert!(!list.untouched());
        list.close();
        host.wait_for_t4_test(&[&list]);
        let mut beer = beer();
        let submitted = submitted_boot_frame(&mut beer, frame);
        let workload = beer.work(submitted).unwrap();
        assert_eq!(workload.layer_counts(), (2, 2));
    }

    #[test]
    fn the_verdict_reports_blocked_layers() {
        let mut beer = Beer::new();
        let frame = beer.frame(123, Knobs::BOOT);
        let workload = beer.work(frame).unwrap();
        workload.hit = true;
        workload.reconstructed = true;
        workload.stamp = Some(true);
        workload.completed.energy = 1;
        workload.completed.siblings = program_bit(OPAQUE) | program_bit(MATERIAL);
        for recorded in [true, false] {
            assert_eq!(
                workload
                    .completed
                    .note(BootNote::Producer(Producer::Layer { recorded })),
                None
            );
        }
        workload.log_stamp_verdict();
        assert_eq!(workload.stamp_logged, Some((true, true, 1, 2)));
    }

    #[test]
    fn rr_raw_beer_frame_collects_inverted_reports_without_early_credit() {
        let mut beer = Beer::new();
        let frame = beer.frame(123, Knobs::BOOT);
        let workload = beer.work(frame).unwrap();
        workload.hit = true;
        workload.reconstructed = true;
        assert!(!workload.raw());
        workload.completed.energy = 1;
        workload.completed.siblings = program_bit(OPAQUE) | program_bit(MATERIAL);
        assert!(!workload.raw());
        assert!(beer.completed_stamp(frame.id, true).unwrap().raw());
    }

    #[test]
    fn rr_raw_beer_present_reports_recorded_work_while_stamp_is_pending() {
        let mut beer = Beer::new();
        let frame = beer.frame(14376, Knobs::BOOT);
        let workload = beer.work(frame).unwrap();
        workload.completed.energy = 1;
        workload.completed.layers = 2;
        workload.completed.siblings = program_bit(OPAQUE) | program_bit(MATERIAL);
        workload.hit = true;
        workload.reconstructed = true;

        workload.recorded = workload.completed;
        let table_row = workload.present_row();
        assert_eq!(table_row.reason, Reason::StampPending);
        assert!(table_row.token && table_row.hit_bound && !table_row.engaged);
        assert_eq!(
            (
                table_row.siblings_bound,
                table_row.energy_dispatches,
                table_row.layer_dispatches
            ),
            (2, 1, 2)
        );
        assert_eq!(table_row.stamp_mismatch, 0);

        let mut rejected = *workload;
        rejected.completed.energy = 0;
        assert_eq!(rejected.present_row().reason, Reason::RrRefused);
        let mut tainted = *workload;
        tainted.failure = Some(Taint::Refused("the exposure is not bound"));
        assert_eq!(
            tainted.present_row().reason,
            Reason::Tainted(tainted.failure.unwrap())
        );
        assert!(!tainted.present_row().engaged);

        let mut indirect = *workload;
        indirect.recorded = indirect.completed;
        indirect.completed = BeerPasses::default();
        indirect.pending_reports = 1;
        let table_row = indirect.present_row();
        assert_eq!(table_row.reason, Reason::StampPending);
        assert_eq!(
            (
                table_row.siblings_bound,
                table_row.energy_dispatches,
                table_row.layer_dispatches
            ),
            (2, 1, 2)
        );
        assert!(!table_row.engaged);

        let matched = beer.completed_stamp(frame.id, true).unwrap().present_row();
        assert_eq!(matched.reason, Reason::None);
        assert!(matched.engaged);
        let mismatch = beer.completed_stamp(frame.id, false).unwrap().present_row();
        assert_eq!(mismatch.reason, Reason::Tainted(Taint::Stamp));
        assert!(mismatch.token && mismatch.hit_bound && !mismatch.engaged);
        assert_eq!(mismatch.stamp_mismatch, 1);
    }

    #[test]
    fn rr_raw_beer_never_credits_missing_energy_hit_or_ngx_result() {
        for (energy, hit, reconstructed) in [(0, true, true), (1, false, true), (1, true, false)] {
            let mut beer = Beer::new();
            let frame = beer.frame(124, Knobs::BOOT);
            let workload = beer.work(frame).unwrap();
            workload.completed.energy = energy;
            workload.hit = hit;
            workload.reconstructed = reconstructed;
            workload.completed.siblings = program_bit(OPAQUE) | program_bit(MATERIAL);
            assert!(!beer.completed_stamp(frame.id, true).unwrap().raw());
        }
    }

    #[test]
    fn rr_raw_beer_late_stamp_never_taints_the_current_frame() {
        let mut beer = Beer::new();
        let previous = beer.frame(124, Knobs::BOOT);
        beer.generation += 1;
        let updated = beer.frame(125, Knobs::BOOT);
        assert_eq!(
            beer.completed_stamp(previous.id, false).unwrap().failure,
            Some(Taint::Stamp)
        );
        assert_eq!(beer.work(updated).unwrap().failure, None);
        assert_eq!(beer.work(updated).unwrap().stamp, None);
    }

    #[test]
    fn rr_raw_programs_are_the_translator_set() {
        let mut ours = PROGRAMS;
        let mut theirs = velo_shader::emit::RR_RAW;
        ours.sort_unstable();
        theirs.sort_unstable();
        assert_eq!(ours, theirs);
        assert_eq!(DEFAULT_KEEP, velo_shader::emit::RrRaw::default().keep);
    }

    #[test]
    fn rr_raw_flag_parses_only_its_three_values() {
        for off in [
            None,
            Some(""),
            Some("0"),
            Some("on"),
            Some("true"),
            Some("2"),
            Some("raw"),
        ] {
            assert_eq!(parse_mode(off), Mode::Off, "{off:?}");
        }
        assert_eq!(parse_mode(Some("1")), Mode::Wanted);
        assert_eq!(parse_mode(Some(" 1 ")), Mode::Wanted);
        assert_eq!(parse_mode(Some("arm")), Mode::Arm);
        assert_eq!(parse_mode(Some("ARM")), Mode::Arm);
    }

    #[test]
    fn rr_raw_keep_parses_twelve_bit_hex_only() {
        assert_eq!(parse_keep("444"), Ok(0x444));
        assert_eq!(parse_keep("0x244"), Ok(0x244));
        assert_eq!(parse_keep(" 0X744 "), Ok(0x744));
        assert_eq!(parse_keep("0x440"), Ok(0x440));
        assert_eq!(parse_keep("1"), Ok(1));
        for bad in ["", "0x", "1444", "0x1000", "44g", "-1", "+44", "0x+4"] {
            assert_eq!(parse_keep(bad), Err(KeepError::NotHex12), "{bad:?}");
        }
        for zero in ["0", "000", "0x000", " 0X0 "] {
            assert_eq!(parse_keep(zero), Err(KeepError::AllZero), "{zero:?}");
        }
        assert_eq!(KeepError::AllZero.to_string(), "all_zero");
        assert_eq!(KeepError::NotHex12.to_string(), "not_12_bit_hex");
        assert_eq!(
            KeepError::NeedsDiagnostics.to_string(),
            "needs_diagnostics_build"
        );
        assert_eq!(parse_guides("surfaces"), Some(true));
        assert_eq!(parse_guides("none"), Some(false));
        assert_eq!(parse_guides("on"), None);
        assert_eq!(parse_switch("1"), Some(true));
        assert_eq!(parse_switch("0"), Some(false));
        assert_eq!(parse_switch("yes"), None);
        let knobs = Knobs::from_env(true, Some("0x244"), Some("surfaces"), Some("1"));
        assert_eq!(
            knobs,
            (
                Knobs {
                    keep: 0x244,
                    guides: true,
                    specmv: true
                },
                None
            )
        );
        assert_eq!(
            Knobs::from_env(true, Some("zz"), Some("?"), None),
            (Knobs::BOOT, Some(KeepError::NotHex12))
        );
        assert_eq!(Knobs::from_env(true, None, None, None), (Knobs::BOOT, None));
    }

    #[test]
    fn rr_raw_keep_mask_that_can_make_no_sibling_is_refused_by_name() {
        assert_eq!(
            Knobs::from_env(true, Some("0x000"), None, None),
            (Knobs::BOOT, Some(KeepError::AllZero))
        );
        assert_eq!(
            Knobs::from_env(false, Some("000"), None, None),
            (Knobs::BOOT, Some(KeepError::AllZero))
        );
        assert_eq!(
            keep_refused_line("0x000 \n", KeepError::AllZero, DEFAULT_KEEP),
            "VELO_RR_RAW_KEEP_REFUSED asked=0x000 reason=all_zero keep=444"
        );
        let mut chain = armed_chain(true);
        ready_ledger(&mut chain);
        assert_eq!(chain.ledger.readiness(DEFAULT_KEEP), Reason::None);
        assert_eq!(
            chain.ledger.readiness(0),
            Reason::SiblingPending,
            "which is where a zero mask would leave the boot were it accepted"
        );
    }

    #[test]
    fn rr_raw_build_without_diagnostics_selects_only_the_boot_settings() {
        assert_eq!(
            Knobs::from_env(false, Some("0x244"), Some("surfaces"), Some("1")),
            (Knobs::BOOT, Some(KeepError::NeedsDiagnostics))
        );
        assert_eq!(
            Knobs::from_env(false, Some("444"), Some("surfaces"), Some("1")),
            (Knobs::BOOT, None)
        );
        assert_eq!(
            Knobs::from_env(true, Some("0x244"), None, None).0.keep,
            0x244,
            "the same value is taken by a diagnostics build"
        );
        for setting in ["off", "none", "0", "false", " OFF "] {
            let (knobs, rejected) = Knobs::from_env(false, None, Some(setting), None);
            assert_eq!(
                knobs,
                Knobs {
                    guides: false,
                    ..Knobs::BOOT
                }
            );
            assert_eq!(rejected, None);
            assert!(knobs.selectable(
                false,
                Request {
                    guides: Some(false),
                    ..Request::default()
                }
            ));
            assert!(!knobs.selectable(
                false,
                Request {
                    guides: Some(true),
                    ..Request::default()
                }
            ));
        }
        let boot = Knobs::from_env(false, None, None, None).0;
        assert!(boot.guides);
        assert!(boot.selectable(false, Request::default()));
        assert!(boot.selectable(
            false,
            Request {
                keep: Some(DEFAULT_KEEP),
                guides: Some(true),
                specmv: Some(false),
                ..Request::default()
            }
        ));
        let diagnostic = Request {
            keep: Some(0x244),
            guides: Some(false),
            specmv: Some(true),
            ..Request::default()
        };
        assert!(!boot.selectable(
            false,
            Request {
                keep: diagnostic.keep,
                ..Request::default()
            }
        ));
        assert!(!boot.selectable(
            false,
            Request {
                guides: diagnostic.guides,
                ..Request::default()
            }
        ));
        assert!(!boot.selectable(
            false,
            Request {
                specmv: diagnostic.specmv,
                ..Request::default()
            }
        ));
        assert!(boot.selectable(true, diagnostic));
    }

    #[test]
    fn rr_raw_token_packs_and_unpacks_every_field() {
        let token = Token {
            title_frame: 0xfffe_1234,
            serial: 0xbeef,
            raw: true,
            issued: true,
            knobs: Knobs {
                keep: 0x744,
                guides: true,
                specmv: true,
            },
        };
        assert_eq!(Token::unpack(token.pack()), token);
        let plain = Token {
            title_frame: 63,
            serial: 1,
            raw: false,
            issued: true,
            knobs: Knobs::BOOT,
        };
        assert_eq!(Token::unpack(plain.pack()), plain);
        assert_eq!(Token::unpack(0), Token::STOCK);
        assert!(!Token::STOCK.raw);
    }

    #[test]
    fn rr_raw_precedence_follows_the_table_row_by_row() {
        let mut unarmed = Chain::new();
        ready_ledger(&mut unarmed);
        assert!(!unarmed.issue(1, STEADY).raw);
        assert_eq!(unarmed.reason, Reason::NotArmed);

        let mut failed_arm = Chain::new();
        failed_arm.arm(false, true, Knobs::BOOT);
        ready_ledger(&mut failed_arm);
        assert!(!failed_arm.issue(1, STEADY).raw);
        assert_eq!(failed_arm.reason, Reason::NotArmed);

        let mut not_wanted = armed_chain(false);
        ready_ledger(&mut not_wanted);
        assert!(!not_wanted.issue(1, STEADY).raw);
        assert_eq!(not_wanted.reason, Reason::NotWanted);

        let mut waiting = armed_chain(true);
        for pass in HostPass::ALL {
            waiting.ledger.host(pass, true);
        }
        assert!(!waiting.issue(1, STEADY).raw);
        assert_eq!(waiting.reason, Reason::SiblingPending);

        let mut not_ready = armed_chain(true);
        ready_ledger(&mut not_ready);
        not_ready
            .ledger
            .sibling(WATER, 0, DEFAULT_KEEP, Err(Refusal::Abi("user_data")));
        assert!(!not_ready.issue(1, STEADY).raw);
        assert_eq!(
            not_ready.reason.to_string(),
            "not_ready:sibling:049459e0c78e0d50:abi:user_data"
        );

        let mut not_denoising = armed_chain(true);
        ready_ledger(&mut not_denoising);
        assert!(
            !not_denoising
                .issue(
                    1,
                    Inputs {
                        rr_denoising: false,
                        ..STEADY
                    }
                )
                .raw
        );
        assert_eq!(not_denoising.reason, Reason::RrNotDenoising);

        let mut broken = armed_chain(true);
        ready_ledger(&mut broken);
        assert!(
            !broken
                .issue(
                    1,
                    Inputs {
                        rr_broken: true,
                        ..STEADY
                    }
                )
                .raw
        );
        assert_eq!(broken.reason, Reason::RrBroken);

        let mut dwelling = engaged_chain();
        assert!(
            !dwelling
                .issue(
                    2,
                    Inputs {
                        rr_denoising: false,
                        ..at(10)
                    }
                )
                .raw
        );
        assert!(!dwelling.issue(3, at(11)).raw);
        assert_eq!(dwelling.reason, Reason::Dwell);

        let mut raw_value = armed_chain(true);
        ready_ledger(&mut raw_value);
        let token = raw_value.issue(7, STEADY);
        assert!(token.raw);
        assert_eq!(raw_value.reason, Reason::None);
        assert_eq!(token.knobs, Knobs::BOOT);
        assert_eq!(token.title_frame, 7);
    }

    #[test]
    fn rr_raw_not_ready_outranks_rr_state_and_rr_state_outranks_dwell() {
        let mut chain = armed_chain(true);
        for pass in HostPass::ALL {
            chain.ledger.host(pass, true);
        }
        chain.issue(
            1,
            Inputs {
                rr_denoising: false,
                rr_broken: true,
                ..STEADY
            },
        );
        assert_eq!(chain.reason, Reason::SiblingPending);

        let mut chain = engaged_chain();
        chain.issue(
            2,
            Inputs {
                rr_denoising: false,
                ..at(5)
            },
        );
        chain.issue(
            3,
            Inputs {
                rr_denoising: false,
                ..at(6)
            },
        );
        assert_eq!(chain.reason, Reason::RrNotDenoising);
        chain.issue(
            4,
            Inputs {
                rr_broken: true,
                ..at(7)
            },
        );
        assert_eq!(chain.reason, Reason::RrBroken);
    }

    #[test]
    fn rr_raw_energy_pass_absent_means_ready_is_false() {
        let mut chain = armed_chain(true);
        for pass in [HostPass::Water, HostPass::Alpha, HostPass::Distance] {
            chain.ledger.host(pass, true);
        }
        for digest in PROGRAMS {
            chain
                .ledger
                .sibling(digest, DEFAULT_KEEP, DEFAULT_KEEP, Ok(()));
        }
        for frame in 0..300 {
            assert!(
                !chain.issue(frame, at(u64::from(frame))).raw,
                "frame {frame}"
            );
        }
        assert_eq!(chain.reason.to_string(), "not_ready:host_pso:energy");
        assert_eq!(chain.counters.raw_tokens, 0);

        chain.ledger.host(HostPass::Energy, false);
        assert!(!chain.issue(300, at(300)).raw);
        chain.ledger.host(HostPass::Energy, true);
        assert!(
            !chain.issue(301, at(301)).raw,
            "a failed host pass keeps the boot stock"
        );

        let mut with_energy = armed_chain(true);
        ready_ledger(&mut with_energy);
        assert!(
            with_energy.issue(0, STEADY).raw,
            "positive control: the same ledger with the energy pass is ready"
        );
    }

    #[test]
    fn rr_raw_own_compaction_off_stands_down_with_its_own_reason() {
        let mut chain = armed_chain(true);
        ready_ledger(&mut chain);
        chain.ledger.unavailable(Piece::OwnCompactionOff);
        for frame in 0..300 {
            assert!(
                !chain.issue(frame, at(u64::from(frame))).raw,
                "frame {frame}"
            );
            assert!(!chain.asked, "the title is never asked for the raw state");
        }
        assert_eq!(chain.reason.to_string(), "not_ready:own_compaction_off");
        assert_eq!(chain.counters.raw_tokens, 0);
        assert_eq!(
            chain.counters.tainted_frames, 0,
            "a stand-down, not a frame tainted forever"
        );

        let mut with_compaction = armed_chain(true);
        ready_ledger(&mut with_compaction);
        assert!(
            with_compaction.issue(0, STEADY).raw,
            "positive control: the same ledger with own compaction on is ready"
        );
    }

    #[test]
    fn rr_raw_refused_sibling_keeps_the_boot_stock_and_pending_says_so() {
        for rejected in PROGRAMS {
            let mut chain = armed_chain(true);
            for pass in HostPass::ALL {
                chain.ledger.host(pass, true);
            }
            assert_eq!(chain.ledger.readiness(DEFAULT_KEEP), Reason::SiblingPending);
            for digest in PROGRAMS {
                let result = if digest == rejected {
                    Err(Refusal::PsoRefused)
                } else {
                    Ok(())
                };
                chain
                    .ledger
                    .sibling(digest, DEFAULT_KEEP, DEFAULT_KEEP, result);
            }
            assert!(!chain.issue(1, STEADY).raw, "{rejected:016x}");
            assert_eq!(
                chain.reason,
                Reason::NotReady(Piece::Sibling(rejected, Refusal::PsoRefused))
            );
            chain
                .ledger
                .sibling(rejected, DEFAULT_KEEP, DEFAULT_KEEP, Ok(()));
            assert!(
                !chain.issue(2, at(500)).raw,
                "{rejected:016x}: a later success does not undo a refusal"
            );
        }
    }

    #[test]
    fn rr_raw_water_program_made_later_and_refused_ends_raw() {
        let mut chain = engaged_chain();
        assert!(chain.issue(2, at(1)).raw);
        chain
            .ledger
            .sibling(WATER_SSR, 0, DEFAULT_KEEP, Err(Refusal::NoDxil));
        assert!(!chain.issue(3, at(2)).raw);
        assert_eq!(
            chain.reason.to_string(),
            "not_ready:sibling:11276d0c8bbe180a:no_dxil"
        );
        assert_eq!(chain.counters.falls, 1);
        assert!(!chain.issue(4, at(10_000)).raw);
    }

    #[test]
    fn rr_raw_ring_keeps_the_last_four_tokens_by_title_frame() {
        let mut chain = engaged_chain();
        for frame in 2..=6 {
            chain.issue(frame, at(u64::from(frame)));
        }
        let entries = |chain: &Chain| {
            let mut retained: Vec<(u16, u32)> = chain
                .ring
                .iter()
                .filter(|token| token.issued)
                .map(|token| (token.serial, token.title_frame))
                .collect();
            retained.sort_unstable();
            retained
        };
        assert_eq!(entries(&chain), vec![(3, 3), (4, 4), (5, 5), (6, 6)]);
        assert_eq!(chain.slot_of(2), None, "the fifth token back is gone");
        assert_eq!(
            chain.slot_of(3).map(|slot| chain.ring[slot].serial),
            Some(3)
        );
        chain.issue(3, at(7));
        assert_eq!(entries(&chain), vec![(4, 4), (5, 5), (6, 6), (7, 3)]);
    }

    #[test]
    fn rr_raw_repeated_entry_value_is_the_same_frame() {
        let mut chain = engaged_chain();
        let first = chain.issue(9, at(1));
        let (transitions, streak, raw_tokens) = (
            chain.counters.transitions,
            chain.streak,
            chain.counters.raw_tokens,
        );
        for present in 2..40 {
            assert_eq!(chain.issue(9, at(present)), first, "present {present}");
        }
        assert_eq!(chain.serial, first.serial);
        assert_eq!(
            (
                chain.counters.transitions,
                chain.streak,
                chain.counters.raw_tokens
            ),
            (transitions, streak, raw_tokens)
        );
        assert!(
            !chain.probe().settled(true),
            "a counter that stands still never settles a request"
        );

        let following = chain.issue(10, at(40));
        assert_eq!(
            following.serial,
            first.serial.wrapping_add(1),
            "the negative control: a new value is a new frame"
        );
        assert_eq!(chain.streak, streak + 1);
    }

    #[test]
    fn rr_raw_repeated_entry_value_still_stands_down_when_rr_is_lost() {
        let mut chain = engaged_chain();
        let raw_value = chain.issue(9, at(1));
        assert!(raw_value.raw);
        let stock = chain.issue(
            9,
            Inputs {
                rr_denoising: false,
                ..at(2)
            },
        );
        assert!(
            !stock.raw,
            "a frozen counter must not freeze a raw decision"
        );
        assert_eq!(stock.serial, raw_value.serial.wrapping_add(1));
        assert_eq!(chain.counters.transitions, 1);
        assert_eq!(chain.counters.falls, 1);
        assert_eq!(
            chain.slot_of(9).map(|slot| chain.ring[slot].serial),
            Some(stock.serial),
            "the newer token replaces the older one for that value"
        );
        assert_eq!(chain.check_prepass(9), TokenCheck::Match);
        assert_eq!(chain.counters.token_mismatches, 0);
    }

    #[test]
    fn rr_raw_prepass_counter_matches_only_the_value_its_token_was_issued_with() {
        let mut chain = engaged_chain();
        chain.issue(20, at(1));
        assert_eq!(chain.check_prepass(20), TokenCheck::Match);
        assert_eq!(
            (chain.counters.token_lags, chain.counters.token_mismatches),
            (0, 0)
        );
        assert_eq!(
            chain.check_prepass(21),
            TokenCheck::Mismatch,
            "the negative control: one ahead belongs to no token"
        );
        assert_eq!(chain.counters.token_mismatches, 1);
        assert_eq!(chain.counters.tainted_frames, 1);

        let mut chain = engaged_chain();
        chain.issue(20, at(1));
        assert_eq!(
            chain.check_prepass(19),
            TokenCheck::Mismatch,
            "one behind belongs to no token either"
        );
        assert_eq!(
            stray_line(1, Some(19), chain.ring_values()),
            "VELO_RR_RAW_UNEXPLAINED n=1 value=19 ring=-,-,1,20"
        );
    }

    #[test]
    fn rr_raw_prepass_of_an_older_token_in_the_ring_is_late_not_wrong() {
        let mut chain = engaged_chain();
        chain.issue(30, at(1));
        chain.issue(31, at(2));
        assert_eq!(chain.check_prepass(31), TokenCheck::Match);
        assert_eq!(chain.check_prepass(30), TokenCheck::Lagged);
        assert_eq!(
            (
                chain.counters.token_lags,
                chain.counters.token_mismatches,
                chain.counters.tainted_frames
            ),
            (1, 0, 0)
        );
    }

    #[test]
    fn rr_raw_frame_values_are_matched_as_published_without_a_mask() {
        let mut chain = engaged_chain();
        for value in [63, 0, 234, 235, 64, 0xffff, 0] {
            chain.issue(value, at(1));
            assert_eq!(chain.check_prepass(value), TokenCheck::Match, "{value}");
        }
        assert_eq!(chain.counters.token_mismatches, 0);
        assert_eq!(
            chain.check_prepass(0x1_0000),
            TokenCheck::Mismatch,
            "the negative control: a value never published"
        );
    }

    #[test]
    fn rr_raw_resolve_without_its_prepass_taints_as_unverified_when_the_token_leaves_the_ring() {
        let mut chain = engaged_chain();
        let first = chain.issue(100, at(1));
        assert!(first.raw);
        assert_eq!(
            chain.sight(Some(100), Sight::Resolve),
            first,
            "the resolve carries the counter its own frame published"
        );
        for frame in 101..104 {
            assert!(
                chain.issue(frame, at(1)).raw,
                "the token is still in the ring of {RING}"
            );
        }
        assert_eq!(chain.counters.tainted_frames, 0);
        assert!(
            !chain.issue(104, at(1)).raw,
            "the unverified token left the ring"
        );
        assert_eq!(chain.reason, Reason::Tainted(Taint::Unverified));
        assert_eq!(chain.judged, Some(Taint::Unverified));

        let mut verified = engaged_chain();
        let first = verified.issue(100, at(1));
        assert_eq!(verified.sight(Some(100), Sight::Resolve), first);
        for frame in 101..103 {
            verified.issue(frame, at(1));
        }
        assert_eq!(
            verified.check_prepass(100),
            TokenCheck::Lagged,
            "the prepass arrives two tokens late and still pairs by value"
        );
        evaluate(&mut verified, first);
        for frame in 103..108 {
            assert!(
                verified.issue(frame, at(1)).raw,
                "the control: a prepass seen before ring exit keeps the chain raw"
            );
        }
        assert_eq!(verified.counters.tainted_frames, 0);
    }

    #[test]
    fn rr_raw_prepass_without_the_opaque_resolve_taints_as_disobeyed() {
        let mut chain = engaged_chain();
        chain.issue(100, at(1));
        assert_eq!(chain.check_prepass(100), TokenCheck::Match);
        for frame in 101..104 {
            assert!(chain.issue(frame, at(1)).raw);
        }
        assert!(!chain.issue(104, at(1)).raw);
        assert_eq!(chain.reason, Reason::Tainted(Taint::TitleDisobeyed));

        let mut idle = engaged_chain();
        for frame in 100..110 {
            assert!(
                idle.issue(frame, at(1)).raw,
                "the control: a token with neither pass seen is not judged"
            );
        }
    }

    #[test]
    fn rr_raw_token_is_found_by_the_value_a_pass_carries_not_by_record_order() {
        let mut chain = engaged_chain();
        let issue_result = chain.issue(62, at(1));
        let result = chain.issue(63, at(1));
        let outcome = chain.issue(0, at(1));
        assert_eq!(chain.token_of(Some(62)), issue_result);
        assert_eq!(chain.token_of(Some(63)), result);
        assert_eq!(chain.token_of(Some(0)), outcome);
        assert_eq!(
            chain.token_of(Some(900)),
            outcome,
            "a value no token has falls back to the latest token"
        );
        assert_eq!(chain.token_of(None), outcome);
        assert_eq!(
            chain.counters.token_mismatches, 0,
            "looking a token up counts nothing"
        );
        assert_eq!(
            chain.sight(Some(900), Sight::Resolve),
            Token::STOCK,
            "an unexplained resolve marks no token"
        );
        assert_eq!(chain.counters.token_mismatches, 1, "and is counted");
    }

    #[test]
    fn rr_raw_refusal_reason_prints_as_one_word() {
        let reason = Reason::Tainted(Taint::Refused(
            "no raw trace matches this frame, depth and jitter",
        ));
        assert_eq!(
            reason.to_string(),
            "tainted:no_raw_trace_matches_this_frame__depth_and_jitter"
        );
        assert_eq!(
            Reason::Tainted(Taint::Unverified).to_string(),
            "tainted:unverified"
        );
    }

    #[test]
    fn rr_raw_prepass_of_the_frame_before_a_flip_keeps_its_own_decision() {
        let mut chain = armed_chain(false);
        ready_ledger(&mut chain);
        let stock = chain.issue(40, STEADY);
        chain.set_wanted(true).unwrap();
        let raw_value = chain.issue(41, at(1));
        assert!(raw_value.raw && !stock.raw);
        assert_eq!(chain.check_prepass(41), TokenCheck::Match);
        assert_eq!(chain.sight(Some(41), Sight::Resolve), raw_value);
        evaluate(&mut chain, raw_value);
        assert_eq!(
            chain.token_of(Some(40)),
            stock,
            "a pass of frame 40 recorded after the next hook call keeps the stock decision"
        );
        assert_eq!(
            chain.check_prepass(40),
            TokenCheck::Lagged,
            "and is late, not half raw"
        );
        assert_eq!(
            (
                chain.counters.tainted_frames,
                chain.counters.token_mismatches
            ),
            (0, 0)
        );
        for frame in 42..50 {
            let token = chain.issue(frame, at(1));
            assert!(token.raw, "the flip settles with one lagged prepass");
            chain.sight(Some(frame), Sight::Prepass);
            chain.sight(Some(frame), Sight::Resolve);
            evaluate(&mut chain, token);
        }
        assert!(chain.probe().settled(true));
        assert_eq!(
            chain.check_prepass(900),
            TokenCheck::Mismatch,
            "the negative control: a value no token explains"
        );
        assert_eq!(chain.counters.tainted_frames, 1);
    }

    #[test]
    fn rr_raw_token_stays_stock_until_three_clean_frames_were_seen_in_the_asked_state() {
        let mut chain = confirming_chain();
        let mut raw_at = None;
        for record in 10..30 {
            let token = clean_frame(&mut chain, record);
            assert!(
                chain.asked,
                "the title is asked for the raw state from the first ready token"
            );
            if token.raw {
                raw_at = Some(record);
                break;
            }
            assert_eq!(chain.reason, Reason::Confirming);
        }
        assert_eq!(
            raw_at,
            Some(10 + CONFIRM_FRAMES + RING as u32 - 1),
            "three clean frames, each judged when it leaves the ring of four"
        );
        assert_eq!(chain.epoch, 1);

        let mut silent = confirming_chain();
        for record in 10..40 {
            assert!(
                !silent.issue(record, at(u64::from(record))).raw,
                "the negative control: asked, nothing observed, never raw"
            );
        }
        assert_eq!(silent.reason, Reason::Confirming);
    }

    #[test]
    fn rr_raw_mixed_frame_restarts_the_confirmation_run() {
        for mixed in [
            Sight::StockOnly,
            Sight::SsrVariant,
            Sight::PartialTrace,
            Sight::Blocked,
        ] {
            let mut chain = confirming_chain();
            clean_frame(&mut chain, 10);
            clean_frame(&mut chain, 11);
            clean_frame(&mut chain, 12);
            chain.sight(Some(12), mixed);
            for record in 13..(13 + CONFIRM_FRAMES + RING as u32 - 1) {
                assert!(
                    !clean_frame(&mut chain, record).raw,
                    "{mixed:?} on frame 12 voids the run at entry {record}"
                );
            }
            assert!(clean_frame(&mut chain, 13 + CONFIRM_FRAMES + RING as u32 - 1).raw);
            assert_eq!(chain.counters.mixed_frames, 1);
        }

        let mut no_prepass = confirming_chain();
        for record in 10..30 {
            let token = no_prepass.issue(record, at(u64::from(record)));
            no_prepass.sight(Some(record), Sight::Resolve);
            assert!(
                !token.raw,
                "a frame whose opaque prepass never showed is the screen-space variant, not a clean frame"
            );
        }
    }

    #[test]
    fn rr_raw_blocked_frames_never_engage_and_stand_down_at_the_limit() {
        let mut chain = confirming_chain();
        for record in 0..MIXED_LIMIT + RING as u32 {
            assert!(
                !chain.issue(record, at(u64::from(record))).raw,
                "entry {record}"
            );
            chain.sight(Some(record), Sight::Prepass);
            chain.sight(Some(record), Sight::Resolve);
            chain.sight(Some(record), Sight::Blocked);
        }
        assert_eq!(chain.counters.mixed_frames, u64::from(MIXED_LIMIT));
        assert!(!chain.issue(1000, at(1000)).raw);
        assert_eq!(chain.reason.to_string(), "not_ready:unconfirmed");
        assert!(!chain.asked, "the title is no longer held in the raw state");
        assert_eq!(chain.counters.tainted_frames, 0);

        assert!(chain.set_wanted(true).is_ok());
        chain.issue(1001, at(1001));
        assert!(chain.asked, "asking for rr_raw again retries");

        let mut valued = confirming_chain();
        let engaged =
            (0..MIXED_LIMIT + RING as u32).any(|record| clean_frame(&mut valued, record).raw);
        assert!(
            engaged,
            "positive control: the same frames without the blocked sight engage"
        );
    }

    #[test]
    fn rr_raw_three_short_raw_runs_stand_down_instead_of_tainting_forever() {
        let run = |raw_tokens: u32, falls: u32| {
            let mut chain = engaged_chain();
            let (mut record, mut present) = (2, 10);
            for _ in 0..falls {
                for _ in 1..raw_tokens {
                    assert!(chain.issue(record, at(present)).raw);
                    record += 1;
                    present += 1;
                }
                assert!(chain.taint(Taint::Refused("no rays")));
                assert!(!chain.issue(record, at(present)).raw);
                present += DWELL_PRESENTS;
                chain.issue(record + 1, at(present));
                record += 2;
                present += 1;
            }
            chain
        };
        let short = run(1, SHORT_FALLS);
        assert!(!short.current.raw);
        assert_eq!(short.reason.to_string(), "not_ready:refusing:no_rays");
        assert!(!short.asked);
        assert_eq!(short.counters.falls, u64::from(SHORT_FALLS));

        let almost = run(1, SHORT_FALLS - 1);
        assert!(
            almost.current.raw,
            "one fall fewer returns to raw after the dwell"
        );

        let long = run(SETTLE_TOKENS, SHORT_FALLS + 2);
        assert!(
            long.current.raw,
            "positive control: falls after settled raw runs keep returning"
        );
    }

    #[test]
    fn rr_raw_frame_numbers_do_not_wrap_with_the_serial() {
        let mut chain = armed_chain(false);
        chain.serial = u16::MAX - 1;
        let tokens = [1, 2, 3].map(|record| chain.issue(record, STEADY));
        assert_eq!(tokens.map(|token| token.serial), [u16::MAX, 0, 1]);
        assert_eq!(tokens.map(|token| chain.frame_of(token)), [1, 2, 3]);
    }

    #[test]
    fn rr_raw_frames_of_an_older_epoch_do_not_confirm_the_new_one() {
        let mut chain = confirming_chain();
        clean_frame(&mut chain, 10);
        clean_frame(&mut chain, 11);
        clean_frame(&mut chain, 12);
        chain.set_wanted(false).unwrap();
        assert!(!chain.issue(13, at(13)).raw);
        assert!(!chain.asked);
        chain.set_wanted(true).unwrap();
        let mut raw_at = None;
        for record in 14..40 {
            if clean_frame(&mut chain, record).raw {
                raw_at = Some(record);
                break;
            }
        }
        assert_eq!(chain.epoch, 3);
        assert_eq!(
            raw_at,
            Some(14 + CONFIRM_FRAMES + RING as u32 - 1),
            "only frames issued after the last change count"
        );
    }

    #[test]
    fn rr_raw_stock_only_program_on_a_raw_frame_taints_it_at_once() {
        let mut chain = engaged_chain();
        let token = chain.issue(50, at(1));
        assert_eq!(chain.sight(Some(50), Sight::StockOnly), token);
        assert!(chain.seen[usize::from(token.serial) % RING].stock_only);
        for record in 51..54 {
            chain.issue(record, at(1));
        }
        assert!(
            !chain.issue(54, at(1)).raw,
            "judged as disobeyed when it leaves the ring"
        );
        assert_eq!(chain.reason, Reason::Tainted(Taint::TitleDisobeyed));
    }

    #[test]
    fn rr_raw_compute_form_frame_is_counted_and_not_disobeyed() {
        let mut chain = engaged_chain();
        let token = chain.issue(50, at(1));
        for sight in [Sight::Prepass, Sight::Resolve, Sight::ComputeForm] {
            assert_eq!(chain.sight(Some(50), sight), token);
        }
        evaluate(&mut chain, token);
        let raw_token = chain.issue(51, at(1));
        for sight in [Sight::Prepass, Sight::Resolve] {
            chain.sight(Some(51), sight);
        }
        evaluate(&mut chain, raw_token);
        for record in 52..55 {
            clean_frame(&mut chain, record);
        }
        assert!(chain.current.raw, "frame 50 left the ring raw");
        assert_eq!(
            (
                chain.counters.compute_form_frames,
                chain.counters.mixed_frames
            ),
            (1, 0)
        );
        assert!(raw_token.raw);
        let mut control = engaged_chain();
        control.issue(50, at(1));
        for sight in [Sight::Prepass, Sight::Resolve, Sight::StockOnly] {
            control.sight(Some(50), sight);
        }
        for record in 51..55 {
            clean_frame(&mut control, record);
        }
        assert_eq!(
            control.reason,
            Reason::Tainted(Taint::TitleDisobeyed),
            "the same program listed stock-only taints the frame"
        );
        assert_eq!(control.counters.compute_form_frames, 0);
    }

    #[test]
    fn rr_raw_stock_only_list_is_data_amended_without_a_code_change() {
        assert_eq!(
            role_in(COMPUTE_TRACE, &STOCK_ONLY),
            Some(Role::ComputeTrace)
        );
        assert_eq!(
            role_in(SPATIAL_FILTER, &STOCK_ONLY),
            Some(Role::ComputeForm)
        );
        assert_eq!(
            role_in(0x7188_3e40_620a_567a, &STOCK_ONLY),
            Some(Role::StockOnly)
        );
        assert_eq!(role_in(SSR_VARIANT, &STOCK_ONLY), Some(Role::SsrVariant));
        assert_eq!(role_in(OPAQUE, &STOCK_ONLY), Some(Role::Prepass));
        assert_eq!(role_in(RESOLVE, &STOCK_ONLY), Some(Role::Resolve));
        assert_eq!(role_in(WATER_RESOLVE, &STOCK_ONLY), Some(Role::Water));
        assert_eq!(role_in(ALPHA_RESOLVE, &STOCK_ONLY), Some(Role::Alpha));
        assert_eq!(role_in(WATER, &STOCK_ONLY), Some(Role::Sibling));
        assert_eq!(role_in(0x5701_473f_4641_b30f, &STOCK_ONLY), None);
        let amended = amend_stock_only(
            &STOCK_ONLY,
            "+63381c3250b287fa, ff6fdf23ce0b9048,-71883e40620a567a",
        )
        .unwrap();
        assert_eq!(role_in(COMPUTE_TRACE, &amended), Some(Role::StockOnly));
        assert_eq!(role_in(SPATIAL_FILTER, &amended), Some(Role::StockOnly));
        assert_eq!(role_in(0x7188_3e40_620a_567a, &amended), None);
        assert_eq!(amended.len(), STOCK_ONLY.len() + 1);
        assert_eq!(amend_stock_only(&STOCK_ONLY, "").unwrap(), STOCK_ONLY);
        assert_eq!(
            amend_stock_only(&STOCK_ONLY, "+63381c32"),
            Err("63381c32".to_owned())
        );
        assert!(amend_stock_only(&STOCK_ONLY, "zz381c3250b287fa").is_err());
        assert_eq!(
            stock_only_line(&[COMPUTE_TRACE, SPATIAL_FILTER]),
            "VELO_RR_RAW_STOCK_ONLY n=2 list=63381c3250b287fa,ff6fdf23ce0b9048"
        );
    }

    #[test]
    fn rr_raw_repeated_hook_entry_judges_no_frame_still_in_the_ring() {
        let mut chain = engaged_chain();
        let first = chain.issue(100, at(1));
        chain.sight(Some(100), Sight::Resolve);
        for frame in 101..104 {
            chain.issue(frame, at(1));
        }
        for _ in 0..5 {
            assert!(
                chain.issue(103, at(1)).raw,
                "the same entry again issues no token, so nothing leaves the ring"
            );
        }
        assert!(!chain.seen[usize::from(first.serial) % RING].judged);
        assert!(!chain.issue(104, at(1)).raw);
    }

    #[test]
    fn rr_raw_fault_parses_its_four_forms_and_refuses_only_the_named_sibling() {
        assert_eq!(parse_fault("energy"), Some(Fault::Energy));
        assert_eq!(parse_fault("tint"), Some(Fault::Tint));
        assert_eq!(parse_fault(" stamp\n"), Some(Fault::Stamp));
        let opaque = parse_fault("sibling:fd8393c7");
        assert_eq!(
            opaque,
            Some(Fault::Sibling {
                prefix: 0xfd83_93c7,
                digits: 8
            })
        );
        for bad in [
            "",
            "sibling:",
            "sibling:xyz",
            "sibling:+1",
            "sibling:00000000000000000",
            "cut",
            "Energy",
        ] {
            assert_eq!(parse_fault(bad), None, "{bad:?}");
        }
        assert_eq!(faulted(opaque, OPAQUE, Ok(())), Err(Refusal::Fault));
        assert_eq!(
            faulted(opaque, WATER, Ok(())),
            Ok(()),
            "the negative control: another program is left alone"
        );
        assert_eq!(
            faulted(parse_fault("sibling:fd8393c7f4e0e3da"), OPAQUE, Ok(())),
            Err(Refusal::Fault)
        );
        assert_eq!(faulted(Some(Fault::Energy), OPAQUE, Ok(())), Ok(()));
        assert_eq!(
            faulted(None, OPAQUE, Err(Refusal::NoDxil)),
            Err(Refusal::NoDxil)
        );

        let mut chain = armed_chain(true);
        ready_ledger(&mut chain);
        chain
            .ledger
            .sibling(OPAQUE, 0, DEFAULT_KEEP, faulted(opaque, OPAQUE, Ok(())));
        assert!(!chain.issue(1, STEADY).raw);
        assert_eq!(
            chain.reason.to_string(),
            "not_ready:sibling:fd8393c7f4e0e3da:fault"
        );
    }

    #[test]
    fn rr_raw_prepass_check_matches_lags_and_taints_on_mismatch() {
        let mut chain = engaged_chain();
        chain.issue(2, at(1));
        assert_eq!(chain.check_prepass(2), TokenCheck::Match);
        assert_eq!(chain.check_prepass(1), TokenCheck::Lagged);
        assert_eq!(chain.counters.token_lags, 1);
        assert_eq!(chain.counters.tainted_frames, 0);

        assert_eq!(chain.check_prepass(40), TokenCheck::Mismatch);
        assert_eq!(chain.counters.token_mismatches, 1);
        assert_eq!(chain.counters.tainted_frames, 1);
        assert!(
            chain.begin_eval(chain.current).reset,
            "a tainted frame resets RR on the next evaluate"
        );
        assert!(!chain.issue(3, at(2)).raw);
        assert_eq!(chain.reason, Reason::Tainted(Taint::TokenMismatch));

        let mut stock_then_raw = armed_chain(false);
        ready_ledger(&mut stock_then_raw);
        stock_then_raw.issue(1, STEADY);
        stock_then_raw.set_wanted(true).unwrap();
        stock_then_raw.issue(2, at(1));
        assert_eq!(
            stock_then_raw.check_prepass(1),
            TokenCheck::Lagged,
            "the stock frame's own prepass recorded under a raw token belongs to the stock frame"
        );
        assert_eq!(stock_then_raw.counters.tainted_frames, 0);

        let mut unissued = armed_chain(true);
        assert_eq!(
            unissued.check_prepass(5),
            TokenCheck::Match,
            "before the first token every frame is stock and nothing is compared"
        );
        assert_eq!(unissued.counters.token_mismatches, 0);
    }

    #[test]
    fn rr_raw_taint_is_counted_once_per_frame_and_ignored_on_stock_frames() {
        let mut chain = engaged_chain();
        assert!(chain.taint(Taint::TitleDisobeyed));
        assert!(chain.taint(Taint::Stamp));
        assert_eq!(chain.counters.tainted_frames, 1);
        assert!(!chain.issue(2, at(1)).raw);
        assert_eq!(chain.reason, Reason::Tainted(Taint::TitleDisobeyed));
        assert!(
            !chain.taint(Taint::Binding),
            "a stock frame has nothing raw to taint"
        );
        assert_eq!(chain.counters.tainted_frames, 1);
        assert_eq!(
            chain.falls,
            vec![(Reason::Tainted(Taint::TitleDisobeyed), 1)]
        );
    }

    #[test]
    fn rr_raw_dwell_holds_stock_for_120_presents_after_an_automatic_fall() {
        let mut chain = engaged_chain();
        assert!(
            !chain
                .issue(
                    2,
                    Inputs {
                        rr_denoising: false,
                        ..at(100)
                    }
                )
                .raw
        );
        for present in 101..100 + DWELL_PRESENTS {
            assert!(!chain.issue(3, at(present)).raw, "present {present}");
            assert_eq!(chain.reason, Reason::Dwell);
        }
        assert!(chain.issue(4, at(100 + DWELL_PRESENTS)).raw);
        assert_eq!(chain.counters.falls, 1);
        assert_eq!(chain.counters.transitions, 2);
    }

    fn transitions_while_rr_flaps(chain: &mut Chain) -> Vec<u64> {
        let mut transitions = Vec::new();
        let mut was = chain.current.raw;
        let mut note = |present: u64, raw_value: bool, transitions: &mut Vec<u64>| {
            if raw_value != was {
                transitions.push(present);
                was = raw_value;
            }
        };
        for present in 1..200u64 {
            let raw_value = chain.issue(present as u32, at(present)).raw;
            note(present, raw_value, &mut transitions);
        }
        for present in 200..800u64 {
            let rr_denoising = (present / 5) % 2 == 1;
            let raw_value = chain
                .issue(
                    present as u32,
                    Inputs {
                        rr_denoising,
                        ..at(present)
                    },
                )
                .raw;
            note(present, raw_value, &mut transitions);
        }
        for present in 800..1200u64 {
            let raw_value = chain.issue(present as u32, at(present)).raw;
            note(present, raw_value, &mut transitions);
        }
        transitions
    }

    #[test]
    fn rr_raw_flapping_rr_gives_at_most_one_transition_per_120_presents() {
        let mut chain = engaged_chain();
        let transitions = transitions_while_rr_flaps(&mut chain);
        assert_eq!(
            transitions.first(),
            Some(&200),
            "the chain falls on the first frame RR is not denoising"
        );
        for pair in transitions.windows(2) {
            assert!(
                pair[1] - pair[0] >= DWELL_PRESENTS,
                "transitions at presents {} and {}",
                pair[0],
                pair[1]
            );
        }
        assert_eq!(
            transitions,
            vec![200, 794 + DWELL_PRESENTS],
            "one fall, one return 120 presents after RR was last off"
        );
        assert!(chain.current.raw);
    }

    #[test]
    fn rr_raw_requested_transitions_skip_the_dwell() {
        let mut chain = engaged_chain();
        chain.issue(
            2,
            Inputs {
                rr_denoising: false,
                ..at(10)
            },
        );
        assert!(!chain.issue(3, at(11)).raw);
        chain.set_wanted(false).unwrap();
        assert!(!chain.issue(4, at(12)).raw);
        assert_eq!(chain.reason, Reason::NotWanted);
        chain.set_wanted(true).unwrap();
        assert!(
            chain.issue(5, at(13)).raw,
            "a requested return does not wait out the dwell"
        );
        chain.set_wanted(false).unwrap();
        assert!(!chain.issue(6, at(14)).raw);
        assert_eq!(
            chain.counters.falls, 1,
            "a requested stand-down is not a fall"
        );
    }

    #[test]
    fn rr_raw_rr_broken_latches_for_the_boot() {
        let mut chain = engaged_chain();
        assert!(
            !chain
                .issue(
                    2,
                    Inputs {
                        rr_broken: true,
                        ..at(1)
                    }
                )
                .raw
        );
        for present in 2..2000u64 {
            assert!(
                !chain.issue(present as u32, at(present)).raw,
                "present {present}"
            );
            assert_eq!(chain.reason, Reason::RrBroken);
        }
        chain.set_wanted(false).unwrap();
        chain.set_wanted(true).unwrap();
        assert!(
            !chain.issue(1, at(3000)).raw,
            "a request does not clear the latch"
        );
    }

    #[test]
    fn rr_raw_refused_evaluate_stands_down_from_the_next_token() {
        let mut chain = engaged_chain();
        assert_eq!(
            chain.begin_eval(chain.current),
            Eval {
                raw: true,
                reset: false
            }
        );
        assert!(chain.evaluated(Some(true)));
        assert!(chain.issue(2, at(1)).raw);

        assert!(chain.begin_eval(chain.current).raw);
        assert!(
            chain.evaluated(Some(false)),
            "a genuine refusal counts toward the RR fallback run"
        );
        assert_eq!(chain.counters.raw_frames_without_rr, 1);
        assert!(!chain.issue(3, at(2)).raw);
        assert_eq!(chain.reason, Reason::RrRefused);
        assert!(!chain.issue(4, at(3)).raw);
        assert_eq!(chain.reason, Reason::Dwell);
        assert!(chain.issue(5, at(2 + DWELL_PRESENTS)).raw);

        chain.begin_eval(chain.current);
        chain.evaluated(None);
        assert_eq!(
            chain.counters.raw_frames_without_rr, 1,
            "an evaluate that ran nothing showed no raw colour through SR"
        );
        assert!(!chain.issue(6, at(3 + DWELL_PRESENTS)).raw);
    }

    #[test]
    fn rr_raw_evaluate_runs_under_the_token_its_resolve_consumed() {
        let mut chain = engaged_chain();
        let first = chain.current;
        chain.set_wanted(false).unwrap();
        assert!(!chain.issue(2, at(1)).raw);
        assert_eq!(
            chain.begin_eval(first),
            Eval {
                raw: true,
                reset: true
            },
            "frame 1 is evaluated after token 2 exists"
        );
        assert_eq!(chain.shown, Some((true, Reason::None)));
        assert!(!chain.evaluated(Some(true)));
        assert!(chain.seen[usize::from(first.serial) % RING].evaluated);

        assert!(
            !chain.begin_eval(chain.current).raw,
            "the control: the stock frame after it is evaluated as stock"
        );
        assert_eq!(chain.shown, Some((false, Reason::NotWanted)));
        chain.evaluated(Some(true));
        for record in 3..=5 {
            chain.issue(record, at(u64::from(record)));
        }
        assert!(
            !chain.begin_eval(first).raw,
            "a token that left the ring explains no evaluate"
        );
    }

    #[test]
    fn rr_raw_token_retired_without_an_evaluate_report_is_tainted_unevaluated() {
        let run = |summary: bool| {
            let mut chain = engaged_chain();
            for record in 1..=4 {
                let token = if record == 1 {
                    chain.current
                } else {
                    chain.issue(record, at(u64::from(record)))
                };
                assert!(token.raw, "entry {record}");
                chain.sight(Some(record), Sight::Prepass);
                chain.sight(Some(record), Sight::Resolve);
                if summary || record != 1 {
                    assert!(chain.begin_eval(token).raw);
                    chain.evaluated(Some(true));
                }
            }
            let raw_value = chain.issue(5, at(5)).raw;
            (chain.judged, raw_value, chain.reason)
        };
        assert_eq!(
            run(false),
            (
                Some(Taint::Unevaluated),
                false,
                Reason::Tainted(Taint::Unevaluated)
            )
        );
        assert_eq!(
            run(true),
            (None, true, Reason::None),
            "the control: the same frames with the report stay raw"
        );
        assert_eq!(
            Reason::Tainted(Taint::Unevaluated).to_string(),
            "tainted:unevaluated"
        );
    }

    #[test]
    fn rr_raw_every_evaluate_outcome_but_a_reconstruction_stands_a_raw_token_down_and_shown_colour_is_counted()
     {
        #[derive(Clone, Copy, Debug)]
        enum Exit {
            Reconstructed,
            SuperResolution,
            Nothing,
            OtherUpscaler,
        }
        let run = |chain: &mut Chain, exit: Exit| {
            let token = chain.current;
            match exit {
                Exit::OtherUpscaler => chain.other_upscaler_ran(token),
                Exit::Reconstructed | Exit::SuperResolution | Exit::Nothing => {
                    chain.begin_eval(token);
                    chain.evaluated(match exit {
                        Exit::Reconstructed => Some(true),
                        Exit::SuperResolution => Some(false),
                        _ => None,
                    });
                }
            }
        };
        for (exit, stays_raw, counted) in [
            (Exit::Reconstructed, true, 0),
            (Exit::SuperResolution, false, 1),
            (Exit::Nothing, false, 0),
            (Exit::OtherUpscaler, false, 1),
        ] {
            let mut chain = engaged_chain();
            run(&mut chain, exit);
            assert_eq!(
                chain.counters.raw_frames_without_rr, counted,
                "{exit:?}: raw colour shown without RR"
            );
            assert_eq!(chain.issue(2, at(1)).raw, stays_raw, "{exit:?}");
            assert_eq!(chain.reason == Reason::RrRefused, !stays_raw, "{exit:?}");
            assert_eq!(
                chain.reset_pending || chain.reset_in_eval,
                !stays_raw,
                "{exit:?}: the next evaluate owes a reset"
            );

            let mut stock = armed_chain(false);
            ready_ledger(&mut stock);
            stock.issue(1, STEADY);
            run(&mut stock, exit);
            assert_eq!(
                stock.counters.raw_frames_without_rr, 0,
                "{exit:?}: the control, a stock token counts nothing"
            );
            stock.issue(2, at(1));
            assert_eq!(
                stock.reason,
                Reason::NotWanted,
                "{exit:?}: and nothing stands down"
            );
        }
    }

    #[test]
    fn rr_raw_colour_through_another_upscaler_is_counted_and_stands_down() {
        let mut chain = engaged_chain();
        let raw_value = chain.current;
        chain.other_upscaler_ran(raw_value);
        assert_eq!(chain.counters.raw_frames_without_rr, 1);
        assert_eq!(
            chain.shown,
            Some((true, Reason::None)),
            "the row says the colour of that frame was raw"
        );
        assert!(!chain.issue(2, at(1)).raw);
        assert_eq!(chain.reason, Reason::RrRefused);

        let mut control = armed_chain(false);
        ready_ledger(&mut control);
        let stock = control.issue(1, STEADY);
        control.other_upscaler_ran(stock);
        assert_eq!(
            control.counters.raw_frames_without_rr, 0,
            "the control: a stock frame through another upscaler counts nothing"
        );
        assert_eq!(control.shown, Some((false, Reason::NotWanted)));
    }

    #[test]
    fn rr_raw_own_reset_survives_an_evaluate_that_ran_nothing() {
        let mut chain = armed_chain(false);
        ready_ledger(&mut chain);
        chain.issue(1, STEADY);
        chain.set_wanted(true).unwrap();
        chain.issue(2, at(1));
        assert!(chain.begin_eval(chain.current).reset);
        assert!(!chain.evaluated(None));
        assert_eq!(chain.counters.own_resets, 0);
        assert!(
            chain.begin_eval(chain.current).reset,
            "the reset is asked again until an evaluate carries it"
        );
        assert!(
            chain.begin_eval(chain.current).reset,
            "a dispatch that never reported keeps the reset owed"
        );
        assert!(!chain.evaluated(Some(true)));
        assert_eq!(chain.counters.own_resets, 1);
        assert!(!chain.begin_eval(chain.current).reset);
    }

    #[test]
    fn rr_raw_own_reset_is_not_counted_as_an_rr_fallback() {
        let mut chain = armed_chain(false);
        ready_ledger(&mut chain);
        chain.issue(1, STEADY);
        assert_eq!(
            chain.begin_eval(chain.current),
            Eval {
                raw: false,
                reset: false
            }
        );
        assert!(
            chain.evaluated(Some(false)),
            "with no reset of our own the fallback counts"
        );

        chain.set_wanted(true).unwrap();
        assert!(chain.issue(2, at(1)).raw);
        assert_eq!(
            chain.begin_eval(chain.current),
            Eval {
                raw: true,
                reset: true
            }
        );
        assert!(
            !chain.evaluated(Some(false)),
            "the evaluate that carries our reset is excluded"
        );
        assert_eq!(chain.counters.own_resets, 1);

        chain.issue(3, at(2));
        let eval = chain.begin_eval(chain.current);
        assert!(
            eval.reset,
            "standing down is a transition and resets once more"
        );
        assert!(!chain.evaluated(Some(false)));
        chain.issue(4, at(3));
        assert_eq!(
            chain.begin_eval(chain.current),
            Eval {
                raw: false,
                reset: false
            }
        );
        assert!(chain.evaluated(Some(false)), "later fallbacks count again");
    }

    #[test]
    fn rr_raw_settles_after_eight_clean_tokens_in_the_asked_state() {
        let mut chain = armed_chain(false);
        ready_ledger(&mut chain);
        chain.issue(0, STEADY);
        chain.set_wanted(true).unwrap();
        for frame in 1..SETTLE_TOKENS {
            chain.issue(frame, at(u64::from(frame)));
            assert!(chain.probe().engaged);
            assert!(!chain.probe().settled(true), "token {frame}");
        }
        chain.issue(SETTLE_TOKENS, at(u64::from(SETTLE_TOKENS)));
        assert!(chain.probe().settled(true));
        assert!(!chain.probe().settled(false));

        chain.taint(Taint::Stamp);
        assert!(
            !chain.probe().settled(true),
            "a tainted frame restarts the count"
        );
    }

    #[test]
    fn rr_raw_requests_fail_closed_on_an_unarmed_boot() {
        let mut chain = Chain::new();
        chain.diagnostics = true;
        assert!(chain.set_wanted(true).is_err());
        for request in [
            Request {
                wanted: Some(true),
                ..Request::default()
            },
            keep_request(0x244),
            Request {
                guides: Some(true),
                ..Request::default()
            },
        ] {
            assert_eq!(chain.stage(request), Err(StageRefusal::NotArmed));
        }
        assert!(!chain.wanted);
        assert_eq!(
            (chain.knobs, chain.keep_asked, chain.staged),
            (Knobs::BOOT, None, None)
        );
        assert!(
            !Probe::UNARMED.settled(false),
            "an unarmed boot never settles an rr_raw request, even for 0"
        );
    }

    fn keep_request(bit_mask: u16) -> Request {
        Request {
            keep: Some(bit_mask),
            ..Request::default()
        }
    }

    #[test]
    fn rr_raw_staged_request_takes_effect_whole_at_the_next_distinct_title_frame() {
        let mut chain = armed_chain(false);
        chain.diagnostics = true;
        ready_ledger(&mut chain);
        let first = chain.issue(1, STEADY);
        chain
            .stage(Request {
                wanted: Some(true),
                keep: Some(0x244),
                guides: Some(false),
                specmv: Some(true),
            })
            .unwrap();
        assert_eq!(
            chain.keep_asked,
            Some(0x244),
            "the cull program of the new mask is prepared from now on"
        );
        assert_eq!(
            (chain.wanted, chain.knobs),
            (false, Knobs::BOOT),
            "nothing of a staged request is in effect"
        );
        assert_eq!(
            chain.issue(1, at(1)),
            first,
            "a repeat of the same title frame publishes nothing"
        );
        assert_eq!(
            (chain.wanted, chain.knobs, chain.asked),
            (false, Knobs::BOOT, false)
        );
        assert!(
            chain.probe().staged && !chain.probe().settled(false),
            "a request that is not published is not settled"
        );

        chain.issue(2, at(2));
        assert_eq!(
            (chain.wanted, chain.knobs),
            (false, Knobs::BOOT),
            "the whole request waits for the cull program of its mask"
        );
        chain.ledger.sibling(CULL, 0x244, DEFAULT_KEEP, Ok(()));
        assert_eq!(
            chain.issue(2, at(3)).knobs,
            Knobs::BOOT,
            "still the same title frame"
        );
        let published = chain.issue(3, at(4));
        let knobs = Knobs {
            keep: 0x244,
            guides: false,
            specmv: true,
        };
        assert_eq!(
            (chain.wanted, chain.knobs, chain.asked),
            (true, knobs, true),
            "every setting lands in one title frame"
        );
        assert_eq!(
            (
                published.knobs,
                published.raw,
                chain.staged,
                chain.keep_asked
            ),
            (knobs, true, None, None)
        );
        assert!(
            chain.begin_eval(published).reset,
            "the frame that publishes the request carries its reset"
        );

        let mut direct = armed_chain(false);
        ready_ledger(&mut direct);
        direct.issue(1, STEADY);
        direct.set_wanted(true).unwrap();
        direct.issue(1, at(1));
        assert!(
            direct.asked,
            "the control: a setting written past the stage changes the decision inside the title frame"
        );

        let mut rejected = armed_chain(false);
        rejected.diagnostics = true;
        ready_ledger(&mut rejected);
        rejected.issue(1, STEADY);
        rejected
            .stage(Request {
                wanted: Some(true),
                keep: Some(0x744),
                ..Request::default()
            })
            .unwrap();
        rejected
            .ledger
            .sibling(CULL, 0x744, DEFAULT_KEEP, Err(Refusal::PsoRefused));
        rejected.issue(2, at(1));
        assert_eq!(
            (
                rejected.wanted,
                rejected.staged,
                rejected.probe().keep_refused
            ),
            (false, None, Some((0x744, Refusal::PsoRefused))),
            "a refused mask drops the whole request"
        );
    }

    #[test]
    fn rr_raw_request_is_refused_whole_by_an_unarmed_boot_its_title_mode_and_its_build() {
        let enabled = Request {
            wanted: Some(true),
            ..Request::default()
        };
        let off = Request {
            wanted: Some(false),
            ..Request::default()
        };
        let boot = |title| Probe {
            armed: true,
            title,
            diagnostics: false,
            ..Probe::UNARMED
        };
        assert_eq!(Probe::UNARMED.refusal(off), Some(StageRefusal::NotArmed));
        assert_eq!(
            (
                boot(TitleMode::Hooks).refusal(enabled),
                boot(TitleMode::Hooks).refusal(off)
            ),
            (None, None),
            "the control: a hooked boot takes both"
        );
        assert_eq!(
            (
                boot(TitleMode::Full).refusal(enabled),
                boot(TitleMode::Full).refusal(off)
            ),
            (Some(StageRefusal::TitleFull), None)
        );
        assert_eq!(
            (
                boot(TitleMode::Beer).refusal(enabled),
                boot(TitleMode::Beer).refusal(off)
            ),
            (Some(StageRefusal::TitleBeer), Some(StageRefusal::TitleBeer)),
            "refused in both directions"
        );
        assert_eq!(
            boot(TitleMode::Beer).refusal(keep_request(DEFAULT_KEEP)),
            None
        );
        assert_eq!(
            boot(TitleMode::Hooks).refusal(keep_request(0x244)),
            Some(StageRefusal::Diagnostics)
        );
        assert_eq!(
            Probe {
                diagnostics: true,
                ..boot(TitleMode::Hooks)
            }
            .refusal(keep_request(0x244)),
            None
        );
        assert_eq!(
            [
                StageRefusal::NotArmed,
                StageRefusal::Diagnostics,
                StageRefusal::TitleFull,
                StageRefusal::TitleBeer
            ]
            .map(|refusal| refusal.to_string()),
            ["not_armed", "diagnostics", "title_full", "title_beer"]
        );

        for title in [TitleMode::Full, TitleMode::Beer] {
            let mut chain = armed_chain(false);
            chain.title = title;
            assert!(chain.stage(enabled).is_err(), "{title}");
            assert_eq!(
                (chain.staged, chain.wanted),
                (None, false),
                "{title}: a refused request stages nothing"
            );
        }
    }

    #[test]
    fn rr_raw_keep_change_waits_for_its_cull_program() {
        let mut chain = engaged_chain();
        chain.diagnostics = true;
        chain.stage(keep_request(0x244)).unwrap();
        let token = chain.issue(2, at(1));
        assert!(token.raw);
        assert_eq!(
            token.knobs.keep, DEFAULT_KEEP,
            "the old mask stays until the new cull program exists"
        );

        chain.ledger.sibling(CULL, 0x244, DEFAULT_KEEP, Ok(()));
        let token = chain.issue(3, at(2));
        assert!(token.raw);
        assert_eq!(token.knobs.keep, 0x244);
        assert!(
            chain.begin_eval(chain.current).reset,
            "a mask change resets RR"
        );

        chain.stage(keep_request(0x744)).unwrap();
        chain
            .ledger
            .sibling(CULL, 0x744, DEFAULT_KEEP, Err(Refusal::PsoRefused));
        let token = chain.issue(4, at(3));
        assert!(token.raw, "a refused extra mask does not end raw");
        assert_eq!(token.knobs.keep, 0x244);
        assert_eq!(
            chain.probe().keep_refused,
            Some((0x744, Refusal::PsoRefused))
        );
    }

    #[test]
    fn rr_raw_arm_report_is_complete_only_with_the_hooks_its_title_mode_places() {
        let summary = |title, hooks| ArmReport {
            sites: ArmReport::ALL_SITES,
            hooks,
            title,
            reason: "ok",
        };
        for title in [TitleMode::Hooks, TitleMode::Full] {
            assert!(summary(title, 0b11).complete(), "{title}");
            for hooks in [0b00, 0b01, 0b10] {
                assert!(
                    !summary(title, hooks).complete(),
                    "{title} without both hook bits ({hooks:02b})"
                );
            }
        }
        assert!(summary(TitleMode::Beer, 0).complete());
        for hooks in [0b01, 0b10, 0b11] {
            assert!(
                !summary(TitleMode::Beer, hooks).complete(),
                "beer with a hook bit set ({hooks:02b})"
            );
        }
        for title in TitleMode::ALL {
            let missing = ArmReport {
                sites: 0b101_1111,
                ..summary(title, title.hooks())
            };
            assert!(
                !missing.complete(),
                "{title} with a site that did not match"
            );
            let retained = ArmReport::from_bits(summary(title, title.hooks()).bits());
            assert_eq!(
                (retained.title, retained.hooks, retained.sites),
                (title, title.hooks(), ArmReport::ALL_SITES)
            );
        }
        assert_eq!(
            TitleMode::ALL.map(|title| title.to_string()),
            ["hooks", "full", "beer"]
        );
    }

    #[test]
    fn rr_raw_arm_and_sibling_lines_keep_their_field_names() {
        let summary = ArmReport {
            sites: 0x7f,
            hooks: 0b11,
            title: TitleMode::Hooks,
            reason: "ok",
        };
        assert_eq!(
            arm_line(true, summary, 0, 4, "ok"),
            "VELO_RR_RAW_ARM ok=1 sites=1111111 hooks=11 title=hooks siblings=0/5 host_pso=4/4 reason=ok"
        );
        let failed = ArmReport {
            sites: 0b101_1111,
            hooks: 0,
            title: TitleMode::Beer,
            reason: "site 6 bytes differ",
        };
        assert_eq!(
            arm_line(false, failed, 0, 0, failed.reason),
            "VELO_RR_RAW_ARM ok=0 sites=1011111 hooks=00 title=beer siblings=0/5 host_pso=0/4 reason=site_6_bytes_differ"
        );
        assert!(!failed.complete());
        assert_eq!(
            sibling_line(OPAQUE, 0, Ok(())),
            "VELO_RR_RAW_SIBLING hash=fd8393c7f4e0e3da result=ok"
        );
        assert_eq!(
            sibling_line(CULL, 0x444, Err(Refusal::Abi("user_data"))),
            "VELO_RR_RAW_SIBLING hash=03e3e26783a5799b keep=444 result=abi:user_data"
        );
        for (refusal, contents) in [
            (Refusal::CachedOnly, "cached_only"),
            (Refusal::NoDxil, "no_dxil"),
            (Refusal::PsoRefused, "pso_refused"),
            (Refusal::SameAsStock, "same_as_stock"),
        ] {
            assert_eq!(refusal.to_string(), contents);
        }
    }

    struct Title {
        chain: Chain,
        rays: PerToken<u32>,
        newest_only: Option<(u16, u32)>,
        lost_by_newest_only: u32,
        rays_missing: u32,
    }

    impl Title {
        fn engaged() -> Self {
            Self {
                chain: engaged_chain(),
                rays: PerToken::new(),
                newest_only: None,
                lost_by_newest_only: 0,
                rays_missing: 0,
            }
        }

        fn issue(&mut self, record: u32) -> Token {
            self.chain.issue(record, at(u64::from(record)))
        }

        fn dither(&mut self, value: Option<u32>) -> Token {
            let token = self.chain.bind_dither(value);
            if token.raw {
                self.chain.bound(MATERIAL, token);
            }
            token
        }

        fn prepass(&mut self, record: u32) -> Token {
            let token = self.chain.bind(OPAQUE, record);
            if token.raw {
                self.chain.bound(OPAQUE, token);
            }
            if token.issued {
                self.rays.put(token, record);
                self.newest_only = Some((token.serial, record));
            }
            token
        }

        fn resolve(&mut self, record: u32) -> Eval {
            let token = self.chain.resolved(record, true);
            if self.rays.get(token) != Some(&record) {
                self.rays_missing += 1;
            }
            if self.newest_only != Some((token.serial, record)) {
                self.lost_by_newest_only += 1;
            }
            let consumed = self.chain.consumed.take().unwrap_or(Token::STOCK);
            let eval = self.chain.begin_eval(consumed);
            self.chain.evaluated(Some(true));
            eval
        }

        fn masks_of(&self, record: u32) -> (u8, u8) {
            let visited = self.chain.seen[self.chain.slot_of(record).expect("in the ring")];
            (visited.programs, visited.siblings)
        }

        fn verdict(&self) -> [u64; 6] {
            let counters = &self.chain.counters;
            [
                counters.tainted_frames,
                counters.mixed_frames,
                counters.dither_splits,
                counters.token_mismatches,
                counters.falls,
                u64::from(self.rays_missing),
            ]
        }
    }

    const CLEAN: [u64; 6] = [0; 6];
    const BOTH: u8 = program_bit(OPAQUE) | program_bit(MATERIAL);

    #[test]
    fn rr_raw_two_prepasses_in_one_present_interval_and_none_in_the_next_stay_clean() {
        let run = |second_prepass: bool| {
            let mut title = Title::engaged();
            title.dither(Some(1));
            title.prepass(1);
            title.issue(2);
            title.dither(Some(2));
            if second_prepass {
                assert!(title.prepass(2).raw);
            }
            assert!(
                title.resolve(1).raw,
                "the resolve of frame 1 follows the prepass of frame 2"
            );
            assert!(title.chain.current.raw);
            assert_eq!(title.chain.clock(), Some(2));
            assert!(
                title.resolve(2).raw,
                "the next interval holds a resolve and no prepass"
            );
            assert_eq!(title.chain.clock(), Some(3));
            if second_prepass {
                assert_eq!(
                    (title.masks_of(1), title.masks_of(2)),
                    ((BOTH, BOTH), (BOTH, BOTH))
                );
            }
            for record in 3..=7 {
                title.issue(record);
                title.dither(Some(record));
                title.prepass(record);
                title.resolve(record);
            }
            (title.verdict(), title.lost_by_newest_only)
        };
        let (verdict, lost_by_newest_only) = run(true);
        assert_eq!(verdict, CLEAN);
        assert_eq!(
            lost_by_newest_only, 1,
            "the control: one slot for the newest prepass would have lost the rays of frame 1"
        );
        let (without, _) = run(false);
        assert_eq!(
            (without[0], without[4], without[5]),
            (1, 1, 1),
            "the control: frame 2 without its own prepass has no rays, is tainted and falls"
        );
    }

    #[test]
    fn rr_raw_resolve_of_one_frame_before_the_dither_and_prepass_of_the_next_stays_clean() {
        let run = |skipped_resolve: Option<u32>| {
            let mut title = Title::engaged();
            title.dither(Some(1));
            title.prepass(1);
            for record in 1..=7 {
                if skipped_resolve != Some(record) {
                    assert!(
                        title.resolve(record).raw || skipped_resolve.is_some(),
                        "frame {record}"
                    );
                    assert_eq!(title.chain.clock(), Some(u64::from(record) + 1));
                }
                title.issue(record + 1);
                title.dither(Some(record + 1));
                title.prepass(record + 1);
                assert_eq!(
                    title.chain.clock(),
                    Some(u64::from(record) + 1),
                    "the present between prepass and trace of frame {}",
                    record + 1
                );
                if skipped_resolve.is_none() {
                    assert_eq!(title.masks_of(record + 1), (BOTH, BOTH));
                }
            }
            title.verdict()
        };
        assert_eq!(run(None), CLEAN);
        let without = run(Some(2));
        assert_eq!(
            (without[0], without[1], without[4]),
            (1, 1, 1),
            "the control: a frame whose resolve never ran is mixed, tainted and falls"
        );
    }

    #[test]
    fn rr_raw_prepass_before_the_trace_and_resolve_of_its_own_interval_stays_clean() {
        let run = |stray: Option<u32>| {
            let mut title = Title::engaged();
            for record in 1..=7 {
                if record != 1 {
                    title.issue(record);
                }
                title.dither(Some(record));
                title.prepass(record);
                if stray == Some(record) {
                    title.chain.bind(OPAQUE, 900);
                }
                assert_eq!(
                    title.chain.clock(),
                    Some(u64::from(record)),
                    "the trace of frame {record} is recorded next"
                );
                assert!(title.resolve(record).raw || stray.is_some());
                assert_eq!(title.chain.clock(), Some(u64::from(record) + 1));
            }
            title.verdict()
        };
        assert_eq!(run(None), CLEAN);
        let strayed = run(Some(3));
        assert_eq!(
            (strayed[0], strayed[3], strayed[4]),
            (1, 1, 1),
            "the control: a prepass value no token explains taints and falls"
        );
    }

    const RAW_FRAMES: RangeInclusive<u32> = 3..=5;

    fn transition_run(lead: u32, by_value: bool) -> (Title, [u32; 2], Vec<(u8, u8)>) {
        let mut title = Title {
            chain: armed_chain(false),
            ..Title::engaged()
        };
        ready_ledger(&mut title.chain);
        let mut issued = 0;
        let mut raw_dither_on_stock = [0; 2];
        let mut raw_masks = Vec::new();
        for record in 1..=8 {
            while issued < record + lead {
                issued += 1;
                if issued == *RAW_FRAMES.start() {
                    title.chain.set_wanted(true).unwrap();
                }
                if issued == *RAW_FRAMES.end() + 1 {
                    title.chain.set_wanted(false).unwrap();
                }
                assert_eq!(
                    title.issue(issued).raw,
                    RAW_FRAMES.contains(&issued),
                    "token {issued}"
                );
            }
            let newest_alone = title.chain.current.raw;
            let dither = title.dither(by_value.then_some(record));
            let frame = title.prepass(record);
            assert_eq!(frame.raw, RAW_FRAMES.contains(&record), "frame {record}");
            raw_dither_on_stock[0] += u32::from(dither.raw && !frame.raw);
            raw_dither_on_stock[1] += u32::from(newest_alone && !frame.raw);
            if frame.raw {
                raw_masks.push(title.masks_of(record));
            }
            title.resolve(record);
        }
        (title, raw_dither_on_stock, raw_masks)
    }

    #[test]
    fn rr_raw_guessed_dither_is_raw_only_under_two_raw_tokens_and_never_on_a_stock_frame() {
        let dither = program_bit(MATERIAL);
        for (lead, split_frame, timing) in [(0, 3, [8, 0]), (1, 5, [0, 8])] {
            let (title, raw_dither_on_stock, raw_masks) = transition_run(lead, false);
            let counters = title.chain.counters;
            assert_eq!(
                raw_dither_on_stock[0], 0,
                "lead {lead}: no stock frame got the raw dither"
            );
            assert_eq!(
                (
                    counters.dither_transition_splits,
                    counters.dither_splits,
                    counters.falls,
                    counters.tainted_frames
                ),
                (1, 0, 0, 0),
                "lead {lead}: one stock dither on a raw frame per cycle, counted apart and not a fall"
            );
            assert_eq!(title.chain.short_falls, 0, "lead {lead}");
            assert_eq!(
                [counters.dither_lead[1], counters.dither_lead[2]],
                timing,
                "lead {lead}: the counters name the timing"
            );
            assert_eq!((counters.dither_keyed, counters.dither_guessed), (0, 8));
            for (record, (programs, siblings)) in RAW_FRAMES.zip(raw_masks) {
                assert_eq!(programs & dither, dither);
                assert_eq!(
                    siblings & dither == 0,
                    record == split_frame,
                    "lead {lead}: frame {record} shows the split in its masks"
                );
            }
            assert_eq!(
                raw_dither_on_stock[1], lead,
                "the control: the newest token alone puts a raw dither on a stock frame when the hook leads"
            );
        }
    }

    #[test]
    fn rr_raw_dither_that_reads_its_frame_value_binds_that_token_and_a_wrong_value_is_distrusted() {
        for lead in [0, 1] {
            let (title, raw_dither_on_stock, raw_masks) = transition_run(lead, true);
            assert_eq!(raw_masks, [(BOTH, BOTH); 3]);
            assert_eq!(
                (
                    title.chain.counters.dither_keyed,
                    title.chain.counters.dither_guessed
                ),
                (8, 0)
            );
            let counters = title.chain.counters;
            assert_eq!(raw_dither_on_stock[0], 0);
            assert_eq!(
                (
                    counters.dither_transition_splits,
                    counters.dither_splits,
                    counters.dither_value_misses,
                    counters.falls
                ),
                (0, 0, 0, 0),
                "lead {lead}: a read value leaves no guess to split"
            );
        }

        let mut stale = Title::engaged();
        for record in 2..=4 {
            stale.issue(record);
            let bound = stale.dither(Some(record - 1));
            assert_eq!(
                bound.title_frame,
                if record == 2 { 1 } else { record },
                "the value of the frame before is believed once"
            );
            stale.prepass(record);
            stale.resolve(record);
        }
        assert_eq!(
            stale.chain.counters.dither_value_misses, 1,
            "the first disagreement with the prepass ends the trust"
        );
        assert!(stale.chain.dither_by_guess);
        assert_eq!(
            (
                stale.chain.counters.dither_splits,
                stale.chain.counters.falls
            ),
            (0, 0)
        );

        let mut unexplained = Title::engaged();
        unexplained.issue(2);
        assert_eq!(
            unexplained.dither(Some(900)),
            unexplained.chain.current,
            "a value no token explains falls back to the guess"
        );
        unexplained.prepass(2);
        assert_eq!(
            (
                unexplained.chain.counters.dither_value_misses,
                unexplained.chain.counters.token_mismatches
            ),
            (0, 0)
        );
        assert!(!unexplained.chain.dither_by_guess);
    }

    #[test]
    fn rr_raw_dither_lead_counters_say_where_the_newest_token_stood() {
        let mut title = Title::engaged();
        title.issue(2);
        title.dither(None);
        title.prepass(2);
        title.issue(3);
        title.issue(4);
        title.dither(Some(3));
        title.prepass(3);
        title.issue(5);
        title.issue(6);
        title.dither(None);
        title.prepass(4);
        title.dither(None);
        title.issue(7);
        title.prepass(7);
        title.dither(Some(7));
        title.prepass(4);
        let counters = title.chain.counters;
        assert_eq!(
            counters.dither_lead,
            [1, 1, 1, 1, 1],
            "one behind, same, one ahead, two ahead, three ahead"
        );
        assert_eq!((counters.dither_keyed, counters.dither_guessed), (2, 3));
        assert_eq!(
            counters.dither_value_misses, 1,
            "the keyed dither of frame 7 before the prepass of frame 4"
        );
        let mut period = (counters, counters);
        period.0.dither_lead[1] = DITHER_PERIOD - 5;
        period.1.dither_lead[1] = DITHER_PERIOD - 4;
        assert!(
            dither_line(period.0, period.1)
                .unwrap()
                .starts_with("VELO_RR_RAW_DITHER kind=count keyed=2 guessed=3 ")
        );
        period.0.dither_lead[1] += 1;
        period.1.dither_lead[1] += 1;
        assert_eq!(
            dither_line(period.0, period.1),
            None,
            "the control: no line between the periods"
        );
        assert_eq!(dither_line(counters, counters), None);
    }

    #[test]
    fn rr_raw_unreadable_or_unexplained_frame_value_binds_stock_is_counted_and_taints_a_raw_frame()
    {
        for program in [OPAQUE, WATER, WATER_SSR, CULL] {
            let mut chain = engaged_chain();
            let raw_value = chain.current;
            assert!(
                chain.bind_unreadable(program),
                "{program:016x}: the raw frame is tainted"
            );
            assert_eq!(
                (
                    chain.counters.unreadable_binds,
                    chain.counters.tainted_frames
                ),
                (1, 1)
            );
            assert_eq!(
                chain.seen[usize::from(raw_value.serial) % RING].programs,
                0,
                "nothing is recorded as bound under the token"
            );
            assert!(!chain.issue(2, at(1)).raw);
            assert_eq!(chain.reason, Reason::Tainted(Taint::Binding));

            let mut chain = engaged_chain();
            assert_eq!(
                chain.bind(program, 900),
                Token::STOCK,
                "{program:016x}: a value no token explains"
            );
            assert_eq!(
                (
                    chain.counters.token_mismatches,
                    chain.counters.tainted_frames
                ),
                (1, 1)
            );
            assert!(!chain.issue(2, at(1)).raw);

            let mut control = engaged_chain();
            assert_eq!(
                control.bind(program, 1),
                raw_value,
                "the control: the value of the token binds it"
            );
            assert_eq!(
                (
                    control.counters.unreadable_binds,
                    control.counters.token_mismatches,
                    control.counters.tainted_frames
                ),
                (0, 0, 0)
            );
        }
        let mut stock = armed_chain(false);
        ready_ledger(&mut stock);
        stock.issue(1, STEADY);
        assert!(
            !stock.bind_unreadable(OPAQUE),
            "a stock frame is counted and not tainted"
        );
        assert_eq!(
            (
                stock.counters.unreadable_binds,
                stock.counters.tainted_frames
            ),
            (1, 0)
        );
        assert!(
            stock.seen[1].blocked,
            "and never counts toward the confirmation run"
        );
        assert!(
            !stock.bind_unreadable(RESOLVE),
            "a program outside the five is not a bind"
        );
        assert_eq!(stock.counters.unreadable_binds, 1);
    }

    fn finishes_while_the_chain_is_held(run: impl FnOnce() + Send + 'static) -> bool {
        let retained = chain();
        let (done, finished) = mpsc::channel();
        let worker_thread = thread::spawn(move || {
            run();
            done.send(()).ok();
        });
        let finished = finished.recv_timeout(Duration::from_millis(500)).is_ok();
        drop(retained);
        worker_thread.join().unwrap();
        finished
    }

    #[test]
    fn rr_raw_arm_on_an_unset_flag_takes_no_lock_writes_nothing_and_returns_false() {
        let summary = ArmReport {
            sites: ArmReport::ALL_SITES,
            hooks: ArmReport::ALL_HOOKS,
            title: TitleMode::Hooks,
            reason: "ok",
        };
        assert!(!requested(), "the test process runs with VELO_RR_RAW unset");
        let earlier = (
            ARM_BITS.load(Relaxed),
            ARM_DECIDED.load(Relaxed),
            ARMED.load(Relaxed),
        );
        assert!(finishes_while_the_chain_is_held(move || assert!(!arm(
            summary
        ))));
        assert!(finishes_while_the_chain_is_held(move || assert!(
            !arm_when(false, summary)
        )));
        assert_eq!(
            (
                ARM_BITS.load(Relaxed),
                ARM_DECIDED.load(Relaxed),
                ARMED.load(Relaxed)
            ),
            earlier
        );
        assert_eq!(earlier, (0, false, false));
        assert!(
            !finishes_while_the_chain_is_held(|| drop(chain())),
            "the control: an entry that takes the chain lock waits for it"
        );
    }

    #[test]
    fn rr_raw_dither_bound_under_another_decision_than_its_prepass_is_a_counted_split() {
        let run = |value: Option<u32>, prepass: u32| {
            let mut chain = armed_chain(false);
            ready_ledger(&mut chain);
            let stock = chain.issue(1, STEADY);
            chain.set_wanted(true).unwrap();
            chain.issue(2, at(1));
            let raw_value = chain.issue(3, at(2));
            assert!(raw_value.raw && !stock.raw);
            let earlier = chain.counters;
            let dither = chain.bind_dither(value);
            assert!(dither.raw, "both newest tokens are raw");
            chain.bound(MATERIAL, dither);
            let frame = chain.bind(OPAQUE, prepass);
            let text_line = dither_line(earlier, chain.counters);
            let partial = chain.seen[usize::from(frame.serial) % RING].partial;
            let following = chain.issue(4, at(3)).raw;
            (
                chain.counters.dither_splits,
                chain.counters.dither_transition_splits,
                partial,
                following,
                chain.reason,
                text_line,
            )
        };
        let split = run(None, 1);
        assert_eq!(
            (split.0, split.1, split.2, split.3, split.4),
            (1, 0, true, false, Reason::Tainted(Taint::Split)),
            "a raw dither before the prepass of a stock frame is a split: that frame never counts as clean and the chain stands down"
        );
        assert_eq!(
            split.5.as_deref(),
            Some(
                "VELO_RR_RAW_DITHER kind=split keyed=0 guessed=1 behind1=0 same=0 ahead1=0 ahead2=1 other=0 splits=1 \
                 transition_splits=0 value_misses=0"
            )
        );
        let clean = run(None, 3);
        assert_eq!(
            (clean.0, clean.1, clean.2, clean.3, clean.4),
            (0, 0, false, true, Reason::None),
            "the control: the prepass of the newest frame"
        );
        assert_eq!(
            clean.5.as_deref(),
            Some(
                "VELO_RR_RAW_DITHER kind=first keyed=0 guessed=1 behind1=0 same=1 ahead1=0 ahead2=0 other=0 splits=0 \
                 transition_splits=0 value_misses=0"
            )
        );
        let valued = run(Some(2), 1);
        assert_eq!(
            (valued.0, valued.2, valued.3),
            (1, true, false),
            "a read value that the prepass contradicts across decisions is the same split"
        );
        assert_eq!(Reason::Tainted(Taint::Split).to_string(), "tainted:split");
    }

    #[test]
    fn rr_raw_row_masks_are_those_of_the_token_the_present_shows() {
        let mut chain = engaged_chain();
        let first = chain.current;
        for (program, sibling) in [(OPAQUE, true), (CULL, true), (WATER_SSR, false)] {
            assert_eq!(chain.bind(program, 1), first);
            if sibling {
                chain.bound(program, first);
            }
        }
        chain.resolved(1, true);
        let consumed = chain.consumed.take().unwrap();
        assert!(chain.begin_eval(consumed).raw);
        chain.evaluated(Some(true));
        let visited = program_bit(OPAQUE) | program_bit(CULL) | program_bit(WATER_SSR);
        assert_eq!(
            chain.masks(),
            (visited, program_bit(OPAQUE) | program_bit(CULL)),
            "a program without its sibling shows as a difference"
        );

        let second = chain.issue(2, at(1));
        chain.bind(OPAQUE, 2);
        chain.bound(OPAQUE, second);
        assert_eq!(
            chain.masks().0,
            visited,
            "the present still shows frame 1 while frame 2 is being recorded"
        );
        chain.resolved(2, true);
        let consumed = chain.consumed.take().unwrap();
        chain.begin_eval(consumed);
        assert_eq!(
            chain.masks(),
            (program_bit(OPAQUE), program_bit(OPAQUE)),
            "the control: the next evaluate moves the row to frame 2"
        );

        let mut stock = armed_chain(false);
        ready_ledger(&mut stock);
        let token = stock.issue(1, STEADY);
        stock.bind(WATER_SSR, 1);
        stock.bound(WATER_SSR, Token { raw: true, ..token });
        stock.bind(OPAQUE, 1);
        assert_eq!(
            stock.masks(),
            (program_bit(OPAQUE) | program_bit(WATER_SSR), 0),
            "a stock token of an armed boot fills the programs and no sibling"
        );
        assert_eq!(
            [OPAQUE, WATER, WATER_SSR, CULL, MATERIAL].map(program_bit),
            [1, 2, 4, 8, 16],
            "the documented bit order of both masks"
        );
        assert_eq!(program_bit(RESOLVE), 0);
    }

    #[test]
    fn rr_raw_clock_follows_the_newest_prepass_or_the_frame_after_the_last_resolve() {
        assert_eq!(next_clock(0, 0), None);
        assert_eq!(
            next_clock(7, 7),
            Some(8),
            "present of frame 7 before frame 8 was recorded"
        );
        assert_eq!(
            next_clock(8, 7),
            Some(8),
            "the prepass of frame 8 was recorded before the present of frame 7"
        );
        assert_eq!(next_clock(0, 3), Some(4));
        assert_eq!(next_clock(5, 0), Some(5));
        assert_ne!(
            next_clock(8, 7),
            next_clock(9, 7),
            "the control: a different prepass frame gives a different clock"
        );
    }

    #[test]
    fn rr_raw_row_is_one_space_free_token_per_design_field() {
        let table_row = Row {
            token: true,
            reason: Reason::None,
            programs_seen: 0b11101,
            siblings_mask: 0b11101,
            siblings_bound: 4,
            energy_dispatches: 1,
            hit_bound: true,
            ..Row::UNARMED
        };
        assert_eq!(
            table_row.to_string(),
            "raw_token=1 raw_reason=none raw_siblings_bound=4 raw_energy_dispatches=1 raw_layer_dispatches=0 raw_hit_bound=1 \
             raw_stamp_mismatch=0 raw_token_mismatch=0 raw_title_disobeyed=0 raw_tainted=0 raw_ssr_variant=0 raw_frames_without_rr=0 \
             raw_sentinel_words=none raw_canon_nan_words=none raw_words_serial=none raw_programs_seen=29 raw_siblings_mask=29 \
             raw_engaged=0 raw_taint=none raw_transitions_total=0 raw_tainted_total=0 raw_frames_without_rr_total=0 \
             raw_dither_keyed=0 raw_dither_guessed=0 raw_dither_behind1=0 raw_dither_same=0 raw_dither_ahead1=0 \
             raw_dither_ahead2=0 raw_dither_other=0 raw_dither_splits=0 raw_dither_transition_splits=0 raw_dither_value_misses=0 \
             raw_held_title_stock_total=0"
        );
        let counted = Row {
            words: Some(Words {
                serial: 41,
                sentinel: 12,
                canon_nan: 0,
            }),
            ..table_row
        };
        assert!(
            counted
                .to_string()
                .contains(" raw_sentinel_words=12 raw_canon_nan_words=0 raw_words_serial=41 ")
        );
        let stock = Row {
            reason: Reason::NotReady(Piece::HostPso(HostPass::Energy)),
            ..Row::UNARMED
        };
        assert!(
            stock
                .to_string()
                .starts_with("raw_token=0 raw_reason=not_ready:host_pso:energy ")
        );
        for field in Row::UNARMED.to_string().split(' ') {
            let (name, value) = field.split_once('=').expect("name=value");
            assert!(name.starts_with("raw_") && !value.is_empty(), "{field}");
        }
    }

    #[test]
    fn rr_raw_row_carries_the_engaged_state_the_taint_name_and_the_counters_of_the_boot() {
        let mut chain = armed_chain(false);
        ready_ledger(&mut chain);
        chain.issue(1, STEADY);
        let stock = chain.row();
        assert_eq!(
            (stock.engaged, stock.totals),
            (false, chain.counters),
            "the control: a stock boot so far"
        );
        assert_eq!(stock.totals.transitions, 0);

        chain.set_wanted(true).unwrap();
        assert!(chain.issue(2, at(1)).raw);
        chain.taint(Taint::Refused("no hit distance target"));
        let raw_value = chain.row();
        assert_eq!(
            (
                raw_value.engaged,
                raw_value.totals.transitions,
                raw_value.totals.tainted_frames
            ),
            (true, 1, 1)
        );

        let totals = Counters {
            transitions: 3,
            tainted_frames: 2,
            raw_frames_without_rr: 1,
            dither_keyed: 40,
            dither_guessed: 5,
            dither_lead: [6, 7, 8, 9, 10],
            dither_splits: 11,
            dither_transition_splits: 12,
            dither_value_misses: 13,
            held_title_stock_frames: 14,
            ..Counters::ZERO
        };
        let displayed = Row {
            engaged: true,
            taint: Some(Taint::Refused("no hit distance target")),
            totals,
            ..Row::UNARMED
        }
        .to_string();
        assert!(
            displayed.ends_with(
                " raw_engaged=1 raw_taint=no_hit_distance_target raw_transitions_total=3 raw_tainted_total=2 \
                 raw_frames_without_rr_total=1 raw_dither_keyed=40 raw_dither_guessed=5 raw_dither_behind1=6 raw_dither_same=7 \
                 raw_dither_ahead1=8 raw_dither_ahead2=9 raw_dither_other=10 raw_dither_splits=11 raw_dither_transition_splits=12 \
                 raw_dither_value_misses=13 raw_held_title_stock_total=14"
            ),
            "{displayed}"
        );
        assert!(
            Row {
                taint: Some(Taint::Split),
                ..Row::UNARMED
            }
            .to_string()
            .contains(" raw_taint=split ")
        );
        for field in displayed.split(' ') {
            let (name, value) = field.split_once('=').expect("name=value");
            assert!(
                name.starts_with("raw_") && !value.is_empty() && !value.contains('='),
                "{field}"
            );
        }
    }

    fn title_chain(title: TitleMode, chosen_mode: Mode) -> Chain {
        let mut chain = Chain::new();
        chain.title = title;
        chain.arm(true, wanted_at_boot(chosen_mode, title), Knobs::BOOT);
        ready_ledger(&mut chain);
        chain
    }

    fn self_issued_frame(chain: &mut Chain, record: u32) -> Token {
        chain.self_issue(record, at(u64::from(record)), true);
        let dither = chain.bind_dither(Some(record));
        chain.self_issue(record, at(u64::from(record)), false);
        let token = chain.bind(OPAQUE, record);
        assert_eq!(
            dither, token,
            "entry {record}: the dither and the prepass bind under one token"
        );
        chain.sight(Some(record), Sight::Prepass);
        chain.resolved(record, true);
        let consumed = chain.consumed.take().unwrap_or(Token::STOCK);
        chain.begin_eval(consumed);
        chain.evaluated(Some(true));
        token
    }

    #[test]
    fn rr_raw_request_at_boot_follows_the_title_mode() {
        for chosen_mode in [Mode::Off, Mode::Arm, Mode::Wanted] {
            assert_eq!(
                wanted_at_boot(chosen_mode, TitleMode::Hooks),
                chosen_mode == Mode::Wanted,
                "{chosen_mode:?}"
            );
            assert!(
                !wanted_at_boot(chosen_mode, TitleMode::Full),
                "{chosen_mode:?}: a full title replacement is never asked"
            );
            assert_eq!(
                wanted_at_boot(chosen_mode, TitleMode::Beer),
                chosen_mode != Mode::Off,
                "{chosen_mode:?}: a held title is asked on every armed boot"
            );
        }
    }

    #[test]
    fn rr_raw_full_title_boot_is_never_asked_and_never_gets_a_raw_token() {
        let request = Request {
            wanted: Some(true),
            ..Request::default()
        };
        let mut chain = title_chain(TitleMode::Full, Mode::Wanted);
        assert_eq!(chain.stage(request), Err(StageRefusal::TitleFull));
        assert_eq!(chain.set_wanted(true), Err("title_full"));
        for record in 1..40 {
            let token = clean_frame(&mut chain, record);
            assert!(!chain.asked && !token.raw, "entry {record}");
            assert!(
                !chain.bind(OPAQUE, record).raw && !chain.bind(CULL, record).raw,
                "entry {record}: no program binds a sibling"
            );
        }
        assert_eq!(
            (
                chain.counters.raw_tokens,
                chain.counters.held_title_stock_frames
            ),
            (0, 0)
        );

        let mut hooked = title_chain(TitleMode::Hooks, Mode::Wanted);
        let engaged = (1..40).any(|record| clean_frame(&mut hooked, record).raw);
        assert!(
            hooked.asked && engaged,
            "the control: the same boot with a hooked title is asked and engages"
        );
    }

    #[test]
    fn rr_raw_held_title_issues_its_own_token_on_first_sight_and_engages_after_the_confirmation_run()
     {
        let mut chain = title_chain(TitleMode::Beer, Mode::Arm);
        assert!(chain.wanted);
        assert_eq!(chain.set_wanted(false), Err("title_beer"));
        assert_eq!(
            chain.stage(Request {
                wanted: Some(false),
                ..Request::default()
            }),
            Err(StageRefusal::TitleBeer)
        );

        let first = chain
            .self_issue(100, at(100), true)
            .expect("a frame value no token explains is issued on first sight");
        assert_eq!(
            (first.title_frame, first.raw, first.issued),
            (100, false, true)
        );
        assert_eq!(
            chain.self_issue(100, at(100), false),
            None,
            "a value the ring explains is not issued again"
        );
        assert_eq!(chain.counters.stock_tokens, 1);

        let mut raw_at = None;
        for record in 100..140 {
            if self_issued_frame(&mut chain, record).raw {
                raw_at = Some(record);
                break;
            }
        }
        let engaged = 100 + CONFIRM_FRAMES + RING as u32 - 1;
        assert_eq!(
            raw_at,
            Some(engaged),
            "raw after the same confirmation run a hooked title needs"
        );
        assert_eq!(
            chain.counters.held_title_stock_frames,
            u64::from(engaged - 100),
            "every frame bound stock before that is a shown mix"
        );
        assert_eq!(
            (
                chain.counters.token_mismatches,
                chain.counters.tainted_frames
            ),
            (0, 0)
        );
        assert!(self_issued_frame(&mut chain, engaged + 1).raw);
        assert_eq!(
            chain.counters.held_title_stock_frames,
            u64::from(engaged - 100),
            "a raw frame is not counted"
        );

        chain.dither_by_guess = true;
        assert_eq!(
            chain.self_issue(900, at(900), true),
            None,
            "a dither whose value has proved unreliable issues nothing"
        );
        assert!(
            chain.self_issue(900, at(900), false).is_some(),
            "the prepass of that frame still does"
        );

        let mut hooked = title_chain(TitleMode::Hooks, Mode::Wanted);
        hooked.issue(1, STEADY);
        assert_eq!(
            hooked.self_issue(100, at(100), false),
            None,
            "the control: a hooked title issues nothing on its own"
        );
        assert_eq!(hooked.bind(CULL, 100), Token::STOCK);
        assert_eq!(
            hooked.counters.token_mismatches, 1,
            "there an unexplained value binds stock and is counted"
        );
        assert_eq!(hooked.counters.held_title_stock_frames, 0);
    }

    #[test]
    fn rr_raw_programs_are_prepared_only_while_the_flag_can_still_arm() {
        assert!(!preparing_for(false, false, false));
        assert!(!preparing_for(false, false, true));
        assert!(
            preparing_for(true, false, false),
            "a program made before the title-state report still gets its sibling"
        );
        assert!(preparing_for(true, true, true));
        assert!(
            !preparing_for(true, false, true),
            "a boot whose arming failed makes no more siblings"
        );
    }

    #[test]
    fn rr_raw_unset_flag_leaves_every_global_entry_stock() {
        assert!(!requested(), "the test process runs with VELO_RR_RAW unset");
        assert!(!preparing());
        assert_eq!(boot_keep(), DEFAULT_KEEP);
        assert!(!armed(), "no test arms the process-wide chain");
        assert!(!issue_token(5));
        assert_eq!(frame_token(), Token::STOCK);
        assert_eq!(begin_eval(true), Eval::STOCK);
        assert!(evaluated(Some(false)));
        assert_eq!(check_prepass(9), TokenCheck::Match);
        taint(Taint::Stamp);
        note_sibling(OPAQUE, 0, Err(Refusal::PsoRefused));
        note_host_pso(HostPass::Energy, false);
        note_own_compaction_off();
        assert_eq!(role_of(OPAQUE), None);
        assert_eq!(role_of(RESOLVE), None);
        assert_eq!(note_sight(Some(7), Sight::StockOnly), Token::STOCK);
        assert_eq!(token_of(Some(7)), Token::STOCK);
        assert_eq!(frame_of(Token::STOCK), 0);
        note_bound(OPAQUE, Token::STOCK);
        assert_eq!(bind(OPAQUE, Some(9)), Token::STOCK);
        assert_eq!(bind(OPAQUE, None), Token::STOCK);
        assert_eq!(bind_dither(Some(9)), Token::STOCK);
        assert_eq!(resolved(9, true), Token::STOCK);
        assert_eq!(clock(), None);
        assert_eq!(evaluating(), Token::STOCK);
        note_energy();
        note_layer();
        note_hit_bound(true);
        assert_eq!(PRESENT.energy.load(Relaxed), 0);
        assert_eq!(PRESENT.layers.load(Relaxed), 0);
        assert_eq!(PRESENT.hit_bound.load(Relaxed), 0);
        note_words(Words {
            serial: 1,
            sentinel: 2,
            canon_nan: 3,
        });
        assert!(!words_asked());
        assert_eq!(present_row(), None);
        assert_eq!(probe(), Probe::UNARMED);
        assert_eq!(
            stage(Request {
                wanted: Some(true),
                keep: Some(0x244),
                ..Request::default()
            }),
            Err(StageRefusal::NotArmed)
        );
        assert_eq!(keep_asked(), None);
        assert_eq!(chain().counters, Counters::default());
        assert_eq!(chain().ledger, Ledger::new());
    }
}
