//! Which title call sites reach which method slot of the device, command
//! lists, queues and heaps (`VELO_SLOT_CENSUS=1`, off by default).

use std::env;
use std::fs;
use std::path::PathBuf;
use std::ptr;
use std::sync::atomic::{
    AtomicU64, AtomicUsize,
    Ordering::{AcqRel, Acquire, Relaxed},
};
use std::sync::{Mutex, OnceLock};
use std::thread;
use std::thread::Builder;
use std::time::Duration;

use crate::object::{DESCRIPTOR_HEAP, DEVICE, HEAP, KINDS, LIST, QUEUE, This};

const OCCUPIED: u64 = 1 << 63;
const RVA_BITS: u64 = (1 << 40) - 1;
/// Set in a caller offset that lies outside the title image (its low 39
/// address bits follow).
pub const NOT_TITLE: u64 = 1 << 39;
const PROBES: usize = 32;
const KEYS: usize = 1 << 14;
const PERIOD: Duration = Duration::from_secs(15);
const THUNK: usize = 128;

pub(crate) struct Census<const N: usize> {
    keys: [AtomicU64; N],
    calls: [AtomicU64; N],
    saturated: AtomicU64,
}

impl<const N: usize> Census<N> {
    pub(crate) const fn new() -> Self {
        Self {
            keys: [const { AtomicU64::new(0) }; N],
            calls: [const { AtomicU64::new(0) }; N],
            saturated: AtomicU64::new(0),
        }
    }

    pub(crate) fn note(&self, lookup_key: u64) {
        let stored = lookup_key | OCCUPIED;
        let mut i = (mix(lookup_key) as usize) & (N - 1);
        for _ in 0..PROBES.min(N) {
            let current_time = self.keys[i].load(Acquire);
            let mine = current_time == stored
                || (current_time == 0
                    && match self.keys[i].compare_exchange(0, stored, AcqRel, Acquire) {
                        Ok(_) => true,
                        Err(error) => error == stored,
                    });
            if mine {
                self.calls[i].fetch_add(1, Relaxed);
                return;
            }
            i = (i + 1) & (N - 1);
        }
        self.saturated.fetch_add(1, Relaxed);
    }

    pub(crate) fn entries(&self) -> Vec<(u64, u64)> {
        let mut output: Vec<(u64, u64)> = self
            .keys
            .iter()
            .zip(&self.calls)
            .filter_map(|(lookup_key, call)| {
                let load_result = lookup_key.load(Acquire);
                (load_result != 0).then(|| (load_result & !OCCUPIED, call.load(Relaxed)))
            })
            .collect();
        output.sort_by(|first, second| second.1.cmp(&first.1).then(first.0.cmp(&second.0)));
        output
    }

    pub(crate) fn saturated(&self) -> u64 {
        self.saturated.load(Relaxed)
    }

    pub(crate) fn json(&self) -> String {
        let entries = self.entries();
        let table_rows: Vec<String> = entries
            .iter()
            .map(|&(lookup_key, calls)| {
                let (iface, slot, image_offset) = parts(lookup_key);
                let name = KINDS.get(iface).copied().unwrap_or("unknown");
                let in_title = image_offset & NOT_TITLE == 0;
                format!(
                    "{{\"iface\":\"{name}\",\"slot\":{slot},\"slot_offset\":\"{:#x}\",\"caller_rva\":\"{:#x}\",\"in_title\":{in_title},\"calls\":{calls}}}",
                    slot * 8,
                    image_offset & !NOT_TITLE,
                )
            })
            .collect();
        format!(
            "{{\"saturated\":{},\"distinct\":{},\"entries\":[\n{}\n]}}\n",
            self.saturated(),
            entries.len(),
            table_rows.join(",\n")
        )
    }
}

fn mix(mut x: u64) -> u64 {
    x ^= x >> 33;
    x = x.wrapping_mul(0xff51_afd7_ed55_8ccd);
    x ^= x >> 33;
    x
}

