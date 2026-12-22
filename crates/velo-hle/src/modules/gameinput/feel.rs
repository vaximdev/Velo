//! The PS5 build's haptic feel in the Xbox build 1.0.2.1 (`VELO_DS_PS5_FEEL`,
//! auto installs only with a PlayStation pad attached at startup): the haptics gain the PS5 mixes
//! `PadHaptics` at, the PS5's engine haptics settings per vehicle class, and
//! the PS5's pad-shake motor levels. Every site is compared with the bytes it
//! replaces first; the hooks act as on the PS5 only while a PlayStation pad
//! is open.

use super::playstation;
use std::mem;
use std::ops::Range;
use std::sync::atomic::{AtomicUsize, Ordering};

const GAIN_NAME: usize = 0x5ad_0dd4;
const XBOX_GAIN: [u8; 5] = [0xba, 0x1b, 0x18, 0x13, 0xf6];
const PS5_GAIN: [u8; 5] = [0xba, 0x79, 0xf1, 0x2a, 0xe4];

const LOOKUP: usize = 0x83_ca10;
const LOOKUP_ENTRY: [u8; 7] = [0xff, 0xc9, 0x83, 0xf9, 0x04, 0x77, 0x1b];
const FIND: usize = 0x83_ca40;
const CLASSES: u32 = 0x17;
const XBOX_KEYS: [u32; 5] = [
    0x4e02_24c1,
    0xe585_9c7d,
    0x27f0_c939,
    0x4e02_24c1,
    0xfcd1_a8e2,
];
const PS5_KEYS: [u32; 5] = [0xb021_20b1, 0x95e6_2057, 0x9fee_c5bd, 0, 0x8097_c4c8];

const SHAKE: usize = 0x112_d920;
const SHAKE_ENTRY: [u8; 12] = [
    0x48, 0x83, 0xec, 0x38, 0xc5, 0xf2, 0x59, 0x05, 0x64, 0xa8, 0x71, 0x05,
];
const TRACKS: usize = 0x223_4860;
const TRACKS_ENTRY: [u8; 12] = [
    0x48, 0x83, 0xec, 0x38, 0xc5, 0xf2, 0x59, 0x05, 0x24, 0x39, 0x61, 0x04,
];
const SUBMIT: usize = 0x112_d9d0;
const SHAKE_MANAGER: usize = 0xab7_78d0;

static BASE: AtomicUsize = AtomicUsize::new(0);
static STOCK_SHAKE: AtomicUsize = AtomicUsize::new(0);
static STOCK_TRACKS: AtomicUsize = AtomicUsize::new(0);

pub(crate) fn ps5_feel_choice(contents: &str) -> &'static str {
    match contents.trim().to_ascii_lowercase().as_str() {
        "1" | "on" | "true" => "on",
        "0" | "off" | "false" | "no" => "off",
        _ => "auto",
    }
}

pub(super) fn wanted(contents: Option<&str>, playstation_present: impl FnOnce() -> bool) -> bool {
    match contents.map(ps5_feel_choice) {
        Some("on") => true,
        Some("off") => false,
        _ => playstation_present(),
    }
}

fn vehicle_class(class: u32) -> Option<usize> {
    class
        .checked_sub(1)
        .filter(|&item| item <= 4 && CLASSES & (1 << item) != 0)
        .map(|item| item as usize)
}

fn engine_keys(index: usize, playstation: bool) -> impl Iterator<Item = u32> {
    let ps5 = playstation
        .then_some(PS5_KEYS[index])
        .filter(|&lookup_key| lookup_key != 0);
    ps5.into_iter().chain([XBOX_KEYS[index]])
}

fn ps5_shake(amount: f32) -> (i32, i32) {
    let level = if amount.is_nan() || amount <= 0.0 {
        0
    } else {
        amount.min(1.0).mul_add(254.0, 1.0) as i32
    };
    (level, level)
}

fn entry_jump(location: usize, entry_length: usize, destination: usize) -> Option<Vec<u8>> {
    let relative = i32::try_from(destination as i64 - (location + 5) as i64).ok()?;
    let mut code = vec![0xcc; entry_length.max(5)];
    code[0] = 0xe9;
    code[1..5].copy_from_slice(&relative.to_le_bytes());
    Some(code)
}

