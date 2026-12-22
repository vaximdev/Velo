use std::mem;
use std::slice;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};

use velo_loader::LoadedImage;

use crate::native_pause::offsets::{ENTER_PROLOGUE, ENTER_RVA, EVENT_SLOT, HASH_AT};

type Enter = unsafe extern "system" fn(*mut u8);

/// A receiver for the title's script events: `true` when it handled the event and the title's own
/// dispatcher must not see it.
pub type Receiver = fn(u32) -> bool;

const ROOM: usize = 4;

struct Receivers {
    places: [AtomicUsize; ROOM],
    count: AtomicUsize,
    registering: Mutex<()>,
}

impl Receivers {
    const fn new() -> Self {
        Self {
            places: [const { AtomicUsize::new(0) }; ROOM],
            count: AtomicUsize::new(0),
            registering: Mutex::new(()),
        }
    }

    fn register(&self, receiver: Receiver) -> Result<(), &'static str> {
        let _registering = self
            .registering
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let total = self.count.load(Ordering::Acquire);
        let place = self
            .places
            .get(total)
            .ok_or("no room for another script event receiver")?;
        place.store(receiver as usize, Ordering::Release);
        self.count.store(total + 1, Ordering::Release);
        Ok(())
    }

    fn handled(&self, digest: u32) -> bool {
        let total = self.count.load(Ordering::Acquire);
        self.places[..total].iter().any(|place| {
            // SAFETY: every place below `count` holds a `Receiver` stored by `register`.
            let receiver =
                unsafe { mem::transmute::<usize, Receiver>(place.load(Ordering::Acquire)) };
            receiver(digest)
        })
    }
}

static ORIGINAL: OnceLock<usize> = OnceLock::new();
static INSTALLING: Mutex<()> = Mutex::new(());
static RECEIVERS: Receivers = Receivers::new();

/// Adds a receiver, asked about every script event in registration order until one takes it;
/// refused once every receiver place is taken.
pub fn register(receiver: Receiver) -> Result<(), &'static str> {
    RECEIVERS.register(receiver)
}

/// Whether the shared hook is in the slot.
pub fn installed() -> bool {
    ORIGINAL.get().is_some()
}

fn hook_slot(
    initial: &OnceLock<usize>,
    record: usize,
    slot: usize,
    prologue: &[u8],
    write: impl FnOnce() -> bool,
) -> Result<(), &'static str> {
    if initial.get().is_some() {
        return Err("script event dispatcher already installed");
    }
    if slot != record {
        return Err("unexpected script event dispatch slot");
    }
    if prologue != ENTER_PROLOGUE {
        return Err("unexpected script event dispatcher");
    }
    if !write() {
        return Err("failed to install script event dispatcher");
    }
    initial.get_or_init(|| record);
    Ok(())
}

/// Puts the shared hook in the slot, once, after checking the slot's value and the entry's
/// prologue; any mismatch leaves the title untouched.
///
/// # Safety
///
/// The image must be the mapped, relocated Series 1.0.2.1 build and no title thread may use the
/// dispatch slot until this returns.
pub unsafe fn install(picture: &LoadedImage) -> Result<(), &'static str> {
    let _installing = INSTALLING.lock().unwrap_or_else(|error| error.into_inner());
    let record = picture
        .code_address(ENTER_RVA)
        .map_err(|_| "invalid script event entry")?;
    // SAFETY: the title is not running and the slot address is image-checked.
    let slot =
        unsafe { picture.read_pointer(EVENT_SLOT) }.map_err(|_| "invalid script event slot")?;
    // SAFETY: `code_address` validated the entry inside the image's code.
    let prologue = unsafe { slice::from_raw_parts(record as *const u8, ENTER_PROLOGUE.len()) };
    hook_slot(&ORIGINAL, record, slot, prologue, || {
        // SAFETY: the slot and its function are checked and the title is not running.
        unsafe { picture.write_pointer(EVENT_SLOT, entered as *const () as usize) }.is_ok()
    })
}

