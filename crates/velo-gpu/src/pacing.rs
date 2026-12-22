//! Shown-frame cap (`VELO_FRAME_CAP`): one owner paces the base frame so
//! base x (generated + 1) stays at the shown limit, Reflex's frame limiter
//! when the driver takes it, else the frame clock.

use crate::reflex;
use std::env;
use std::sync::atomic::{AtomicBool, AtomicU16, AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::Duration;

macro_rules! unpaced {
    ($level:ident, $($arg:tt)*) => {
        if !$crate::pacing::active() {
            ::tracing::$level!($($arg)*);
        }
    };
}
pub(crate) use unpaced;

pub const ENV: &str = "VELO_FRAME_CAP";

const MIN_SHOWN_MILLIHZ: u32 = 10_000;
const MAX_SHOWN_MILLIHZ: u32 = 1_000_000;
const MAX_MULTIPLIER: u32 = 6;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CapRequest {
    Off,
    Auto,
    ShownMilliHz(u32),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Refresh {
    pub num: u32,
    pub den: u32,
}

impl Refresh {
    pub const fn hz(hz: u32) -> Self {
        Self { num: hz, den: 1 }
    }

    fn valid(self) -> bool {
        self.num != 0 && self.den != 0 && self.num > self.den
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CapPolicy {
    pub min_base_millihz: u32,
    pub max_base_millihz: u32,
}

impl Default for CapPolicy {
    fn default() -> Self {
        Self {
            min_base_millihz: 1_000,
            max_base_millihz: MAX_SHOWN_MILLIHZ,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Resolved {
    pub multiplier: u32,
    pub base_millihz: u64,
    pub shown_millihz: u64,
    pub interval_us: u32,
    pub fallback_ns: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unresolved {
    Off,
    NoRefresh,
    BadMultiplier,
    BaseOutOfRange,
}

impl Unresolved {
    fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::NoRefresh => "no_refresh",
            Self::BadMultiplier => "bad_multiplier",
            Self::BaseOutOfRange => "base_out_of_range",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Owner {
    Off,
    Title,
    Reflex,
    FallbackClock,
}

impl Owner {
    fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Title => "title",
            Self::Reflex => "reflex",
            Self::FallbackClock => "clock",
        }
    }
}

pub fn parse_request(raw_value: Option<&str>) -> Result<CapRequest, String> {
    let Some(contents) = raw_value.map(str::trim).filter(|item| !item.is_empty()) else {
        return Ok(CapRequest::Off);
    };
    if contents.eq_ignore_ascii_case("off") {
        return Ok(CapRequest::Off);
    }
    if contents.eq_ignore_ascii_case("auto") {
        return Ok(CapRequest::Auto);
    }
    let invalid = || {
        format!(
            "{ENV}={contents:?} is not off, auto or a shown frame rate of 10 to 1000 with up to three decimals"
        )
    };
    let (entire, fraction) = contents.split_once('.').unwrap_or((contents, ""));
    if entire.is_empty()
        || entire.len() > 4
        || fraction.len() > 3
        || !entire.bytes().all(|byte| byte.is_ascii_digit())
        || !fraction.bytes().all(|byte| byte.is_ascii_digit())
        || (contents.contains('.') && fraction.is_empty())
    {
        return Err(invalid());
    }
    let entire: u32 = entire.parse().map_err(|_| invalid())?;
    let mut milli = 0u32;
    for (place, digit) in fraction.bytes().enumerate() {
        milli += u32::from(digit - b'0') * 10u32.pow(2 - place as u32);
    }
    let displayed = entire
        .checked_mul(1000)
        .and_then(|w| w.checked_add(milli))
        .ok_or_else(invalid)?;
    if (MIN_SHOWN_MILLIHZ..=MAX_SHOWN_MILLIHZ).contains(&displayed) {
        Ok(CapRequest::ShownMilliHz(displayed))
    } else {
        Err(invalid())
    }
}

fn ceil_div(number: u128, den: u128) -> Option<u128> {
    if den == 0 {
        return None;
    }
    number.checked_add(den - 1).map(|item| item / den)
}

pub fn resolve_cap(
    request: CapRequest,
    display: Option<Refresh>,
    multiplier: u32,
    policy: CapPolicy,
) -> Result<Resolved, Unresolved> {
    if !(1..=MAX_MULTIPLIER).contains(&multiplier) {
        return Err(Unresolved::BadMultiplier);
    }
    let m = u128::from(multiplier);
    let (base_number, base_den) = match request {
        CapRequest::Off => return Err(Unresolved::Off),
        CapRequest::Auto => {
            let ok_or_result = display
                .filter(|this_display| this_display.valid())
                .ok_or(Unresolved::NoRefresh)?;
            let (number, den) = (u128::from(ok_or_result.num), u128::from(ok_or_result.den));
            let effective_number = (3600 * number * den)
                .checked_sub(number * number)
                .ok_or(Unresolved::BaseOutOfRange)?;
            let effective_den = 3600 * den * den;
            ((effective_number / (effective_den * m)) * 1000, 1000u128)
        }
        CapRequest::ShownMilliHz(displayed) => (u128::from(displayed), m * 1000),
    };
    let base_millihz = (base_number * 1000) / base_den;
    if base_millihz < u128::from(policy.min_base_millihz)
        || base_millihz > u128::from(policy.max_base_millihz)
    {
        return Err(Unresolved::BaseOutOfRange);
    }
    let interval_us =
        ceil_div(1_000_000 * base_den, base_number).ok_or(Unresolved::BaseOutOfRange)?;
    let fallback_ns =
        ceil_div(1_000_000_000 * base_den, base_number).ok_or(Unresolved::BaseOutOfRange)?;
    Ok(Resolved {
        multiplier,
        base_millihz: base_millihz as u64,
        shown_millihz: (base_number * 1000 * m / base_den) as u64,
        interval_us: u32::try_from(interval_us).map_err(|_| Unresolved::BaseOutOfRange)?,
        fallback_ns: u64::try_from(fallback_ns).map_err(|_| Unresolved::BaseOutOfRange)?,
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OwnerInputs {
    pub resolved: bool,
    pub vendor_pacer: bool,
    pub dynamic_target: bool,
    pub reflex_can_limit: bool,
    pub title_interval_ns: u64,
    pub cap_interval_ns: u64,
}

pub const UNLIMITED_TITLE_NS: u64 = 1_000_000;

pub fn choose_owner(owner_inputs: OwnerInputs) -> Owner {
    if !owner_inputs.resolved || owner_inputs.vendor_pacer || owner_inputs.dynamic_target {
        Owner::Off
    } else if owner_inputs.title_interval_ns >= owner_inputs.cap_interval_ns {
        Owner::Title
    } else if owner_inputs.reflex_can_limit && owner_inputs.title_interval_ns <= UNLIMITED_TITLE_NS
    {
        Owner::Reflex
    } else {
        Owner::FallbackClock
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CapPlan {
    pub epoch: u64,
    pub requested_m: u32,
    pub effective_m: u32,
    pub refresh: Option<Refresh>,
    pub resolved: Result<Resolved, Unresolved>,
    pub owner: Owner,
}

impl CapPlan {
    pub fn reflex_interval_us(&self) -> u32 {
        match (self.owner, self.resolved) {
            (Owner::Reflex, Ok(r)) => r.interval_us,
            _ => 0,
        }
    }

    pub fn clock_override(&self) -> Option<Duration> {
        match (self.owner, self.resolved) {
            (Owner::FallbackClock, Ok(r)) => Some(Duration::from_nanos(r.fallback_ns)),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Observed {
    pub refresh: Option<Refresh>,
    pub requested_generated: u32,
    pub confirmed_generated: u32,
    pub vendor_pacer: bool,
    pub dynamic_target: bool,
    pub reflex_can_limit: bool,
    pub title_interval_ns: u64,
}

pub fn policy_generated(
    request: CapRequest,
    refresh: Option<Refresh>,
    requested: u32,
    minimum_base_fps: u32,
) -> u32 {
    let policy = CapPolicy::default();
    if minimum_base_fps == 0 || resolve_cap(request, refresh, 1, policy).is_err() {
        return requested;
    }
    let floor = u64::from(minimum_base_fps) * 1000;
    (1..=requested.min(MAX_MULTIPLIER - 1))
        .rev()
        .find(|&index| {
            resolve_cap(request, refresh, index + 1, policy)
                .is_ok_and(|value| value.base_millihz >= floor)
        })
        .unwrap_or(0)
}

pub fn plan(request: CapRequest, visited: Observed, epoch: u64, policy: CapPolicy) -> CapPlan {
    let requested_m = visited.requested_generated.saturating_add(1);
    let effective_m = visited
        .requested_generated
        .max(visited.confirmed_generated)
        .saturating_add(1);
    let resolved = resolve_cap(request, visited.refresh, effective_m, policy);
    let holder = choose_owner(OwnerInputs {
        resolved: resolved.is_ok(),
        vendor_pacer: visited.vendor_pacer,
        dynamic_target: visited.dynamic_target,
        reflex_can_limit: visited.reflex_can_limit,
        title_interval_ns: visited.title_interval_ns,
        cap_interval_ns: resolved.map_or(0, |this_resolved| this_resolved.fallback_ns),
    });
    CapPlan {
        epoch,
        requested_m,
        effective_m,
        refresh: visited.refresh,
        resolved,
        owner: holder,
    }
}

fn millihz_text(millihz: u64) -> String {
    if millihz.is_multiple_of(1000) {
        format!("{}", millihz / 1000)
    } else {
        let contents = format!("{}.{:03}", millihz / 1000, millihz % 1000);
        contents.trim_end_matches('0').to_owned()
    }
}

fn refresh_text(refresh: Option<Refresh>, exact: bool) -> String {
    match refresh {
        None => "unknown".to_owned(),
        Some(this_refresh) if exact => format!("{}/{}", this_refresh.num, this_refresh.den),
        Some(this_refresh) => format!("~{}/{}", this_refresh.num, this_refresh.den),
    }
}

fn request_text(request: CapRequest) -> String {
    match request {
        CapRequest::Off => "off".to_owned(),
        CapRequest::Auto => "auto".to_owned(),
        CapRequest::ShownMilliHz(shown_milli_hz) => millihz_text(u64::from(shown_milli_hz)),
    }
}

pub fn plan_line(
    category: &str,
    request: CapRequest,
    generator: &str,
    backend: &str,
    cap_plan: &CapPlan,
) -> String {
    plan_line_from(category, request, (generator, backend), cap_plan, true)
}

fn plan_line_from(
    category: &str,
    request: CapRequest,
    (generator, backend): (&str, &str),
    cap_plan: &CapPlan,
    exact: bool,
) -> String {
    let (base, displayed, interval, reason) = match cap_plan.resolved {
        Ok(this_resolved) => (
            millihz_text(this_resolved.base_millihz),
            millihz_text(this_resolved.shown_millihz),
            this_resolved.interval_us,
            "ok",
        ),
        Err(why) => ("none".to_owned(), "none".to_owned(), 0, why.as_str()),
    };
    format!(
        "{category} R={} generator={generator} backend={backend} cap={} requested={}x effective={}x n={} base_cap={base} shown_cap={displayed} interval_us={interval} limiter={} reason={reason} epoch={}",
        refresh_text(cap_plan.refresh, exact),
        request_text(request),
        cap_plan.requested_m,
        cap_plan.effective_m,
        cap_plan.effective_m - 1,
        cap_plan.owner.as_str(),
        cap_plan.epoch,
    )
}

static REQUEST: OnceLock<CapRequest> = OnceLock::new();

#[inline(never)]
pub fn request() -> CapRequest {
    #[cfg(test)]
    if let Some(forced) = *testing::REQUEST
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
    {
        return forced;
    }
    *REQUEST.get_or_init(|| match parse_request(env::var(ENV).ok().as_deref()) {
        Ok(request) => request,
        Err(why) => {
            tracing::warn!("frame cap: {why}; the cap stays off");
            CapRequest::Off
        }
    })
}

pub fn active() -> bool {
    request() != CapRequest::Off
}

static REFRESH: AtomicU64 = AtomicU64::new(0);
const ESTIMATED: u64 = 1 << 63;

fn pack_refresh(refresh: Option<Refresh>) -> u64 {
    refresh
        .filter(|this_refresh| this_refresh.valid())
        .map_or(0, |this_refresh| {
            u64::from(this_refresh.num) << 32 | u64::from(this_refresh.den)
        })
}

fn unpack_refresh(number: u64) -> Option<Refresh> {
    let v = number & !ESTIMATED;
    (v != 0).then_some(Refresh {
        num: (v >> 32) as u32,
        den: v as u32,
    })
}

pub(crate) fn observe_refresh(refresh: Option<Refresh>, exact: bool) {
    let packed = pack_refresh(refresh);
    REFRESH.store(
        if packed != 0 && !exact {
            packed | ESTIMATED
        } else {
            packed
        },
        Relaxed,
    );
}

pub(crate) fn refresh() -> Option<Refresh> {
    unpack_refresh(REFRESH.load(Relaxed))
}

pub(crate) fn refresh_exact() -> bool {
    REFRESH.load(Relaxed) & ESTIMATED == 0
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FgCounts {
    pub requested: u32,
    pub accepted: u32,
    pub dynamic: bool,
}

impl FgCounts {
    const fn pack(self) -> u64 {
        (self.requested as u64 & 0xFF)
            | (self.accepted as u64 & 0xFF) << 8
            | (self.dynamic as u64) << 16
    }

    const fn unpack(number: u64) -> Self {
        Self {
            requested: (number & 0xFF) as u32,
            accepted: (number >> 8 & 0xFF) as u32,
            dynamic: number >> 16 & 1 != 0,
        }
    }
}

static FG: AtomicU64 = AtomicU64::new(0);

fn note_fg(change: impl Fn(FgCounts) -> FgCounts) {
    if active() {
        let _ = FG.fetch_update(Relaxed, Relaxed, |v| {
            let following = change(FgCounts::unpack(v)).pack();
            (following != v).then_some(following)
        });
    }
}

pub(crate) fn note_requested(requested: u32) {
    note_fg(|c| FgCounts { requested, ..c });
}

pub(crate) fn note_accepted(accepted: u32, dynamic: bool) {
    note_fg(|c| FgCounts {
        accepted,
        dynamic,
        ..c
    });
}

pub(crate) fn note_off() {
    note_fg(|_| FgCounts {
        requested: 0,
        accepted: 0,
        dynamic: false,
    });
}

pub(crate) fn fg() -> FgCounts {
    FgCounts::unpack(FG.load(Relaxed))
}

pub(crate) const ARMED_ANY: u32 = u32::MAX;
const HOLD_REPORT_PRESENTS: u32 = 4;
static ARMED: AtomicU32 = AtomicU32::new(0);
static HELD: AtomicU32 = AtomicU32::new(0);
static HELD_RECENT: Mutex<transitions::Recent> = Mutex::new(transitions::Recent::new());

pub(crate) fn armed_generated(cap_plan: &CapPlan, enforced_ns: u64) -> u32 {
    match (cap_plan.owner, cap_plan.resolved) {
        (Owner::Off, _) | (_, Err(_)) => ARMED_ANY,
        (_, Ok(r)) if enforced_ns >= r.fallback_ns => r.multiplier - 1,
        _ => 0,
    }
}

pub(crate) fn arm(generated: u32) {
    ARMED.store(generated, Relaxed);
}

pub(crate) fn gate_upshift(accepted: u32, desired: u32) -> u32 {
    if desired <= accepted || !active() || ARMED.load(Relaxed) >= desired {
        HELD.store(0, Relaxed);
        return desired;
    }
    if HELD.fetch_add(1, Relaxed) + 1 == HOLD_REPORT_PRESENTS {
        report_held(accepted, desired);
    }
    accepted
}

fn report_held(accepted: u32, desired: u32) {
    let narrow = |number: u32| u8::try_from(number).unwrap_or(u8::MAX);
    let frame = reflex::presenting();
    let record = transitions::Record {
        cause: transitions::Cause::Held,
        ok: false,
        prior: narrow(accepted),
        attempted: narrow(desired),
        accepted: narrow(accepted),
        prior_streak: 0,
        new_streak: 0,
        grace: 0,
        frame,
        code: 0,
        status: 0,
    };
    if let Ok(mut recent) = HELD_RECENT.try_lock() {
        transitions::RING.push(&record, &mut recent, frame);
    }
}

static EPOCH: AtomicU64 = AtomicU64::new(0);

type Names = (&'static str, &'static str);

struct Last {
    seen: Observed,
    names: Names,
    plan: CapPlan,
}

static LAST: Mutex<Option<Last>> = Mutex::new(None);
static LAST_REFLEX_CAP_FPS: AtomicU16 = AtomicU16::new(0);

pub(crate) fn last_reflex_cap_fps() -> u16 {
    LAST_REFLEX_CAP_FPS.load(Relaxed)
}

pub(crate) fn refresh_plan(
    request: CapRequest,
    visited: Observed,
    names: Names,
) -> (CapPlan, bool) {
    let mut latest = LAST.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(this_last) = latest.as_ref()
        && this_last.seen == visited
        && this_last.names == names
    {
        return (this_last.plan, false);
    }
    let previous = latest
        .as_ref()
        .map(|this_last| (this_last.plan, this_last.names));
    let mut following = plan(request, visited, EPOCH.load(Relaxed), CapPolicy::default());
    let modified = previous.is_none_or(|(p, n)| {
        (p.resolved, p.owner, p.effective_m, n)
            != (
                following.resolved,
                following.owner,
                following.effective_m,
                names,
            )
    });
    if modified {
        following.epoch = EPOCH.fetch_add(1, Relaxed) + 1;
    } else if let Some((p, _)) = previous {
        following.epoch = p.epoch;
    }
    let limit = match (following.owner, following.resolved) {
        (Owner::Reflex, Ok(r)) => ((r.shown_millihz + 500) / 1000) as u16,
        _ => 0,
    };
    LAST_REFLEX_CAP_FPS.store(limit, Relaxed);
    *latest = Some(Last {
        seen: visited,
        names,
        plan: following,
    });
    (following, modified)
}

static BOOT_SAID: AtomicBool = AtomicBool::new(false);

pub(crate) fn say_plan(request: CapRequest, names: Names, p: &CapPlan) {
    let kind = if BOOT_SAID.swap(true, Relaxed) {
        "fg_cap"
    } else {
        "fg_boot"
    };
    tracing::info!(
        "{}",
        plan_line_from(kind, request, names, p, refresh_exact())
    );
}

pub(crate) fn boot_said() -> bool {
    BOOT_SAID.load(Relaxed)
}

pub(crate) mod transitions {
    use std::sync::atomic::{
        AtomicU64,
        Ordering::{Acquire, Relaxed, Release},
    };

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    #[repr(u8)]
    pub(crate) enum Cause {
        Enabled = 0,
        Toggle = 1,
        TagGap = 2,
        ApiRejected = 3,
        Reset = 4,
        Readback = 5,
        Multiplier = 6,
        Held = 7,
    }

    impl Cause {
        #[cfg(test)]
        pub(crate) const ALL_FOR_TESTS: [Self; 8] = Self::ALL;
        const ALL: [Self; 8] = [
            Self::Enabled,
            Self::Toggle,
            Self::TagGap,
            Self::ApiRejected,
            Self::Reset,
            Self::Readback,
            Self::Multiplier,
            Self::Held,
        ];

        fn as_str(self) -> &'static str {
            match self {
                Self::Enabled => "enabled",
                Self::Toggle => "toggle",
                Self::TagGap => "tag_gap",
                Self::ApiRejected => "api_rejected",
                Self::Reset => "reset",
                Self::Readback => "readback",
                Self::Multiplier => "multiplier",
                Self::Held => "upshift_held",
            }
        }
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(crate) struct Record {
        pub cause: Cause,
        pub ok: bool,
        pub prior: u8,
        pub attempted: u8,
        pub accepted: u8,
        pub prior_streak: u8,
        pub new_streak: u8,
        pub grace: u8,
        pub frame: u64,
        pub code: i32,
        pub status: u32,
    }

    impl Record {
        pub(crate) fn signature(&self) -> u64 {
            self.pack()[2] & 0xFFFF_FFFF
        }

        fn pack(&self) -> [u64; 3] {
            [
                self.frame,
                u64::from(self.code as u32) | u64::from(self.status) << 32,
                self.cause as u64
                    | u64::from(self.ok) << 7
                    | u64::from(self.prior) << 8
                    | u64::from(self.attempted) << 16
                    | u64::from(self.accepted) << 24
                    | u64::from(self.prior_streak) << 32
                    | u64::from(self.new_streak) << 40,
            ]
        }

        fn unpack(w: [u64; 3], grace: u8) -> Self {
            Self {
                cause: Cause::ALL[(w[2] & 0x7F) as usize % Cause::ALL.len()],
                ok: w[2] >> 7 & 1 != 0,
                prior: (w[2] >> 8) as u8,
                attempted: (w[2] >> 16) as u8,
                accepted: (w[2] >> 24) as u8,
                prior_streak: (w[2] >> 32) as u8,
                new_streak: (w[2] >> 40) as u8,
                grace,
                frame: w[0],
                code: w[1] as u32 as i32,
                status: (w[1] >> 32) as u32,
            }
        }
    }

    fn multiplier(generated: u8) -> String {
        if generated == 0 {
            "off".to_owned()
        } else {
            format!("{}x", u32::from(generated) + 1)
        }
    }

    pub(crate) fn line(record: &Record, repeats: u64) -> String {
        format!(
            "{} reason={} prior={} attempted={} accepted={} untagged_streak={}->{} grace={} frame={} code={} status={:#x} repeats={repeats}",
            if record.ok {
                "fg_transition"
            } else {
                "fg_transition_failed"
            },
            record.cause.as_str(),
            multiplier(record.prior),
            multiplier(record.attempted),
            multiplier(record.accepted),
            record.prior_streak,
            record.new_streak,
            record.grace,
            record.frame,
            record.code,
            record.status,
        )
    }

    const SLOTS: usize = 16;
    const WINDOW: u64 = 240;

    pub(crate) struct Ring {
        slots: [[AtomicU64; 4]; SLOTS],
        head: AtomicU64,
        tail: AtomicU64,
        dropped: AtomicU64,
        coalesced: AtomicU64,
    }

    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub(crate) struct Recent {
        signatures: [u64; 2],
        at: u64,
        seen: bool,
    }

    impl Recent {
        pub(crate) const fn new() -> Self {
            Self {
                signatures: [0; 2],
                at: 0,
                seen: false,
            }
        }
    }

    impl Ring {
        pub(crate) const fn new() -> Self {
            Self {
                slots: [const { [const { AtomicU64::new(0) }; 4] }; SLOTS],
                head: AtomicU64::new(0),
                tail: AtomicU64::new(0),
                dropped: AtomicU64::new(0),
                coalesced: AtomicU64::new(0),
            }
        }

        pub(crate) fn push(&self, record: &Record, recent: &mut Recent, presents: u64) -> bool {
            let signature = record.signature();
            if recent.seen
                && presents.saturating_sub(recent.at) < WINDOW
                && recent.signatures.contains(&signature)
            {
                self.coalesced.fetch_add(1, Relaxed);
                return false;
            }
            *recent = Recent {
                signatures: [recent.signatures[1], signature],
                at: presents,
                seen: true,
            };
            let head = self.head.load(Relaxed);
            if head - self.tail.load(Acquire) >= SLOTS as u64 {
                self.dropped.fetch_add(1, Relaxed);
                return false;
            }
            let slot = &self.slots[(head % SLOTS as u64) as usize];
            let [left, right, c] = record.pack();
            slot[0].store(left, Relaxed);
            slot[1].store(right, Relaxed);
            slot[2].store(c, Relaxed);
            slot[3].store(
                u64::from(record.grace) | self.coalesced.swap(0, Relaxed) << 8,
                Relaxed,
            );
            self.head.store(head + 1, Release);
            true
        }

        pub(crate) fn drain(&self, mut each: impl FnMut(Record, u64)) -> u64 {
            let head = self.head.load(Acquire);
            let mut tail = self.tail.load(Relaxed);
            while tail < head {
                let slot = &self.slots[(tail % SLOTS as u64) as usize];
                let extra = slot[3].load(Relaxed);
                each(
                    Record::unpack(
                        [
                            slot[0].load(Relaxed),
                            slot[1].load(Relaxed),
                            slot[2].load(Relaxed),
                        ],
                        extra as u8,
                    ),
                    extra >> 8,
                );
                tail += 1;
            }
            self.tail.store(tail, Release);
            self.dropped.swap(0, Relaxed)
        }
    }

    pub(crate) static RING: Ring = Ring::new();

    pub(crate) fn say_queued() {
        let dropped = RING.drain(|r, repeats| tracing::info!("{}", line(&r, repeats)));
        if dropped != 0 {
            tracing::warn!(
                dropped,
                "fg_transition: records dropped while the queue was full"
            );
        }
    }
}

#[cfg(test)]
pub(crate) mod counting {
    use std::alloc::{GlobalAlloc, Layout, System};
    use std::cell::Cell;

    thread_local! {
        static ALLOCATIONS: Cell<u64> = const { Cell::new(0) };
    }

    fn count() {
        let _ = ALLOCATIONS.try_with(|n| n.set(n.get() + 1));
    }

    struct Counting;

    unsafe impl GlobalAlloc for Counting {
        unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
            count();
            unsafe { System.alloc(layout) }
        }

        unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
            count();
            unsafe { System.alloc_zeroed(layout) }
        }

        unsafe fn realloc(&self, pointer: *mut u8, layout: Layout, size: usize) -> *mut u8 {
            count();
            unsafe { System.realloc(pointer, layout, size) }
        }

        unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
            unsafe { System.dealloc(pointer, layout) }
        }
    }

    #[global_allocator]
    static COUNTING: Counting = Counting;

    pub(crate) fn allocations<R>(callback: impl FnOnce() -> R) -> (R, u64) {
        let earlier = ALLOCATIONS.with(Cell::get);
        let f_result = callback();
        (f_result, ALLOCATIONS.with(Cell::get) - earlier)
    }
}

#[cfg(test)]
pub(crate) mod testing {
    pub(crate) static TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    pub(crate) static REQUEST: std::sync::Mutex<Option<super::CapRequest>> =
        std::sync::Mutex::new(None);

    pub(crate) fn force(request: Option<super::CapRequest>) {
        *REQUEST
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = request;
    }

    pub(crate) fn reset() {
        *super::LAST.lock().unwrap() = None;
        super::EPOCH.store(0, super::Relaxed);
        super::LAST_REFLEX_CAP_FPS.store(0, super::Relaxed);
        super::REFRESH.store(0, super::Relaxed);
        super::FG.store(0, super::Relaxed);
        super::ARMED.store(0, super::Relaxed);
        super::HELD.store(0, super::Relaxed);
        super::BOOT_SAID.store(false, super::Relaxed);
        *super::HELD_RECENT
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = super::transitions::Recent::new();
    }

    pub(crate) fn drain_records() -> Vec<super::transitions::Record> {
        let mut records = Vec::new();
        super::transitions::RING.drain(|r, _| records.push(r));
        records
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn auto(refresh: Refresh, number: u32) -> Resolved {
        resolve_cap(
            CapRequest::Auto,
            Some(refresh),
            number,
            CapPolicy::default(),
        )
        .unwrap()
    }

    #[test]
    fn parse_accepts_off_auto_and_shown_decimals_and_rejects_the_rest() {
        assert_eq!(parse_request(None), Ok(CapRequest::Off));
        assert_eq!(parse_request(Some("")), Ok(CapRequest::Off));
        assert_eq!(parse_request(Some("  ")), Ok(CapRequest::Off));
        assert_eq!(parse_request(Some("OFF")), Ok(CapRequest::Off));
        assert_eq!(parse_request(Some(" Auto ")), Ok(CapRequest::Auto));
        assert_eq!(
            parse_request(Some("138")),
            Ok(CapRequest::ShownMilliHz(138_000))
        );
        assert_eq!(
            parse_request(Some("137.5")),
            Ok(CapRequest::ShownMilliHz(137_500))
        );
        assert_eq!(
            parse_request(Some("59.94")),
            Ok(CapRequest::ShownMilliHz(59_940))
        );
        assert_eq!(
            parse_request(Some("10")),
            Ok(CapRequest::ShownMilliHz(10_000))
        );
        assert_eq!(
            parse_request(Some("1000.000")),
            Ok(CapRequest::ShownMilliHz(1_000_000))
        );
        for bad in [
            "9.999", "1000.001", "0", "-60", "60.", ".5", "60.1234", "1e2", "60fps", "nan", "inf",
            "99999",
        ] {
            assert!(parse_request(Some(bad)).is_err(), "{bad} must be rejected");
        }
    }

    #[test]
    fn auto_matches_the_blueprint_refresh_table() {
        let table_rows = [
            (60, 1, 59_000, 16_950),
            (120, 2, 58_000, 17_242),
            (144, 2, 69_000, 14_493),
            (165, 2, 78_000, 12_821),
            (240, 3, 74_000, 13_514),
            (240, 2, 112_000, 8_929),
            (360, 5, 64_000, 15_625),
        ];
        for (hz, m, base, interval) in table_rows {
            let auto_result = auto(Refresh::hz(hz), m);
            assert_eq!(
                (auto_result.base_millihz, auto_result.interval_us),
                (base, interval),
                "{hz} Hz at {m}x"
            );
            assert_eq!(auto_result.shown_millihz, base * u64::from(m));
            assert_eq!(
                auto_result.fallback_ns,
                (1_000_000_000_000u64).div_ceil(base)
            );
        }
    }

    #[test]
    fn auto_keeps_rational_refresh_exact_until_the_floor() {
        let ntsc60 = Refresh {
            num: 60_000,
            den: 1001,
        };
        let ntsc120 = Refresh {
            num: 120_000,
            den: 1001,
        };
        assert_eq!(auto(ntsc60, 1).base_millihz, 58_000);
        assert_eq!(auto(ntsc120, 1).base_millihz, 115_000);
        assert_eq!(auto(ntsc120, 2).base_millihz, 57_000);
        assert_eq!(auto(ntsc120, 2).interval_us, 17_544);
        assert_eq!(
            auto(Refresh { num: 288, den: 2 }, 2),
            auto(Refresh::hz(144), 2)
        );
    }

    #[test]
    fn manual_divides_the_shown_limit_without_rounding_the_base() {
        let resolve_cap_result = resolve_cap(
            CapRequest::ShownMilliHz(137_500),
            None,
            2,
            CapPolicy::default(),
        )
        .unwrap();
        assert_eq!(resolve_cap_result.base_millihz, 68_750);
        assert_eq!(resolve_cap_result.interval_us, 14_546);
        assert_eq!(resolve_cap_result.fallback_ns, 14_545_455);
        let resolve_cap_result = resolve_cap(
            CapRequest::ShownMilliHz(59_940),
            None,
            1,
            CapPolicy::default(),
        )
        .unwrap();
        assert_eq!(
            (
                resolve_cap_result.interval_us,
                resolve_cap_result.fallback_ns
            ),
            (16_684, 16_683_351)
        );
        let resolve_cap_result = resolve_cap(
            CapRequest::ShownMilliHz(1_000_000),
            None,
            1,
            CapPolicy::default(),
        )
        .unwrap();
        assert_eq!(
            (
                resolve_cap_result.interval_us,
                resolve_cap_result.fallback_ns
            ),
            (1_000, 1_000_000)
        );
        let resolve_cap_result = resolve_cap(
            CapRequest::ShownMilliHz(138_000),
            None,
            3,
            CapPolicy::default(),
        )
        .unwrap();
        assert_eq!(
            (
                resolve_cap_result.base_millihz,
                resolve_cap_result.interval_us
            ),
            (46_000, 21_740)
        );
        let resolve_cap_result = resolve_cap(
            CapRequest::ShownMilliHz(100_000),
            None,
            3,
            CapPolicy::default(),
        )
        .unwrap();
        assert_eq!(
            (
                resolve_cap_result.base_millihz,
                resolve_cap_result.shown_millihz,
                resolve_cap_result.interval_us
            ),
            (33_333, 100_000, 30_000)
        );
        assert_eq!(millihz_text(resolve_cap_result.shown_millihz), "100");
    }

    #[test]
    fn unresolvable_requests_fail_closed() {
        let cap_policy = CapPolicy::default();
        assert_eq!(
            resolve_cap(CapRequest::Off, Some(Refresh::hz(144)), 2, cap_policy),
            Err(Unresolved::Off)
        );
        assert_eq!(
            resolve_cap(CapRequest::Auto, None, 2, cap_policy),
            Err(Unresolved::NoRefresh)
        );
        assert_eq!(
            resolve_cap(
                CapRequest::Auto,
                Some(Refresh { num: 1, den: 1 }),
                1,
                cap_policy
            ),
            Err(Unresolved::NoRefresh)
        );
        assert_eq!(
            resolve_cap(
                CapRequest::Auto,
                Some(Refresh { num: 144, den: 0 }),
                1,
                cap_policy
            ),
            Err(Unresolved::NoRefresh)
        );
        assert_eq!(
            resolve_cap(CapRequest::Auto, Some(Refresh::hz(144)), 0, cap_policy),
            Err(Unresolved::BadMultiplier)
        );
        assert_eq!(
            resolve_cap(CapRequest::Auto, Some(Refresh::hz(144)), 7, cap_policy),
            Err(Unresolved::BadMultiplier)
        );
        assert_eq!(
            resolve_cap(
                CapRequest::ShownMilliHz(10_000),
                None,
                6,
                CapPolicy {
                    min_base_millihz: 2_000,
                    ..cap_policy
                }
            ),
            Err(Unresolved::BaseOutOfRange)
        );
        assert_eq!(
            resolve_cap(
                CapRequest::Auto,
                Some(Refresh {
                    num: u32::MAX,
                    den: 1
                }),
                1,
                cap_policy
            ),
            Err(Unresolved::BaseOutOfRange)
        );
    }

    fn seen(requested: u32, confirmed: u32, reflex: bool, title_ns: u64) -> Observed {
        Observed {
            refresh: Some(Refresh::hz(240)),
            requested_generated: requested,
            confirmed_generated: confirmed,
            vendor_pacer: false,
            dynamic_target: false,
            reflex_can_limit: reflex,
            title_interval_ns: title_ns,
        }
    }

    #[test]
    fn upshift_arms_the_lower_base_before_the_driver_confirms_and_holds_it_through_a_downshift() {
        let unlimited = 1_000_000;
        let two = plan(
            CapRequest::Auto,
            seen(1, 1, true, unlimited),
            1,
            CapPolicy::default(),
        );
        assert_eq!((two.effective_m, two.reflex_interval_us()), (2, 8_929));
        let warming = plan(
            CapRequest::Auto,
            seen(2, 1, true, unlimited),
            2,
            CapPolicy::default(),
        );
        assert_eq!(
            (warming.effective_m, warming.reflex_interval_us()),
            (3, 13_514)
        );
        let confirmed = plan(
            CapRequest::Auto,
            seen(2, 2, true, unlimited),
            3,
            CapPolicy::default(),
        );
        assert_eq!(confirmed.reflex_interval_us(), 13_514);
        let asking_down = plan(
            CapRequest::Auto,
            seen(1, 2, true, unlimited),
            4,
            CapPolicy::default(),
        );
        assert_eq!(asking_down.reflex_interval_us(), 13_514);
        let down = plan(
            CapRequest::Auto,
            seen(1, 1, true, unlimited),
            5,
            CapPolicy::default(),
        );
        assert_eq!(down.reflex_interval_us(), 8_929);
    }

    #[test]
    fn exactly_one_owner_paces_and_reflex_and_the_clock_never_both_hold_an_interval() {
        for resolved in [false, true] {
            for vendor_pacer in [false, true] {
                for dynamic_target in [false, true] {
                    for reflex_can_limit in [false, true] {
                        for title_interval_ns in [0, 1_000_000, 13_513_513, 13_514_000, 16_666_667]
                        {
                            let owner_inputs = OwnerInputs {
                                resolved,
                                vendor_pacer,
                                dynamic_target,
                                reflex_can_limit,
                                title_interval_ns,
                                cap_interval_ns: 13_513_514,
                            };
                            let holder = choose_owner(owner_inputs);
                            let cap_plan = CapPlan {
                                epoch: 1,
                                requested_m: 3,
                                effective_m: 3,
                                refresh: Some(Refresh::hz(240)),
                                resolved: if resolved {
                                    Ok(auto(Refresh::hz(240), 3))
                                } else {
                                    Err(Unresolved::NoRefresh)
                                },
                                owner: holder,
                            };
                            assert!(
                                !(cap_plan.reflex_interval_us() != 0
                                    && cap_plan.clock_override().is_some()),
                                "{owner_inputs:?}"
                            );
                            if !resolved || vendor_pacer || dynamic_target {
                                assert_eq!(holder, Owner::Off);
                            } else if title_interval_ns >= 13_513_514 {
                                assert_eq!(
                                    holder,
                                    Owner::Title,
                                    "a stricter title cap stays the sole owner"
                                );
                            } else if reflex_can_limit && title_interval_ns <= UNLIMITED_TITLE_NS {
                                assert_eq!(
                                    (holder, cap_plan.reflex_interval_us()),
                                    (Owner::Reflex, 13_514)
                                );
                            } else {
                                assert_eq!(
                                    (holder, cap_plan.clock_override()),
                                    (Owner::FallbackClock, Some(Duration::from_nanos(13_513_514)))
                                );
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn a_title_pin_or_focus_throttle_keeps_reflex_from_arming_a_second_schedule() {
        let pinned = Observed {
            refresh: Some(Refresh::hz(60)),
            ..seen(0, 0, true, 8_333_333)
        };
        let plan_result = plan(
            CapRequest::ShownMilliHz(60_000),
            pinned,
            1,
            CapPolicy::default(),
        );
        assert_eq!(
            (
                plan_result.owner,
                plan_result.reflex_interval_us(),
                plan_result.clock_override()
            ),
            (
                Owner::FallbackClock,
                0,
                Some(Duration::from_nanos(16_666_667))
            )
        );
        let unfocused = Observed {
            title_interval_ns: 33_333_000,
            ..pinned
        };
        let plan_result = plan(
            CapRequest::ShownMilliHz(60_000),
            unfocused,
            2,
            CapPolicy::default(),
        );
        assert_eq!(
            (
                plan_result.owner,
                plan_result.reflex_interval_us(),
                plan_result.clock_override()
            ),
            (Owner::Title, 0, None)
        );
        let free = Observed {
            title_interval_ns: 1_000_000,
            ..pinned
        };
        let plan_result = plan(
            CapRequest::ShownMilliHz(60_000),
            free,
            3,
            CapPolicy::default(),
        );
        assert_eq!(
            (
                plan_result.owner,
                plan_result.reflex_interval_us(),
                plan_result.clock_override()
            ),
            (Owner::Reflex, 16_667, None)
        );
    }

    #[test]
    fn fallback_clock_keeps_fractional_nanoseconds() {
        let plan_result = plan(
            CapRequest::ShownMilliHz(137_500),
            Observed {
                refresh: None,
                ..seen(1, 1, false, 1_000_000)
            },
            1,
            CapPolicy::default(),
        );
        assert_eq!(plan_result.owner, Owner::FallbackClock);
        assert_eq!(plan_result.reflex_interval_us(), 0);
        assert_eq!(
            plan_result.clock_override(),
            Some(Duration::from_nanos(14_545_455))
        );
    }

    #[test]
    fn plan_lines_name_every_field() {
        let plan_result = plan(
            CapRequest::Auto,
            Observed {
                refresh: Some(Refresh::hz(144)),
                ..seen(1, 1, true, 1_000_000)
            },
            7,
            CapPolicy::default(),
        );
        assert_eq!(
            plan_line(
                "fg_boot",
                CapRequest::Auto,
                "skodar",
                "skodar_sl",
                &plan_result
            ),
            "fg_boot R=144/1 generator=skodar backend=skodar_sl cap=auto requested=2x effective=2x n=1 base_cap=69 shown_cap=138 interval_us=14493 limiter=reflex reason=ok epoch=7"
        );
        let plan_result = plan(
            CapRequest::ShownMilliHz(137_500),
            Observed {
                refresh: None,
                ..seen(1, 1, false, 1_000_000)
            },
            2,
            CapPolicy::default(),
        );
        assert_eq!(
            plan_line(
                "fg_cap",
                CapRequest::ShownMilliHz(137_500),
                "skodar",
                "nvapi",
                &plan_result
            ),
            "fg_cap R=unknown generator=skodar backend=nvapi cap=137.5 requested=2x effective=2x n=1 base_cap=68.75 shown_cap=137.5 interval_us=14546 limiter=clock reason=ok epoch=2"
        );
        assert_eq!(
            plan_line_from(
                "fg_boot",
                CapRequest::Auto,
                ("dlss_sl", "streamline"),
                &plan(
                    CapRequest::Auto,
                    Observed {
                        refresh: Some(Refresh::hz(60)),
                        ..seen(0, 0, false, 1_000_000)
                    },
                    3,
                    CapPolicy::default()
                ),
                false
            ),
            "fg_boot R=~60/1 generator=dlss_sl backend=streamline cap=auto requested=1x effective=1x n=0 base_cap=59 shown_cap=59 interval_us=16950 limiter=clock reason=ok epoch=3"
        );
    }

    #[test]
    fn refresh_plan_bumps_the_epoch_only_when_the_paced_result_or_names_change() {
        let _one = testing::TEST_LOCK
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        testing::reset();
        let (first, modified) = refresh_plan(
            CapRequest::Off,
            seen(1, 1, true, 1_000_000),
            ("skodar", "skodar_sl"),
        );
        assert_eq!(
            (first.epoch, modified, first.reflex_interval_us()),
            (1, true, 0)
        );
        let (second, modified) = refresh_plan(
            CapRequest::Off,
            seen(1, 1, true, 2_000_000),
            ("skodar", "skodar_sl"),
        );
        assert_eq!((second.epoch, modified), (1, false));
        let (c, modified) = refresh_plan(
            CapRequest::Auto,
            seen(1, 1, true, 1_000_000),
            ("skodar", "skodar_sl"),
        );
        assert_eq!(
            (c.epoch, modified, c.reflex_interval_us()),
            (2, true, 8_929)
        );
        assert_eq!(c.resolved.unwrap().base_millihz, 112_000);
        assert_eq!(last_reflex_cap_fps(), 224);
        let (d, modified) = refresh_plan(
            CapRequest::Auto,
            seen(1, 1, true, 1_000_000),
            ("skodar", "nvapi"),
        );
        assert_eq!((d.epoch, modified), (3, true));
        refresh_plan(
            CapRequest::Auto,
            seen(1, 1, false, 1_000_000),
            ("skodar", "nvapi"),
        );
        assert_eq!(last_reflex_cap_fps(), 0);
        testing::reset();
    }

    #[test]
    fn the_policy_keeps_the_hard_base_floor_under_the_shown_ceiling() {
        let auto = CapRequest::Auto;
        assert_eq!(policy_generated(auto, Some(Refresh::hz(144)), 2, 60), 1);
        let two = resolve_cap(auto, Some(Refresh::hz(144)), 2, CapPolicy::default()).unwrap();
        assert_eq!((two.base_millihz, two.shown_millihz), (69_000, 138_000));
        assert_eq!(policy_generated(auto, Some(Refresh::hz(120)), 2, 60), 0);
        assert_eq!(policy_generated(auto, Some(Refresh::hz(120)), 1, 60), 0);
        assert_eq!(policy_generated(auto, Some(Refresh::hz(240)), 3, 60), 2);
        assert_eq!(policy_generated(auto, Some(Refresh::hz(144)), 2, 0), 2);
        assert_eq!(policy_generated(auto, None, 2, 60), 2);
        assert_eq!(
            policy_generated(CapRequest::ShownMilliHz(138_000), None, 2, 60),
            1
        );
        assert_eq!(
            policy_generated(CapRequest::ShownMilliHz(138_000), None, 0, 60),
            0
        );
        assert_eq!(
            policy_generated(CapRequest::Off, Some(Refresh::hz(144)), 2, 60),
            2
        );
    }

    #[test]
    fn the_pacer_follows_the_accepted_count_and_holds_the_higher_while_pending() {
        let manual = CapRequest::ShownMilliHz(138_000);
        let seen_fg = |fg_counts: FgCounts| Observed {
            refresh: None,
            requested_generated: fg_counts.requested,
            confirmed_generated: fg_counts.accepted,
            dynamic_target: fg_counts.dynamic,
            ..seen(0, 0, false, 1_000_000)
        };
        let base = |fg_counts: FgCounts| {
            plan(manual, seen_fg(fg_counts), 1, CapPolicy::default())
                .resolved
                .map(|this_resolved| this_resolved.base_millihz)
        };
        assert_eq!(
            base(FgCounts {
                requested: 2,
                accepted: 2,
                dynamic: false
            }),
            Ok(46_000)
        );
        assert_eq!(
            base(FgCounts {
                requested: 2,
                accepted: 1,
                dynamic: false
            }),
            Ok(46_000)
        );
        assert_eq!(
            base(FgCounts {
                requested: 1,
                accepted: 2,
                dynamic: false
            }),
            Ok(46_000)
        );
        assert_eq!(
            base(FgCounts {
                requested: 1,
                accepted: 1,
                dynamic: false
            }),
            Ok(69_000)
        );
        assert_eq!(
            base(FgCounts {
                requested: 0,
                accepted: 0,
                dynamic: false
            }),
            Ok(138_000)
        );
        let dynamic = plan(
            manual,
            seen_fg(FgCounts {
                requested: 2,
                accepted: 2,
                dynamic: true,
            }),
            1,
            CapPolicy::default(),
        );
        assert_eq!(dynamic.owner, Owner::Off);
        for item in [
            FgCounts {
                requested: 5,
                accepted: 3,
                dynamic: true,
            },
            FgCounts::default(),
            FgCounts {
                requested: 0,
                accepted: 2,
                dynamic: false,
            },
        ] {
            assert_eq!(FgCounts::unpack(item.pack()), item);
        }
    }

    #[test]
    fn fg_counts_publish_only_while_the_cap_is_on() {
        let _one = testing::TEST_LOCK
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        testing::reset();
        testing::force(Some(CapRequest::Off));
        note_requested(2);
        note_accepted(2, true);
        assert_eq!(fg(), FgCounts::default());
        testing::force(Some(CapRequest::Auto));
        note_requested(2);
        note_accepted(1, false);
        assert_eq!(
            fg(),
            FgCounts {
                requested: 2,
                accepted: 1,
                dynamic: false
            }
        );
        testing::force(None);
        testing::reset();
    }

    #[test]
    fn an_upshift_waits_until_the_slower_base_is_enforced_and_reports_the_delay_once() {
        let _one = testing::TEST_LOCK
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        testing::reset();
        testing::drain_records();
        testing::force(Some(CapRequest::Auto));
        let location = |number: u32| {
            plan(
                CapRequest::Auto,
                Observed {
                    refresh: Some(Refresh::hz(240)),
                    ..seen(number - 1, number - 1, true, 1_000_000)
                },
                1,
                CapPolicy::default(),
            )
        };
        let three = location(3);
        let three_ns = three.resolved.unwrap().fallback_ns;
        let two_ns = location(2).resolved.unwrap().fallback_ns;
        assert!(two_ns < three_ns);
        assert_eq!(gate_upshift(0, 1), 0);
        arm(armed_generated(&three, two_ns));
        assert_eq!(armed_generated(&three, two_ns), 0);
        let retained: Vec<u32> = (0..64).map(|_| gate_upshift(1, 2)).collect();
        assert_eq!(retained, [1; 64]);
        let delays: Vec<_> = testing::drain_records()
            .into_iter()
            .filter(|item| item.cause == transitions::Cause::Held)
            .collect();
        assert_eq!(delays.len(), 1);
        assert_eq!(
            (
                delays[0].ok,
                delays[0].prior,
                delays[0].attempted,
                delays[0].accepted
            ),
            (false, 1, 2, 1)
        );
        assert_eq!(
            transitions::line(&delays[0], 0)
                .split(' ')
                .take(4)
                .collect::<Vec<_>>(),
            [
                "fg_transition_failed",
                "reason=upshift_held",
                "prior=2x",
                "attempted=3x"
            ]
        );
        arm(armed_generated(&three, three_ns));
        assert_eq!(gate_upshift(1, 2), 2);
        assert_eq!(gate_upshift(2, 1), 1);
        arm(0);
        assert_eq!(gate_upshift(1, 2), 1);
        arm(armed_generated(
            &plan(
                CapRequest::Off,
                seen(1, 1, true, 1_000_000),
                1,
                CapPolicy::default(),
            ),
            0,
        ));
        assert_eq!(gate_upshift(1, 2), 2);
        testing::force(Some(CapRequest::Off));
        arm(0);
        assert_eq!(gate_upshift(0, 3), 3);
        testing::force(None);
        testing::reset();
    }

    fn record(cause: transitions::Cause, frame: u64) -> transitions::Record {
        transitions::Record {
            cause,
            ok: true,
            prior: 1,
            attempted: 0,
            accepted: 0,
            prior_streak: 0,
            new_streak: 3,
            grace: 2,
            frame,
            code: 0,
            status: 0,
        }
    }

    #[test]
    fn transitions_queue_without_formatting_coalesce_alternation_and_drop_when_full() {
        use transitions::{Cause, Recent, Ring, line};
        let ring = Ring::new();
        let mut recent = Recent::new();
        assert!(ring.push(&record(Cause::TagGap, 10), &mut recent, 10));
        let enabled = transitions::Record {
            cause: Cause::Enabled,
            prior: 0,
            attempted: 1,
            accepted: 1,
            ..record(Cause::Enabled, 11)
        };
        assert!(ring.push(&enabled, &mut recent, 11));
        for index in 12..40 {
            let r = if index % 2 == 0 {
                record(Cause::TagGap, index)
            } else {
                enabled
            };
            assert!(!ring.push(&r, &mut recent, index));
        }
        let up = transitions::Record {
            cause: Cause::Multiplier,
            prior: 1,
            attempted: 2,
            accepted: 2,
            ..enabled
        };
        assert!(ring.push(&up, &mut recent, 41));
        assert!(ring.push(&record(Cause::TagGap, 400), &mut recent, 400));
        let mut lines = Vec::new();
        assert_eq!(ring.drain(|r, repeats| lines.push(line(&r, repeats))), 0);
        assert_eq!(
            lines,
            [
                "fg_transition reason=tag_gap prior=2x attempted=off accepted=off untagged_streak=0->3 grace=2 frame=10 code=0 status=0x0 repeats=0",
                "fg_transition reason=enabled prior=off attempted=2x accepted=2x untagged_streak=0->3 grace=2 frame=11 code=0 status=0x0 repeats=0",
                "fg_transition reason=multiplier prior=2x attempted=3x accepted=3x untagged_streak=0->3 grace=2 frame=11 code=0 status=0x0 repeats=28",
                "fg_transition reason=tag_gap prior=2x attempted=off accepted=off untagged_streak=0->3 grace=2 frame=400 code=0 status=0x0 repeats=0",
            ]
        );
        let failed = transitions::Record {
            cause: Cause::Reset,
            ok: false,
            prior: 2,
            attempted: 0,
            accepted: 2,
            code: -7,
            ..record(Cause::Reset, 5)
        };
        let mut recent = Recent::new();
        for index in 0..20 {
            let this_record = transitions::Record {
                cause: Cause::ALL_FOR_TESTS[index % Cause::ALL_FOR_TESTS.len()],
                frame: index as u64,
                ..failed
            };
            ring.push(&this_record, &mut recent, 1_000 * index as u64);
        }
        let mut visited = Vec::new();
        assert_eq!(ring.drain(|r, _| visited.push(r)), 4);
        assert_eq!(visited.len(), 16);
        assert_eq!(
            visited[0],
            transitions::Record {
                cause: Cause::Enabled,
                frame: 0,
                ..failed
            }
        );
        assert_eq!(
            line(&visited[4], 0),
            "fg_transition_failed reason=reset prior=3x attempted=off accepted=3x untagged_streak=0->3 grace=2 frame=4 code=-7 status=0x0 repeats=0"
        );
    }

    #[test]
    fn the_present_side_of_the_cap_never_allocates() {
        let _one = testing::TEST_LOCK
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        testing::reset();
        let ring = transitions::Ring::new();
        let mut recent = transitions::Recent::new();
        let up = transitions::Record {
            cause: transitions::Cause::Multiplier,
            prior: 1,
            attempted: 2,
            accepted: 2,
            ..record(transitions::Cause::Multiplier, 7)
        };
        let mut allocations = Vec::with_capacity(2);
        for request in [CapRequest::Off, CapRequest::Auto] {
            testing::force(Some(request));
            let warm = (fg(), gate_upshift(1, 2));
            let (_, counted) = counting::allocations(|| {
                note_requested(2);
                note_accepted(1, false);
                let gated = gate_upshift(fg().accepted, fg().requested);
                let queued = (0..40)
                    .map(|index| ring.push(&up, &mut recent, index))
                    .filter(|&item| item)
                    .count();
                (
                    gated,
                    queued,
                    policy_generated(request, Some(Refresh::hz(144)), 2, 60),
                )
            });
            allocations.push((request, counted, warm));
        }
        testing::force(None);
        testing::reset();
        let counted: Vec<_> = allocations
            .iter()
            .map(|&(request, counted, _)| (request, counted))
            .collect();
        assert_eq!(
            counted,
            [(CapRequest::Off, 0), (CapRequest::Auto, 0)],
            "{allocations:?}"
        );
        let (_, control) = counting::allocations(|| transitions::line(&up, 0));
        assert!(control > 0);
    }

    #[test]
    fn refresh_round_trips_through_its_packed_word() {
        for item in [
            Refresh::hz(60),
            Refresh {
                num: 60_000,
                den: 1001,
            },
            Refresh {
                num: 120_000,
                den: 1001,
            },
        ] {
            assert_eq!(unpack_refresh(pack_refresh(Some(item))), Some(item));
        }
        assert_eq!(unpack_refresh(pack_refresh(None)), None);
        assert_eq!(
            unpack_refresh(pack_refresh(Some(Refresh { num: 0, den: 1 }))),
            None
        );
    }
}