fn playstation_open() -> bool {
    playstation::connected()
}

extern "system" fn engine_lookup(class: u32) -> usize {
    let Some(index) = vehicle_class(class) else {
        return 0;
    };
    let base = BASE.load(Ordering::Acquire);
    let find: extern "system" fn(u32) -> usize = unsafe { mem::transmute(base + FIND) };
    let mut latest = 0;
    for lookup_key in engine_keys(index, playstation_open()) {
        latest = find(lookup_key);
        if latest != 0 {
            break;
        }
    }
    latest
}

fn submit(duration: i32, (heavy, light): (i32, i32), delay: i32) -> usize {
    let base = BASE.load(Ordering::Acquire);
    let submit: extern "system" fn(usize, i32, i32, i32, i32, i32) -> usize =
        unsafe { mem::transmute(base + SUBMIT) };
    submit(
        base + SHAKE_MANAGER,
        duration,
        heavy,
        duration,
        light,
        delay,
    )
}

extern "system" fn shake(duration: i32, intensity: f32, delay: i32) -> usize {
    if playstation_open() {
        return submit(duration, ps5_shake(intensity), delay);
    }
    // SAFETY: published before SHAKE is redirected, with the title's calling convention.
    let stock: extern "system" fn(i32, f32, i32) -> usize =
        unsafe { mem::transmute(STOCK_SHAKE.load(Ordering::Acquire)) };
    stock(duration, intensity, delay)
}

extern "system" fn tracks(duration: i32, intensity: f32) -> usize {
    if playstation_open() {
        return 0;
    }
    // SAFETY: published before TRACKS is redirected, with the title's calling convention.
    let stock: extern "system" fn(i32, f32) -> usize =
        unsafe { mem::transmute(STOCK_TRACKS.load(Ordering::Acquire)) };
    stock(duration, intensity)
}

// Both checked stock prologues end with vmulss xmm0,xmm1,[rip+disp32].
// Keep the same scalar address when executing those bytes in a trampoline.
fn relocate_shake_entry(
    record: &[u8; 12],
    location: usize,
    trampoline: usize,
    picture: Range<usize>,
) -> Option<[u8; 12]> {
    let disp = i32::from_le_bytes(record[8..].try_into().unwrap());
    let target = location
        .checked_add(record.len())?
        .checked_add_signed(disp as isize)?;
    if target < picture.start || target.checked_add(4)? > picture.end {
        return None;
    }
    let relative =
        i32::try_from(target as i64 - trampoline.checked_add(record.len())? as i64).ok()?;
    let mut relocated = *record;
    relocated[8..].copy_from_slice(&relative.to_le_bytes());
    Some(relocated)
}

#[cfg(windows)]
unsafe fn stock_trampoline(
    record: &[u8; 12],
    location: usize,
    trampoline: usize,
    picture: Range<usize>,
) -> bool {
    use windows_sys::Win32::System::Diagnostics::Debug::FlushInstructionCache;
    use windows_sys::Win32::System::Threading::GetCurrentProcess;

    let Some(relocated) = relocate_shake_entry(record, location, trampoline, picture) else {
        return false;
    };
    let jump = super::haptics::absolute_jump(location + record.len());
    // SAFETY: the caller reserved disjoint 32-byte slots in a new executable page.
    unsafe {
        let output = trampoline as *mut u8;
        std::ptr::copy_nonoverlapping(relocated.as_ptr(), output, relocated.len());
        std::ptr::copy_nonoverlapping(jump.as_ptr(), output.add(relocated.len()), jump.len());
        FlushInstructionCache(
            GetCurrentProcess(),
            output.cast(),
            relocated.len() + jump.len(),
        ) != 0
    }
}

/// Which PS5 feel sites went in.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Placed {
    pub(super) gain: bool,
    pub(super) engine: bool,
    pub(super) shake: bool,
}