/// The census key of a call of `slot` of an `iface` object from `caller`.
pub fn key(iface: usize, slot: usize, caller: usize) -> u64 {
    ((iface as u64 & 0x7f) << 56) | ((slot as u64 & 0xffff) << 40) | title_offset(caller)
}

/// `addr` as an offset in the title image, or [`NOT_TITLE`] with its low
/// address bits when it lies outside.
pub fn title_offset(address: usize) -> u64 {
    let base = TITLE_BASE.load(Relaxed);
    let size = TITLE_SIZE.load(Relaxed);
    match address.checked_sub(base) {
        Some(off) if base != 0 && off < size => off as u64 & RVA_BITS & !NOT_TITLE,
        _ => NOT_TITLE | (address as u64 & (NOT_TITLE - 1)),
    }
}

/// `(iface, slot, caller offset)` of a census key.
pub fn parts(lookup_key: u64) -> (usize, usize, u64) {
    (
        ((lookup_key >> 56) & 0x7f) as usize,
        ((lookup_key >> 40) & 0xffff) as usize,
        lookup_key & RVA_BITS,
    )
}

static CENSUS: Census<KEYS> = Census::new();
static TITLE_BASE: AtomicUsize = AtomicUsize::new(0);
static TITLE_SIZE: AtomicUsize = AtomicUsize::new(0);
static ON: OnceLock<bool> = OnceLock::new();
static DUMPER: OnceLock<()> = OnceLock::new();
static TABLES: Mutex<Vec<(usize, usize)>> = Mutex::new(Vec::new());

/// Whether `VELO_SLOT_CENSUS` asked for the census (read once).
pub fn enabled() -> bool {
    *ON.get_or_init(|| {
        env::var("VELO_SLOT_CENSUS").is_ok_and(|v| matches!(v.trim(), "1" | "on" | "true" | "yes"))
    })
}

/// Where the title image lies, so callers are told as offsets in it.
pub fn set_title(base: usize, size: usize) {
    TITLE_BASE.store(base, Relaxed);
    TITLE_SIZE.store(size, Relaxed);
}

extern "system" fn noted(slot_key: u64, caller: usize) {
    let (iface, slot, _) = parts(slot_key);
    CENSUS.note(key(iface, slot, caller));
}

fn table_len(category: usize) -> Option<usize> {
    match category {
        DEVICE | LIST => Some(160),
        QUEUE => Some(38),
        DESCRIPTOR_HEAP | HEAP => Some(24),
        _ => None,
    }
}

pub(crate) fn thunk_code(slot_key: u64, note: usize, target: usize) -> [u8; THUNK] {
    let mut code = Vec::with_capacity(THUNK);
    code.extend_from_slice(&[0x51, 0x52, 0x41, 0x50, 0x41, 0x51]);
    code.extend_from_slice(&[0x48, 0x83, 0xec, 0x68]);
    for (register, location) in [(0x44u8, 0x20u8), (0x4c, 0x30), (0x54, 0x40), (0x5c, 0x50)] {
        code.extend_from_slice(&[0xf3, 0x0f, 0x7f, register, 0x24, location]);
    }
    code.extend_from_slice(&[0x48, 0x8b, 0x94, 0x24, 0x88, 0x00, 0x00, 0x00]);
    code.extend_from_slice(&[0x48, 0xb9]);
    code.extend_from_slice(&slot_key.to_le_bytes());
    code.extend_from_slice(&[0x48, 0xb8]);
    code.extend_from_slice(&(note as u64).to_le_bytes());
    code.extend_from_slice(&[0xff, 0xd0]);
    for (register, location) in [(0x44u8, 0x20u8), (0x4c, 0x30), (0x54, 0x40), (0x5c, 0x50)] {
        code.extend_from_slice(&[0xf3, 0x0f, 0x6f, register, 0x24, location]);
    }
    code.extend_from_slice(&[0x48, 0x83, 0xc4, 0x68]);
    code.extend_from_slice(&[0x41, 0x59, 0x41, 0x58, 0x5a, 0x59]);
    code.extend_from_slice(&[0x48, 0xb8]);
    code.extend_from_slice(&(target as u64).to_le_bytes());
    code.extend_from_slice(&[0xff, 0xe0]);
    let mut output = [0xccu8; THUNK];
    output[..code.len()].copy_from_slice(&code);
    output
}