unsafe extern "system" fn entered(current_state: *mut u8) {
    // SAFETY: slot 8 is called with the title's live script event state.
    let digest = unsafe { current_state.add(HASH_AT).cast::<u32>().read_unaligned() };
    if RECEIVERS.handled(digest) {
        return;
    }
    let Some(&initial) = ORIGINAL.get() else {
        return;
    };
    // SAFETY: the function the slot held, called as the title would have.
    unsafe { mem::transmute::<usize, Enter>(initial)(current_state) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU32;

    const EVENT: u32 = 0x0bad_f00d;
    const OTHER: u32 = 0x1234_5678;

    fn takes_event(digest: u32) -> bool {
        digest == EVENT
    }

    #[test]
    fn a_receiver_takes_only_its_own_event() {
        let receivers = Receivers::new();
        receivers
            .register(takes_event)
            .expect("room for a receiver");
        assert!(receivers.handled(EVENT));
        assert!(!receivers.handled(OTHER));
    }

    #[test]
    fn registration_stops_when_every_place_is_taken() {
        let receivers = Receivers::new();
        for _ in 0..ROOM {
            receivers.register(takes_event).expect("room");
        }
        assert_eq!(
            receivers.register(takes_event),
            Err("no room for another script event receiver")
        );
        assert!(receivers.handled(EVENT));
    }

    #[test]
    fn an_unhandled_event_reaches_every_receiver_in_order() {
        static ASKED: AtomicU32 = AtomicU32::new(0);
        fn first(_: u32) -> bool {
            ASKED.fetch_add(1, Ordering::AcqRel);
            false
        }
        fn second(digest: u32) -> bool {
            ASKED.fetch_add(10, Ordering::AcqRel);
            digest == 7
        }
        fn never(_: u32) -> bool {
            panic!("asked after the event was taken")
        }
        let receivers = Receivers::new();
        for receiver in [first, second, never] {
            receivers.register(receiver).expect("room");
        }
        assert!(receivers.handled(7));
        assert_eq!(ASKED.load(Ordering::Acquire), 11);
        let declining = Receivers::new();
        declining.register(first).expect("room");
        declining.register(second).expect("room");
        assert!(!declining.handled(OTHER));
        assert_eq!(ASKED.load(Ordering::Acquire), 22);
    }

    #[test]
    fn the_hook_goes_in_once_and_refuses_a_second_installer() {
        let initial = OnceLock::new();
        assert_eq!(
            hook_slot(&initial, 0x1000, 0x1000, &ENTER_PROLOGUE, || true),
            Ok(())
        );
        assert_eq!(initial.get(), Some(&0x1000));
        assert_eq!(
            hook_slot(&initial, 0x1000, 0x1000, &ENTER_PROLOGUE, || panic!(
                "wrote twice"
            )),
            Err("script event dispatcher already installed")
        );
    }

    #[test]
    fn a_mismatch_or_failed_write_leaves_nothing_installed() {
        let initial = OnceLock::new();
        assert_eq!(
            hook_slot(&initial, 0x1000, 0x2000, &ENTER_PROLOGUE, || panic!(
                "wrote"
            )),
            Err("unexpected script event dispatch slot")
        );
        let mut wrong = ENTER_PROLOGUE;
        wrong[3] ^= 1;
        assert_eq!(
            hook_slot(&initial, 0x1000, 0x1000, &wrong, || panic!("wrote")),
            Err("unexpected script event dispatcher")
        );
        assert_eq!(
            hook_slot(&initial, 0x1000, 0x1000, &ENTER_PROLOGUE, || false),
            Err("failed to install script event dispatcher")
        );
        assert!(initial.get().is_none());
        assert_eq!(
            hook_slot(&initial, 0x1000, 0x1000, &ENTER_PROLOGUE, || true),
            Ok(())
        );
    }
}