/// Places the PS5 feel in the title image of `size` bytes at `base`.
///
/// # Safety
/// The image is mapped and none of its code runs yet.
#[cfg(windows)]
pub(super) unsafe fn install(base: usize, size: usize) -> Placed {
    let raw_bytes = |location: usize, length: usize| {
        (location + length <= size)
            .then(|| unsafe { std::slice::from_raw_parts((base + location) as *const u8, length) })
    };
    BASE.store(base, Ordering::Release);
    let mut positioned = Placed::default();
    if raw_bytes(GAIN_NAME, XBOX_GAIN.len()) == Some(&XBOX_GAIN[..]) {
        positioned.gain = unsafe { super::haptics::write_image(base + GAIN_NAME, &PS5_GAIN) };
    }
    let hooks: [(usize, &[u8], usize); 3] = [
        (
            LOOKUP,
            &LOOKUP_ENTRY,
            engine_lookup as extern "system" fn(u32) -> usize as usize,
        ),
        (
            SHAKE,
            &SHAKE_ENTRY,
            shake as extern "system" fn(i32, f32, i32) -> usize as usize,
        ),
        (
            TRACKS,
            &TRACKS_ENTRY,
            tracks as extern "system" fn(i32, f32) -> usize as usize,
        ),
    ];
    let matches = |(location, record, _): &(usize, &[u8], usize)| {
        raw_bytes(*location, record.len()) == Some(*record)
    };
    let engine_ok = matches(&hooks[0]);
    let shake_ok = matches(&hooks[1]) && matches(&hooks[2]);
    if !engine_ok && !shake_ok {
        return positioned;
    }
    let page = unsafe { super::haptics::alloc_near(base) } as usize;
    if page == 0 {
        return positioned;
    }
    let place = |slot: usize, (location, record, destination): (usize, &[u8], usize)| {
        let relay = page + slot * 16;
        let jump = super::haptics::absolute_jump(destination);
        unsafe { std::ptr::copy_nonoverlapping(jump.as_ptr(), relay as *mut u8, jump.len()) };
        entry_jump(base + location, record.len(), relay)
            .is_some_and(|code| unsafe { super::haptics::write_image(base + location, &code) })
    };
    if engine_ok {
        positioned.engine = place(0, hooks[0]);
    }
    // Reserve distinct slots after the three 16-byte jump relays.
    let stock_shake = page + 64;
    let stock_tracks = page + 96;
    let picture = base..base + size;
    // SAFETY: both sites matched their full stock prologues and the two slots are in our page.
    if shake_ok
        && unsafe { stock_trampoline(&SHAKE_ENTRY, base + SHAKE, stock_shake, picture.clone()) }
        && unsafe { stock_trampoline(&TRACKS_ENTRY, base + TRACKS, stock_tracks, picture) }
    {
        STOCK_SHAKE.store(stock_shake, Ordering::Release);
        STOCK_TRACKS.store(stock_tracks, Ordering::Release);
        if place(1, hooks[1]) {
            positioned.shake = place(2, hooks[2]);
            if !positioned.shake {
                // SAFETY: restore the validated stock prologue while all title code is stopped.
                unsafe { super::haptics::write_image(base + SHAKE, &SHAKE_ENTRY) };
            }
        }
    }
    positioned
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn playstation_shake_clamps_and_zero_stops_both_motors() {
        assert_eq!(ps5_shake(0.02), (6, 6));
        assert_eq!(ps5_shake(0.5), (128, 128));
        assert_eq!(ps5_shake(2.0), (255, 255));
        assert_eq!(ps5_shake(0.0), (0, 0));
        assert_eq!(ps5_shake(-1.0), (0, 0));
        assert_eq!(ps5_shake(f32::NAN), (0, 0));
    }

    #[test]
    fn stock_shake_trampolines_preserve_both_rip_relative_scalars() {
        let base = 0x8000_0000;
        let trampoline = base - 0x10000;
        for (site, record) in [(SHAKE, SHAKE_ENTRY), (TRACKS, TRACKS_ENTRY)] {
            let location = base + site;
            let copied =
                relocate_shake_entry(&record, location, trampoline, base..base + 0xb00_0000)
                    .unwrap();
            assert_eq!(copied[..8], record[..8]);
            let address = |raw_bytes: [u8; 12], pc: usize| {
                pc + raw_bytes.len()
                    + i32::from_le_bytes(raw_bytes[8..].try_into().unwrap()) as usize
            };
            assert_eq!(address(copied, trampoline), address(record, location));
            assert!(
                relocate_shake_entry(&record, location, trampoline, base..location + record.len())
                    .is_none()
            );
        }
    }

    #[test]
    fn engine_keys_prefer_the_ps5_settings_only_with_a_playstation_pad() {
        assert_eq!(vehicle_class(0), None);
        assert_eq!(vehicle_class(4), None);
        assert_eq!(vehicle_class(6), None);
        assert_eq!(vehicle_class(1), Some(0));
        assert_eq!(vehicle_class(5), Some(4));
        assert_eq!(
            engine_keys(0, true).collect::<Vec<_>>(),
            [0xb021_20b1, 0x4e02_24c1]
        );
        assert_eq!(engine_keys(0, false).collect::<Vec<_>>(), [0x4e02_24c1]);
        assert_eq!(engine_keys(3, true).collect::<Vec<_>>(), [0x4e02_24c1]);
    }

    #[test]
    fn an_entry_jump_covers_exactly_the_compared_bytes() {
        let code = entry_jump(0x1000, 7, 0x2000).unwrap();
        assert_eq!(code.len(), 7);
        assert_eq!(code[0], 0xe9);
        assert_eq!(
            i32::from_le_bytes(code[1..5].try_into().unwrap()),
            0x2000 - 0x1005
        );
        assert_eq!(&code[5..], &[0xcc, 0xcc]);
        assert!(entry_jump(0x1000, 12, 0x1000 + (1usize << 33)).is_none());
    }

    #[test]
    fn auto_requires_a_playstation_pad_and_explicit_modes_skip_the_probe() {
        for raw_value in [None, Some("auto"), Some(" AUTO ")] {
            assert!(wanted(raw_value, || true));
            assert!(!wanted(raw_value, || false));
        }
        for raw_value in ["1", " on ", "TRUE"] {
            assert!(wanted(Some(raw_value), || panic!(
                "force-on needs no startup HID probe"
            )));
        }
        for raw_value in ["0", " off ", "FALSE", "no"] {
            assert!(!wanted(Some(raw_value), || panic!(
                "off needs no startup HID probe"
            )));
        }
    }

    #[cfg(windows)]
    fn image_holding_the_lookup() -> Vec<u8> {
        vec![0x90u8; LOOKUP + 0x100]
    }

    #[cfg(windows)]
    #[test]
    fn install_places_nothing_in_an_image_with_other_code() {
        let mut picture = image_holding_the_lookup();
        let positioned = unsafe { install(picture.as_mut_ptr() as usize, picture.len()) };
        assert_eq!(positioned, Placed::default());
        assert!(picture.iter().all(|&this_image| this_image == 0x90));
    }

    #[cfg(windows)]
    #[test]
    fn install_hooks_the_engine_lookup_it_recognizes() {
        let mut picture = image_holding_the_lookup();
        picture[LOOKUP..LOOKUP + LOOKUP_ENTRY.len()].copy_from_slice(&LOOKUP_ENTRY);
        let base = picture.as_mut_ptr() as usize;
        let positioned = unsafe { install(base, picture.len()) };
        assert_eq!(
            positioned,
            Placed {
                engine: true,
                ..Placed::default()
            }
        );
        assert_eq!(picture[LOOKUP], 0xe9);
        assert_eq!(
            &picture[LOOKUP + 5..LOOKUP + LOOKUP_ENTRY.len()],
            &[0xcc, 0xcc]
        );
        let relative = i32::from_le_bytes(picture[LOOKUP + 1..LOOKUP + 5].try_into().unwrap());
        let relay = (base + LOOKUP + 5).wrapping_add_signed(relative as isize);
        let jump = unsafe { std::slice::from_raw_parts(relay as *const u8, 14) };
        assert_eq!(&jump[..6], &[0xff, 0x25, 0, 0, 0, 0]);
        assert_eq!(
            usize::from_le_bytes(jump[6..].try_into().unwrap()),
            engine_lookup as extern "system" fn(u32) -> usize as usize
        );
        assert!(
            picture[..LOOKUP]
                .iter()
                .chain(&picture[LOOKUP + LOOKUP_ENTRY.len()..])
                .all(|&item| item == 0x90)
        );
    }
}