pub(crate) fn thunk_table(
    iface: usize,
    initial: *const *const (),
    length: usize,
) -> Option<*const *const ()> {
    use windows_sys::Win32::System::Diagnostics::Debug::FlushInstructionCache;
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEM_RESERVE, PAGE_EXECUTE_READ, PAGE_EXECUTE_READWRITE, VirtualAlloc,
        VirtualProtect,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let raw_bytes = length * THUNK;
    let code = unsafe {
        VirtualAlloc(
            ptr::null(),
            raw_bytes,
            MEM_RESERVE | MEM_COMMIT,
            PAGE_EXECUTE_READWRITE,
        )
    } as *mut u8;
    if code.is_null() {
        return None;
    }
    let mut table: Vec<*const ()> = Vec::with_capacity(length);
    for slot in 0..length {
        let target = unsafe { *initial.add(slot) };
        if target.is_null() {
            table.push(target);
            continue;
        }
        let location = unsafe { code.add(slot * THUNK) };
        let thunk = thunk_code(
            key(iface, slot, 0) & !RVA_BITS,
            noted as *const () as usize,
            target as usize,
        );
        unsafe { ptr::copy_nonoverlapping(thunk.as_ptr(), location, THUNK) };
        table.push(location as *const ());
    }
    unsafe {
        let mut previous = 0u32;
        VirtualProtect(
            code as *const _,
            raw_bytes,
            PAGE_EXECUTE_READ,
            &mut previous,
        );
        FlushInstructionCache(GetCurrentProcess(), code as *const _, raw_bytes);
    }
    Some(Box::leak(table.into_boxed_slice()).as_ptr())
}

pub(crate) fn adopt(kind: usize, object: This) {
    let Some(len) = table_len(kind) else { return };
    DUMPER.get_or_init(|| {
        let _ = Builder::new().name("slot census".into()).spawn(|| {
            loop {
                thread::sleep(PERIOD);
                dump();
            }
        });
    });
    let object = unsafe { &*object };
    let initial = object.table() as usize;
    let mut tables = TABLES.lock().unwrap_or_else(|error| error.into_inner());
    if tables.iter().any(|&(_, census)| census == initial) {
        return;
    }
    let census = match tables.iter().find(|&&(orig, _)| orig == initial) {
        Some(&(_, census)) => census,
        None => {
            let Some(census) = thunk_table(kind, initial as *const *const (), len) else {
                return;
            };
            tables.push((initial, census as usize));
            tracing::info!(
                object = KINDS[kind],
                slots = len,
                "slot census: method calls counted"
            );
            census as usize
        }
    };
    object.swap_table(census as *const *const ());
}

fn out_path() -> PathBuf {
    if let Some(p) = env::var_os("VELO_SLOT_CENSUS_OUT").filter(|item| !item.is_empty()) {
        return PathBuf::from(p);
    }
    env::var_os("VELO_DATA_DIR")
        .filter(|item| !item.is_empty())
        .map(PathBuf::from)
        .unwrap_or_default()
        .join("slot_census.json")
}

fn dump() {
    let path = out_path();
    let scratch = path.with_extension("json.tmp");
    if fs::write(&scratch, CENSUS.json())
        .and_then(|()| fs::rename(&scratch, &path))
        .is_err()
    {
        tracing::warn!(path = %path.display(), "slot census: could not write");
    }
}

