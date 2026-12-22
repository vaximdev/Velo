//! Device function-table tap for the `sga` live checks.
//!
//! A check that expects device calls taps the device's function table the first time it runs: the
//! tapped entries are swapped for spies that note each call for the innermost check listening for
//! its slot and then run the entry they replaced. Nothing but such a check reaches
//! `DeviceTap::install`, so off and native modes leave every device table as it is.

use std::cell::RefCell;
use std::mem;
use std::sync::{PoisonError, RwLock};

use super::sga_live::{SlotFn, indexed, write_entry};
use super::sga_record::{Memory, Named, ProcessMemory};

/// Offsets into the device's function table of the methods the tap hears.
pub mod device_slot {
    pub const CONSTANT_BUFFER_VIEW: usize = 0x88;
    pub const SHADER_RESOURCE_VIEW: usize = 0x90;
    pub const UNORDERED_ACCESS_VIEW: usize = 0x98;
    pub const RENDER_TARGET_VIEW: usize = 0xa0;
    pub const DEPTH_STENCIL_VIEW: usize = 0xa8;
    pub const COPY_DESCRIPTORS: usize = 0xc0;
    pub const SAMPLER: usize = 0x1e8;
    pub const PLACED_SHADER_RESOURCE_VIEW: usize = 0x230;
    pub const PLACED_UNORDERED_ACCESS_VIEW: usize = 0x238;
    pub const PLACED_RESOURCE: usize = 0x428;
}

pub(crate) const TAPPED: [usize; 10] = [
    device_slot::CONSTANT_BUFFER_VIEW,
    device_slot::SHADER_RESOURCE_VIEW,
    device_slot::UNORDERED_ACCESS_VIEW,
    device_slot::RENDER_TARGET_VIEW,
    device_slot::DEPTH_STENCIL_VIEW,
    device_slot::COPY_DESCRIPTORS,
    device_slot::SAMPLER,
    device_slot::PLACED_SHADER_RESOURCE_VIEW,
    device_slot::PLACED_UNORDERED_ACCESS_VIEW,
    device_slot::PLACED_RESOURCE,
];

/// One call made through a tapped device slot: the slot and the six arguments after the device.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DeviceCall {
    pub slot: usize,
    pub args: [u64; 6],
}

pub(crate) type Decode = fn(&DeviceCall, &dyn Memory) -> Named;

/// One tapped device table and the entries its spies forward to.
pub(crate) struct DeviceTap {
    table: usize,
    originals: [usize; TAPPED.len()],
    hears: bool,
}

static TAPS: RwLock<Vec<DeviceTap>> = RwLock::new(Vec::new());

impl DeviceTap {
    fn hearing(table: usize) -> Option<bool> {
        let taps = TAPS.read().unwrap_or_else(PoisonError::into_inner);
        taps.iter()
            .find(|tap| tap.table == table)
            .map(|tap| tap.hears)
    }

    fn original(table: usize, index: usize) -> usize {
        let taps = TAPS.read().unwrap_or_else(PoisonError::into_inner);
        taps.iter()
            .find(|tap| tap.table == table)
            .map_or(0, |tap| tap.originals[index])
    }

    /// Taps `table` unless it already is, and tells whether every tapped slot of it is heard.
    ///
    /// # Safety
    /// `table` must be a live device function table that outlives the process's device calls.
    pub(crate) unsafe fn install(table: usize) -> bool {
        if let Some(hears) = Self::hearing(table) {
            return hears;
        }
        let mut taps = TAPS.write().unwrap_or_else(PoisonError::into_inner);
        if let Some(tap) = taps.iter().find(|tap| tap.table == table) {
            return tap.hears;
        }
        let originals = TAPPED.map(|slot| unsafe { ((table + slot) as *const usize).read() });
        taps.push(Self {
            table,
            originals,
            hears: false,
        });
        let mut hears = true;
        for (slot, spy) in TAPPED.iter().zip(spies()) {
            hears &= unsafe { write_entry(table + slot, spy) };
        }
        if let Some(tap) = taps.last_mut() {
            tap.hears = hears;
        }
        hears
    }
}