/// Writes `slot_census.json` now, when the census ran.
pub fn finish() {
    if enabled() && DUMPER.get().is_some() {
        dump();
        tracing::info!(
            distinct = CENSUS.entries().len(),
            saturated = CENSUS.saturated(),
            "slot census: written"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_same_call_site_is_counted_once_with_its_calls() {
        let census = Census::<64>::new();
        let first = (5u64 << 56) | (12 << 40) | 0x248_21dd;
        let second = (5u64 << 56) | (13 << 40) | 0x248_21dd;
        census.note(first);
        census.note(first);
        census.note(second);
        census.note(first);
        assert_eq!(census.entries(), vec![(first, 3), (second, 1)]);
        assert_eq!(census.saturated(), 0);
    }

    #[test]
    fn a_full_table_counts_what_it_cannot_hold() {
        let census = Census::<8>::new();
        for slot in 0..8u64 {
            census.note(slot << 40);
        }
        census.note(3 << 40);
        census.note(99 << 40);
        census.note(100 << 40);
        assert_eq!(census.entries().len(), 8);
        assert_eq!(census.entries()[0], (3 << 40, 2));
        assert_eq!(census.saturated(), 2);
    }

    #[test]
    fn the_json_names_interface_slot_caller_and_calls() {
        let census = Census::<16>::new();
        let title = ((LIST as u64) << 56) | (12 << 40) | 0x248_21dd;
        let host = ((QUEUE as u64) << 56) | (14 << 40) | NOT_TITLE | 0x1234;
        census.note(title);
        census.note(title);
        census.note(host);
        let json = census.json();
        assert!(
            json.starts_with("{\"saturated\":0,\"distinct\":2,\"entries\":[\n"),
            "{json}"
        );
        assert!(json.contains(
            "{\"iface\":\"command list\",\"slot\":12,\"slot_offset\":\"0x60\",\"caller_rva\":\"0x24821dd\",\"in_title\":true,\"calls\":2}"
        ));
        assert!(json.contains(
            "{\"iface\":\"command queue\",\"slot\":14,\"slot_offset\":\"0x70\",\"caller_rva\":\"0x1234\",\"in_title\":false,\"calls\":1}"
        ));
        assert!(json.find("command list").unwrap() < json.find("command queue").unwrap());
    }

    #[test]
    fn keys_split_back_into_interface_slot_and_title_offset() {
        set_title(0x1_4000_0000, 0x1000_0000);
        let key_result = key(LIST, 159, 0x1_4248_21dd);
        assert_eq!(parts(key_result), (LIST, 159, 0x248_21dd));
        let outside = key(DEVICE, 0, 0x7ff6_0000_1000);
        assert_eq!(parts(outside).2 & NOT_TITLE, NOT_TITLE);
        assert_ne!(parts(outside).2 & !NOT_TITLE, 0);
    }

    extern "system" fn many(
        number: u64,
        amount: f64,
        this_number: u64,
        this_amount: f32,
        inner_number: u64,
        f: u64,
    ) -> u64 {
        number
            + (amount as u64) * 10
            + this_number * 100
            + (this_amount as u64) * 1000
            + inner_number * 10_000
            + f * 100_000
    }

    #[test]
    fn a_counted_method_gets_every_argument_and_its_caller_is_noted() {
        let initial = [many as *const (), std::ptr::null()];
        let table = thunk_table(crate::object::PIPELINE, initial.as_ptr(), 2).expect("thunk page");
        assert!(unsafe { *table.add(1) }.is_null());
        let thunk: extern "system" fn(u64, f64, u64, f32, u64, u64) -> u64 =
            unsafe { std::mem::transmute(*table) };
        assert_eq!(thunk(1, 2.0, 3, 4.0, 5, 6), 654_321);
        assert_eq!(thunk(1, 2.0, 3, 4.0, 5, 6), 654_321);
        let noted: Vec<_> = CENSUS
            .entries()
            .into_iter()
            .filter(|&(item, _)| parts(item).0 == crate::object::PIPELINE && parts(item).1 == 0)
            .collect();
        assert_eq!(noted.iter().map(|&(_, item)| item).sum::<u64>(), 2);
    }
}