struct Listening {
    slots: &'static [usize],
    decode: Decode,
    heard: Vec<Named>,
}

thread_local! {
    static LISTENING: RefCell<Vec<Listening>> = const { RefCell::new(Vec::new()) };
}

fn observe(call: DeviceCall) {
    let _ = LISTENING.try_with(|listening| {
        let Ok(mut listening) = listening.try_borrow_mut() else {
            return;
        };
        let Some(open) = listening
            .iter_mut()
            .rev()
            .find(|open| open.slots.contains(&call.slot))
        else {
            return;
        };
        let named = (open.decode)(&call, &unsafe { ProcessMemory::new() });
        open.heard.push(named);
    });
}

unsafe extern "win64" fn spy<const INDEX: usize>(
    current: *mut usize,
    number: u64,
    this_number: u64,
    inner_number: u64,
    d: u64,
    e: u64,
    f: u64,
) -> u64 {
    let initial = DeviceTap::original(unsafe { current.read() }, INDEX);
    observe(DeviceCall {
        slot: TAPPED[INDEX],
        args: [number, this_number, inner_number, d, e, f],
    });
    if initial == 0 {
        return 0;
    }
    unsafe {
        mem::transmute::<usize, SlotFn>(initial)(
            current,
            number,
            this_number,
            inner_number,
            d,
            e,
            f,
        )
    }
}

fn spies() -> [usize; TAPPED.len()] {
    indexed!(spy: 0 1 2 3 4 5 6 7 8 9)
}

/// Starts noting, decoded by `decode`, the calls this thread makes through `slots` until the matching `heard`.
pub(crate) fn listen(slots: &'static [usize], decode: Decode) {
    let _ = LISTENING.try_with(|listening| {
        listening.borrow_mut().push(Listening {
            slots,
            decode,
            heard: Vec::new(),
        })
    });
}

/// Ends the innermost `listen` and gives the calls it noted, in the order they were made.
pub(crate) fn heard() -> Option<Vec<Named>> {
    LISTENING
        .try_with(|listening| listening.borrow_mut().pop())
        .ok()
        .flatten()
        .map(|open| open.heard)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sga_record::scalars;
    use std::cell::RefCell;
    use std::mem;

    const SLOTS: usize = 160;

    thread_local! {
        static RAN: RefCell<Vec<(usize, [u64; 6])>> = const { RefCell::new(Vec::new()) };
    }

    unsafe extern "win64" fn own<const SLOT: usize>(
        _this: *mut usize,
        number: u64,
        this_number: u64,
        inner_number: u64,
        d: u64,
        e: u64,
        f: u64,
    ) -> u64 {
        RAN.with(|ran| {
            ran.borrow_mut()
                .push((SLOT, [number, this_number, inner_number, d, e, f]))
        });
        0x1000 + SLOT as u64
    }

    fn ran() -> Vec<(usize, [u64; 6])> {
        RAN.with(|ran| mem::take(&mut *ran.borrow_mut()))
    }

    fn device() -> usize {
        let mut table = [own::<0> as *const () as usize; SLOTS];
        table[device_slot::CONSTANT_BUFFER_VIEW / 8] = own::<0x88> as *const () as usize;
        table[device_slot::COPY_DESCRIPTORS / 8] = own::<0xc0> as *const () as usize;
        table[device_slot::PLACED_RESOURCE / 8] = own::<0x428> as *const () as usize;
        let table = Box::leak(Box::new(table)).as_mut_ptr() as usize;
        Box::leak(Box::new(table)) as *mut usize as usize
    }

    fn entries(device: usize) -> Vec<usize> {
        let table = unsafe { (device as *const usize).read() };
        (0..SLOTS)
            .map(|index| unsafe { ((table + 8 * index) as *const usize).read() })
            .collect()
    }

    fn call(device: usize, slot: usize, arguments: [u64; 6]) -> u64 {
        let [left, right, c, d, e, f] = arguments;
        unsafe {
            let table = (device as *const usize).read();
            let method = mem::transmute::<usize, SlotFn>(((table + slot) as *const usize).read());
            method(device as *mut usize, left, right, c, d, e, f)
        }
    }

    fn tap(device: usize) -> bool {
        unsafe { DeviceTap::install((device as *const usize).read()) }
    }

    fn raw(call: &DeviceCall, _mem: &dyn Memory) -> Named {
        (
            "Call",
            scalars([
                ("slot", call.slot as u64),
                ("first", call.args[0]),
                ("last", call.args[5]),
            ]),
        )
    }

    fn noted(slot: usize, first: u64, latest: u64) -> Named {
        (
            "Call",
            scalars([("slot", slot as u64), ("first", first), ("last", latest)]),
        )
    }

    #[test]
    fn a_tap_swaps_exactly_the_tapped_entries_and_a_second_install_changes_nothing() {
        let device = device();
        let untouched = entries(device);
        assert!(tap(device));
        let tapped = entries(device);
        let modified: Vec<usize> = (0..SLOTS)
            .filter(|index| tapped[*index] != untouched[*index])
            .map(|index| 8 * index)
            .collect();
        assert_eq!(modified, TAPPED);
        assert!(tap(device));
        assert_eq!(entries(device), tapped);
    }

    #[test]
    fn a_tapped_call_still_runs_the_device_entry_with_every_argument_and_returns_its_result() {
        let device = device();
        tap(device);
        let arguments = [1, 2, 3, 4, 5, 6];
        assert_eq!(
            call(device, device_slot::PLACED_RESOURCE, arguments),
            0x1428
        );
        assert_eq!(
            call(device, device_slot::CONSTANT_BUFFER_VIEW, arguments),
            0x1088
        );
        assert_eq!(ran(), [(0x428, arguments), (0x88, arguments)]);
        assert_eq!(heard(), None);
    }

    #[test]
    fn a_call_is_noted_only_while_its_slot_is_listened_for() {
        let device = device();
        tap(device);
        call(device, device_slot::COPY_DESCRIPTORS, [7, 0, 0, 0, 0, 8]);
        listen(&[device_slot::COPY_DESCRIPTORS], raw);
        call(
            device,
            device_slot::CONSTANT_BUFFER_VIEW,
            [1, 0, 0, 0, 0, 2],
        );
        call(device, device_slot::COPY_DESCRIPTORS, [3, 0, 0, 0, 0, 4]);
        call(device, device_slot::COPY_DESCRIPTORS, [5, 0, 0, 0, 0, 6]);
        assert_eq!(heard(), Some(vec![noted(0xc0, 3, 4), noted(0xc0, 5, 6)]));
        assert_eq!(ran().len(), 4);
    }

    #[test]
    fn the_innermost_listener_of_a_slot_notes_the_call_and_an_outer_one_keeps_its_own() {
        let device = device();
        tap(device);
        listen(
            &[
                device_slot::CONSTANT_BUFFER_VIEW,
                device_slot::COPY_DESCRIPTORS,
            ],
            raw,
        );
        call(device, device_slot::COPY_DESCRIPTORS, [1, 0, 0, 0, 0, 1]);
        listen(&[device_slot::COPY_DESCRIPTORS], raw);
        call(device, device_slot::COPY_DESCRIPTORS, [2, 0, 0, 0, 0, 2]);
        call(
            device,
            device_slot::CONSTANT_BUFFER_VIEW,
            [3, 0, 0, 0, 0, 3],
        );
        assert_eq!(heard(), Some(vec![noted(0xc0, 2, 2)]));
        assert_eq!(heard(), Some(vec![noted(0xc0, 1, 1), noted(0x88, 3, 3)]));
        assert_eq!(heard(), None);
    }

    #[test]
    fn a_device_that_was_never_tapped_is_not_heard() {
        let device = device();
        let untouched = entries(device);
        listen(&[device_slot::COPY_DESCRIPTORS], raw);
        call(device, device_slot::COPY_DESCRIPTORS, [1, 0, 0, 0, 0, 1]);
        assert_eq!(heard(), Some(Vec::new()));
        assert_eq!(entries(device), untouched);
        assert_eq!(ran().len(), 1);
    }
}
