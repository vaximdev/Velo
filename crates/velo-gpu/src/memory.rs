//! Title memory by address, for translated shaders that read and write
//! through raw 40-bit addresses (`velo_shader::emit::SLOT_MEMORY`: the
//! title's programs that walk the console's ray-tracing structures, the
//! only ones whose translations do; the structures lie in plain title
//! memory, in no buffer object, and nothing builds them).
//!
//! The copies are the ones every other access uses ([`crate::shadow`]: a
//! title buffer's copy, or the 4 MiB window of memory outside buffers), so
//! a root view and a raw address reach the same host bytes. This module
//! keeps what a shader needs to find them:
//!
//! - the **directory**: per 64 KiB page of title address space the number
//!   of the copy that holds the page (0: none) and the page's byte offset
//!   in it; one buffer for all lists, entries only ever go from empty to
//!   filled;
//! - per view heap a run of slots with a raw unordered access view of each
//!   numbered copy (slot 0 of the run: a null view, for pages without a
//!   copy);
//! - the **faults**: the page numbers shaders found empty, read back here
//!   once a frame, so the copies exist from the next frame on. A pointer a
//!   shader takes out of memory cannot be known before it runs; the
//!   addresses a dispatch is given as root views are made ready before it.
//!
//! **A page that is not there when a shader touches it is a lost access**:
//! the read gives 0, the store is dropped, and the fault note only helps
//! the next frame. So before a dispatch the host makes ready everything it
//! can see the dispatch name: the whole copy around each root view, around
//! each pair of root constants that is a title address and around each
//! root constant that is one in 256-byte units, and the 4 MiB after each
//! (a structure may cross a window's end).
//!
//! shortcut: a copy that is numbered is kept until nothing named it for
//! [`IDLE_FRAMES`] frames, and there are at most [`COPIES`] of them (4 MiB
//! windows mostly: 4 GiB at most). Every list of such a shader brings up
//! to date the numbered copies something named in the last [`IDLE_FRAMES`]
//! frames and, if it can store by address, declares them written (the
//! bytes are compared on the CPU afterwards, as for any unordered access
//! view): a dirty-page mask written by the shader would bound both.

use crate::bufobj;
use crate::frame;
use crate::hostmem::Pool;
use crate::pieces;
use crate::pieces::LARGE;
use crate::pieces::RawPin;
use crate::shadow;
use crate::texture;
use std::cell::Cell;
use std::collections::HashMap;
use std::collections::HashSet;
use std::env;
use std::ptr;
use std::sync::MutexGuard;
use std::sync::Once;
use std::sync::OnceLock;
use std::sync::atomic;
use std::sync::atomic::AtomicU32;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

use velo_shader::emit::{MEMORY_FAULTS, MEMORY_PAGES};
use windows::Win32::Graphics::Direct3D12::*;

use crate::askwhy::{Ask, Who};
use crate::descriptor::host::HostHeap;
use crate::host::{HostList, host};
use crate::shadow::Shadow;

/// Copies that can be numbered (the run of heap slots is one longer). A
/// listed frame of the opening cutscene names about 50 windows.
const COPIES: u32 = 1023;
type CopyNumber = u16;
const _: () = assert!(COPIES <= CopyNumber::MAX as u32);
/// A window of memory outside buffers (`shadow.rs`).
const CELL: u64 = 4 << 20;
/// A directory page.
const PAGE: u64 = 1 << 16;
/// A buffer of pieces (`crate::pieces`) is numbered in sections of this
/// size (a large one is one section): a raw view reaches 2^27 dwords at
/// most, and a directory offset is 32 bits.
const SECTION: u64 = LARGE;

struct Memory {
    /// Buffer, its mapping, its GPU address.
    directory: (ID3D12Resource, *mut u32, u64),
    /// CPU mirror of directory copy numbers only. Zero means no copy;
    /// page offsets live only in the GPU-facing directory.
    copy_numbers: Vec<CopyNumber>,
    faults: (ID3D12Resource, *mut u32, u64),
    /// Copy `n` is `copies[n - 1]`; None: a number given back
    /// ([`Memory::give_back`]), free for the next copy.
    copies: Vec<Option<Numbered>>,
    /// Numbered copies by their `Arc` (its address while numbered) and
    /// section ([`Numbered::section`]; `u64::MAX` for a whole copy).
    by_shadow: HashMap<(usize, u64), CopyNumber>,
    /// Zero-based copy indices given back, free.
    free: Vec<CopyNumber>,
    /// Numbers handed out so far: each hand-out's id (`Numbered::id`).
    handed: u64,
    /// Per host view heap (by address): the first slot of its run, the
    /// hand-out whose view each slot shows (0: the null view), and
    /// `handed` when the run was last brought up to date.
    heaps: HashMap<usize, HeapRun>,
    /// The frame the faults were last read in.
    frame: u64,
    /// The frame now, for `Numbered::used`.
    now: u64,
    /// Pages asked for this frame that are not the title's memory.
    refused: HashSet<u64>,
}

/// A numbered copy.
struct Numbered {
    shadow: Arc<Shadow>,
    /// A piece slot remains assigned to this backing while its pages are
    /// in the directory. `take_back` clears them before releasing the pin.
    _piece_pin: Option<RawPin>,
    /// Which hand-out of its number this is (unique over the run).
    id: u64,
    /// The last frame something named one of its pages (a root view, a
    /// constant, a fault).
    used: Cell<u64>,
    /// The directory pages that show it.
    pages: Vec<u32>,
    /// Of a buffer of pieces: the section numbered, as its offset in the
    /// copy and its bytes; the directory's offsets and the
    /// raw view are the section's.
    section: Option<(u64, u64)>,
}

impl Numbered {
    /// The title memory the number stands for: the copy's, or its section's.
    fn span(&self) -> (u64, u64) {
        let (begin, length) = self.shadow.span();
        self.section
            .map_or((begin, length), |(location, n)| (begin + location, n))
    }

    fn key(&self) -> (usize, u64) {
        (
            Arc::as_ptr(&self.shadow) as usize,
            self.section.map_or(u64::MAX, |this_section| this_section.0),
        )
    }
}

struct HeapRun {
    base: u32,
    shown: Vec<u64>,
    handed: u64,
}

/// A number is given back only if nothing named its copy for this many
/// frames: lists recorded since have run by then, and none of those after
/// reaches the copy through the directory (they find the page empty, note
/// a fault, and it gets a number again).
const IDLE_FRAMES: u64 = 8;

/// Per frame: numbers given back, pages left without a copy for want of a
/// number (diagnostics).
static GIVEN_BACK: AtomicU64 = AtomicU64::new(0);
static NO_NUMBER: AtomicU64 = AtomicU64::new(0);

/// Copies let go because only this table still held them
/// ([`Memory::orphans`]), since the start, and their bytes.
static ORPHANS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// Whether a numbered copy is let go: only this table holds it (`holders`,
/// the strong count of its `Arc`, is 1) and nothing named it for
/// [`IDLE_FRAMES`] frames. Every table that hands a copy out holds it (a
/// title buffer's entry, the windows', the pieces', the fed heap), and so
/// does every list that reads or writes it until its reset: held by none,
/// its title buffer was released or replaced, no ask finds it again and
/// nothing brings it up to date. Its pages are emptied as for any number
/// given back, so a shader that still reaches one notes a fault and the
/// page gets the copy that answers for the memory now.
fn orphaned(holders: usize, consumed: u64, current_time: u64) -> bool {
    holders == 1 && consumed + IDLE_FRAMES <= current_time
}

/// Whether [`Memory::orphans`] runs: `VELO_MEMORY_ORPHANS=1`, off unless
/// set. A shader that reaches such a copy's pages after it is let go reads
/// zeros for a frame where it read the copy's last contents, which no run
/// in the world has been checked for yet (#468).
fn orphans_let_go() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| env::var_os("VELO_MEMORY_ORPHANS").is_some_and(|value| value == "1"))
}

/// What [`Memory::orphans`] gave, let go when dropped: declared before the
/// table's guard, so with its lock let go, and once no submission running
/// now may still read them (`crate::host::retire`).
struct LetGo(Vec<Arc<Shadow>>);

impl Drop for LetGo {
    fn drop(&mut self) {
        crate::host::retire_release_many(
            self.0
                .drain(..)
                .map(|shadow| (shadow.span().1 as usize, shadow)),
        );
    }
}

/// For the memory line (`crate::shadow::memory_line`): the copies numbered
/// now and their bytes, of them those nothing named in the last
/// [`IDLE_FRAMES`] frames and their bytes, and [`ORPHANS`].
pub(crate) fn held() -> [u64; 6] {
    use std::sync::atomic::Ordering::Relaxed;
    let mut output = [0u64; 6];
    if let Some(m) = memory().as_ref() {
        let current_time = frame::current();
        for item in m.copies.iter().flatten() {
            let (_, length) = item.span();
            output[0] += 1;
            output[1] += length;
            if item.used.get() + IDLE_FRAMES <= current_time {
                output[2] += 1;
                output[3] += length;
            }
        }
    }
    output[4] = ORPHANS[0].load(Relaxed);
    output[5] = ORPHANS[1].load(Relaxed);
    output
}

/// Per frame, what the lists of shaders that read title memory by address
/// asked of the refreshes ([`ready`]): lists that looked over the numbered
/// copies, then copies and bytes brought up to date, and left out as idle.
static WHOLE: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];
const W_LISTS: usize = 0;
const W_REFRESHED: usize = 1;
const W_IDLE: usize = 3;

// SAFETY: the mappings are of buffers the struct owns; all access is under
// the mutex.
unsafe impl Send for Memory {}

static MEMORY: Mutex<Option<Memory>> = Mutex::new(None);

/// What a draw binds.
pub(crate) struct Ready {
    pub(crate) directory: u64,
    pub(crate) faults: u64,
    /// The view heap slot of the null view; copy `n`'s view is `n` further.
    pub(crate) base: u32,
}

impl Memory {
    fn new() -> Option<Memory> {
        let host = host()?;
        let make = |dwords: u64, contents: &str| {
            let (buffer, payload) = host.shared_buffer(Pool::Bind, dwords * 4)?;
            crate::host::name(&buffer, || format!("title memory by address: {contents}"));
            // SAFETY: a fresh mapping of at least that many bytes.
            unsafe { ptr::write_bytes(payload, 0, (dwords * 4) as usize) };
            // SAFETY: a live buffer.
            let gpu = unsafe { buffer.GetGPUVirtualAddress() };
            Some((buffer, payload.cast::<u32>(), gpu))
        };
        tracing::debug!("title memory by address: a shader reads or writes through raw addresses");
        let dwords = u64::from(MEMORY_PAGES) * 2;
        // The directory is in the card's memory where the host can map it
        // there: every access of a shader that walks a structure reads it
        // first, and the next node's address waits for the read. In the
        // PC's memory each was a trip over the bus.
        let directory = match host.card_mapped_buffer(Pool::Bind, dwords * 4) {
            Some((buffer, payload)) => {
                crate::host::name(&buffer, || {
                    "title memory by address: directory, in the card's memory".into()
                });
                // SAFETY: a fresh mapping of that many bytes.
                unsafe { ptr::write_bytes(payload, 0, (dwords * 4) as usize) };
                // SAFETY: a live buffer.
                let gpu = unsafe { buffer.GetGPUVirtualAddress() };
                tracing::debug!("title memory by address: the directory is in the card's memory");
                (buffer, payload.cast::<u32>(), gpu)
            }
            None => {
                tracing::debug!(
                    "title memory by address: the host maps no buffer in the card's memory; the directory is in the PC's"
                );
                make(dwords, "directory")?
            }
        };
        #[cfg(feature = "diagnostics")]
        DIRECTORY_ON_CARD.store(
            if crate::host::heap_kind(&directory.0).contains("PC memory") {
                1
            } else {
                2
            },
            Ordering::Relaxed,
        );
        // The faults: in the PC's memory. Shaders store to them only for a
        // page that has no copy, and the host reads them once a frame (16
        // KiB; from the card's write-combined memory that is a read over the
        // bus).
        let fault_dwords = u64::from(MEMORY_FAULTS);
        let faults = make(fault_dwords, "faults")?;
        Some(Memory {
            directory,
            copy_numbers: vec![0; MEMORY_PAGES as usize],
            faults,
            copies: Vec::new(),
            by_shadow: HashMap::new(),
            free: Vec::new(),
            handed: 0,
            heaps: HashMap::new(),
            frame: u64::MAX,
            now: frame::current(),
            refused: Default::default(),
        })
    }

    /// Gives the page of `address` its copy, if it has none and the memory
    /// is the title's; why not, if it has none after. A page that has one is
    /// noted used this frame.
    fn map(&mut self, address: u64) -> Result<(), &'static str> {
        let page = address / PAGE;
        // The last entry stays empty: addresses past the directory read it.
        if page >= u64::from(MEMORY_PAGES) - 1 {
            return Err("past the directory");
        }
        let copy_number_result = self.copy_number(page);
        if copy_number_result != 0 {
            if let Some(Some(duplicate)) = self.copies.get(usize::from(copy_number_result) - 1) {
                c_used(duplicate, self.now);
            }
            return Ok(());
        }
        let begin = page * PAGE;
        // A shader's pointer, or a constant taken for an address, may be
        // anything: only memory the title has.
        if self.refused.contains(&page) {
            return Err("not the title's memory");
        }
        // A piece's address is no memory of the process's (`crate::pieces`).
        if !pieces::holds(begin, PAGE) && !texture::committed(begin as *const u8, PAGE as usize) {
            self.refused.insert(page);
            return Err("not the title's memory");
        }
        // The copy a root view at that address would get; a buffer that
        // ends inside the page is passed over for what holds all of it.
        let entire = |this_shadow: &Arc<Shadow>| {
            this_shadow
                .offset_in(begin)
                .is_some_and(|_| this_shadow.left(begin) >= PAGE)
        };
        let Some(shadow) = shadow::find(begin, 1)
            .filter(entire)
            .or_else(|| shadow::find(begin, PAGE).filter(entire))
        else {
            return Err("no copy holds the page");
        };
        // SAFETY: a live buffer.
        let flag_bits = unsafe { shadow.buffer.GetDesc() }.Flags;
        if flag_bits.0 & D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS.0 == 0 {
            return Err("its copy cannot be written by shaders");
        }
        // A buffer of pieces: the section around the page.
        let section = shadow.pieces_buffer().then(|| {
            let (first, length) = shadow.span();
            let location = (begin - first) / SECTION * SECTION;
            (location, SECTION.min(length - location))
        });
        let lookup_key = (
            Arc::as_ptr(&shadow) as usize,
            section.map_or(u64::MAX, |this_section| this_section.0),
        );
        let n = match self.by_shadow.get(&lookup_key) {
            Some(&n) => usize::from(n),
            None => {
                let piece_pin = if section.is_some() {
                    Some(pieces::pin_raw(begin, &shadow).ok_or("piece backing changed")?)
                } else {
                    None
                };
                let Some(n) = self.number() else {
                    NO_NUMBER.fetch_add(1, Ordering::Relaxed);
                    static ONCE: Once = Once::new();
                    ONCE.call_once(|| {
                        tracing::warn!(
                            COPIES,
                            "title memory by address: no number left for another copy (none given back: every \
                             numbered copy was named in the last frames); its pages read zeros"
                        )
                    });
                    return Err("no number left for another copy");
                };
                self.handed += 1;
                self.by_shadow.insert(
                    lookup_key,
                    CopyNumber::try_from(n).expect("copy index is bounded by COPIES"),
                );
                // Every page the copy holds whole, not only the one asked
                // for: a structure is more than 64 KiB.
                // shortcut: a page of a title buffer inside this one that
                // has a copy of its own is given this copy too.
                let mut pages = Vec::new();
                let (first, length) = {
                    let (first, length) = shadow.span();
                    section.map_or((first, length), |(location, n)| (first + location, n))
                };
                let mut location = first.next_multiple_of(PAGE);
                while location + PAGE <= first + length
                    && location / PAGE < u64::from(MEMORY_PAGES) - 1
                {
                    if self.copy_number(location / PAGE) == 0 {
                        self.fill(
                            location / PAGE,
                            CopyNumber::try_from(n + 1).expect("copy number is bounded by COPIES"),
                            (location - first) as u32,
                        );
                        pages.push((location / PAGE) as u32);
                    }
                    location += PAGE;
                }
                self.copies[n] = Some(Numbered {
                    shadow: shadow.clone(),
                    _piece_pin: piece_pin,
                    id: self.handed,
                    used: Cell::new(self.now),
                    pages,
                    section,
                });
                n
            }
        };
        let displacement =
            shadow.offset_in(begin).unwrap_or(0) - section.map_or(0, |this_section| this_section.0);
        if self.copy_number(page) == 0 {
            self.fill(
                page,
                CopyNumber::try_from(n + 1).expect("copy number is bounded by COPIES"),
                displacement as u32,
            );
            if let Some(Some(duplicate)) = self.copies.get_mut(n) {
                duplicate.pages.push(page as u32);
            }
        }
        if let Some(Some(duplicate)) = self.copies.get(n) {
            c_used(duplicate, self.now);
        }
        Ok(())
    }

    /// Copy number for a directory page (0: no copy).
    fn copy_number(&self, page: u64) -> CopyNumber {
        self.copy_numbers[page as usize]
    }

    /// Fills directory entry `page`: the offset first, then the number, so
    /// that a shader that sees the number sees the offset too (the fence
    /// keeps the order for a directory in the card's memory, whose mapping
    /// combines writes).
    fn fill(&mut self, page: u64, copy_number: CopyNumber, displacement: u32) {
        let page = page as usize;
        let location = page * 2;
        self.copy_numbers[page] = copy_number;
        // SAFETY: inside the directory's mapping.
        unsafe {
            let record = self.directory.1.add(location);
            record.add(1).write_volatile(displacement);
            atomic::fence(Ordering::SeqCst);
            record.write_volatile(u32::from(copy_number));
        }
    }

    /// Empties directory entry `page`: the number first, so that a shader
    /// that sees no number reads no offset.
    fn empty(&mut self, page: u64) {
        let page = page as usize;
        let location = page * 2;
        self.copy_numbers[page] = 0;
        // SAFETY: inside the directory's mapping.
        unsafe {
            let record = self.directory.1.add(location);
            record.write_volatile(0);
            atomic::fence(Ordering::SeqCst);
            record.add(1).write_volatile(0);
        }
    }

    /// A free number (index into `copies`, whose entry is then None): a
    /// new one while there are, else one given back, else the one whose
    /// copy was named longest ago, if that was [`IDLE_FRAMES`] or more ago.
    fn number(&mut self) -> Option<usize> {
        if let Some(n) = self.free.pop() {
            return Some(usize::from(n));
        }
        if self.copies.len() < COPIES as usize {
            self.copies.push(None);
            return Some(self.copies.len() - 1);
        }
        let map_result = self
            .copies
            .iter()
            .enumerate()
            .filter_map(|(index, duplicate)| duplicate.as_ref().map(|this_copy| (index, this_copy)))
            .filter(|(_, c)| c.used.get() + IDLE_FRAMES <= self.now)
            .min_by_key(|(_, c)| c.used.get())
            .map(|(n, _)| n)?;
        self.give_back(map_result);
        self.free.pop().map(usize::from)
    }

    /// Takes number `n` (an index) from its copy: the directory pages that
    /// show it are emptied (a shader that reaches one notes a fault), the
    /// view heaps' slots show the next copy given the number when they are
    /// next brought up to date, and the copy is let go by its other holders
    /// in their time.
    fn give_back(&mut self, number: usize) {
        drop(self.take_back(number));
    }

    /// [`Memory::give_back`], with the copy that had the number.
    fn take_back(&mut self, this_number: usize) -> Option<Numbered> {
        let and_then_result = self.copies.get_mut(this_number).and_then(Option::take)?;
        let number =
            CopyNumber::try_from(this_number + 1).expect("copy number is bounded by COPIES");
        for &page in &and_then_result.pages {
            if self.copy_number(u64::from(page)) == number {
                self.empty(u64::from(page));
            }
        }
        self.by_shadow.remove(&and_then_result.key());
        self.free
            .push(CopyNumber::try_from(this_number).expect("copy index is bounded by COPIES"));
        GIVEN_BACK.fetch_add(1, Ordering::Relaxed);
        Some(and_then_result)
    }

    /// Takes the numbers from the copies only this table still holds
    /// ([`orphaned`]) and gives the copies to the caller, who lets them go
    /// with the table's lock let go. A number was given back only for
    /// another copy once all [`COPIES`] were out: until then the copy of a
    /// buffer the title released long ago stayed here, with its host
    /// buffers, and no other holder was left to free it.
    fn orphans(&mut self) -> Vec<Arc<Shadow>> {
        let current_time = self.now;
        let numbers: Vec<usize> = self
            .copies
            .iter()
            .enumerate()
            .filter_map(|(index, duplicate)| duplicate.as_ref().map(|this_copy| (index, this_copy)))
            .filter(|(_, c)| orphaned(Arc::strong_count(&c.shadow), c.used.get(), current_time))
            .map(|(n, _)| n)
            .collect();
        let missing: Vec<Arc<Shadow>> = numbers
            .into_iter()
            .filter_map(|number| self.take_back(number))
            .map(|item| item.shadow)
            .collect();
        if !missing.is_empty() {
            // No number was handed out, but the view heaps' slots of these
            // show the null view from their next look on (`ready`): a slot
            // keeps the buffer it views.
            self.handed += 1;
            ORPHANS[0].fetch_add(missing.len() as u64, Ordering::Relaxed);
            ORPHANS[1].fetch_add(
                missing
                    .iter()
                    .map(|this_gone| this_gone.span().1)
                    .sum::<u64>(),
                Ordering::Relaxed,
            );
        }
        missing
    }

    /// The pages shaders found empty since the last frame: each gets its
    /// copy now.
    fn take_faults(&mut self) {
        let mut pages = Vec::new();
        for index in 1..MEMORY_FAULTS as usize {
            // SAFETY: inside the faults' mapping; the GPU may be writing, a
            // number missed now is written again next frame.
            let location = unsafe { self.faults.1.add(index) };
            // SAFETY: as above.
            let page = unsafe { location.read_volatile() };
            if page != 0 {
                pages.push(page);
                // SAFETY: as above.
                unsafe { location.write_volatile(0) };
            }
        }
        if !pages.is_empty() {
            // Each is an access that read 0 or was dropped.
            static SAID: AtomicU32 = AtomicU32::new(0);
            if SAID.fetch_add(1, Ordering::Relaxed) < 50 {
                tracing::warn!(
                    pages = pages.len(),
                    first = format_args!("{:#x}", u64::from(pages[0]) * PAGE),
                    "title memory by address: shaders touched pages that had no copy (those accesses read 0 or were dropped); the copies are made now"
                );
            }
        }
        for page in pages {
            let _ = self.map(u64::from(page) * PAGE);
        }
    }

    /// What a dispatch names: the copy around `address` and the 4 MiB
    /// after it.
    fn name(&mut self, address: u64) {
        let _ = self.map(address);
        let _ = self.map((address & !(CELL - 1)) + CELL);
    }
}

/// Notes copy `c` named in frame `now`.
fn c_used(numbered: &Numbered, current_time: u64) {
    numbered.used.set(numbered.used.get().max(current_time));
}

fn memory() -> MutexGuard<'static, Option<Memory>> {
    MEMORY.lock().unwrap_or_else(|error| error.into_inner())
}

/// Drops the per-heap run record when a title descriptor heap's `HostHeap`
/// is destroyed (`crate::descriptor::Heap::drop`). Rare enough that the
/// lock is fine even when `MEMORY` was never made.
pub(crate) fn forget_heap(host: &HostHeap) {
    let missing = memory()
        .as_mut()
        .and_then(|value| value.heaps.remove(&(ptr::from_ref(host) as usize)));
    drop(missing);
}

/// Where the directory is (diagnostics): 0 not made yet, 1 the PC's
/// memory, 2 the card's.
#[cfg(feature = "diagnostics")]
static DIRECTORY_ON_CARD: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

/// Whether the directory of title memory by address is in the PC's memory
/// (diagnostics; `None` before it is made).
#[cfg(feature = "diagnostics")]
pub(crate) fn directory_in_pc() -> Option<bool> {
    match DIRECTORY_ON_CARD.load(Ordering::Relaxed) {
        1 => Some(true),
        2 => Some(false),
        _ => None,
    }
}

/// What a program that reads title memory by address may reach, for the
/// timing run's report on the slowest programs (diagnostics): the heaps of
/// the directory and the fault notes, and the numbered copies by
/// placement (how many, MB), with those named this frame apart.
#[cfg(feature = "diagnostics")]
pub(crate) fn where_text() -> String {
    let lock_guard = memory();
    let Some(this_lock_guard) = lock_guard.as_ref() else {
        return "directory not made yet".into();
    };
    let mut by: Vec<(&'static str, u64, u64, u64, u64)> = Vec::new();
    for item in this_lock_guard.copies.iter().flatten() {
        let (_, length) = item.span();
        let current_time = item.used.get() == this_lock_guard.now;
        let place = item.shadow.placement();
        match by.iter_mut().find(|this_item| this_item.0 == place) {
            Some(b) => {
                b.1 += 1;
                b.2 += length;
                b.3 += u64::from(current_time);
                b.4 += if current_time { length } else { 0 };
            }
            None => by.push((
                place,
                1,
                length,
                u64::from(current_time),
                if current_time { length } else { 0 },
            )),
        }
    }
    let copies: Vec<String> = by
        .iter()
        .map(|(p, n, length, n_now, length_now)| {
            format!(
                "{p} {n} ({:.1} MB; named this frame {n_now}, {:.1} MB)",
                *length as f64 / 1e6,
                *length_now as f64 / 1e6
            )
        })
        .collect();
    format!(
        "directory {}, fault notes {}, numbered copies by placement: {}",
        crate::host::heap_kind(&this_lock_guard.directory.0),
        crate::host::heap_kind(&this_lock_guard.faults.0),
        copies.join(", ")
    )
}

/// Copies numbered now, of them named in the last [`IDLE_FRAMES`] frames,
/// how many can be, and since the last call: numbers given back, pages
/// left without a copy for want of a number (diagnostics).
#[cfg(feature = "diagnostics")]
pub(crate) fn numbered() -> (usize, usize, u32, u64, u64) {
    use std::sync::atomic::Ordering::Relaxed;
    let (current_time, recent) = memory().as_ref().map_or((0, 0), |value| {
        let current_time = frame::current();
        let alive = value.copies.iter().flatten();
        (
            alive.clone().count(),
            alive
                .filter(|this_alive| this_alive.used.get() + IDLE_FRAMES > current_time)
                .count(),
        )
    });
    (
        current_time,
        recent,
        COPIES,
        GIVEN_BACK.swap(0, Relaxed),
        NO_NUMBER.swap(0, Relaxed),
    )
}

/// The report's line of title memory by address (diagnostics): the numbered copies and what
/// the lists of shaders that read it asked of the refreshes ([`WHOLE`]) since the last call.
#[cfg(feature = "diagnostics")]
pub(crate) fn report(frames: f64) {
    use std::sync::atomic::Ordering::Relaxed;
    if memory().is_none() {
        return;
    }
    let (copies, recent, cap, given_back, no_number) = numbered();
    let w: [u64; 5] = std::array::from_fn(|i| WHOLE[i].swap(0, Relaxed));
    let per = |this_number: u64| this_number as f64 / frames;
    let mb = |this_number: u64| this_number as f64 / frames / (1 << 20) as f64;
    tracing::debug!(
        "  title memory by address: numbered copies {copies} of {cap}, {recent} of them named in the last \
         {IDLE_FRAMES} frames; per frame {:.1} numbers given back, {:.1} pages left without a copy for want of a \
         number, {:.1} lists looked over the numbered copies and brought {:.0} copies up to date ({:.1} MB), left \
         out {:.0} named by none in the last {IDLE_FRAMES} frames ({:.1} MB)",
        per(given_back),
        per(no_number),
        per(w[W_LISTS]),
        per(w[W_REFRESHED]),
        mb(w[W_REFRESHED + 1]),
        per(w[W_IDLE]),
        mb(w[W_IDLE + 1]),
    );
}

/// Before a draw whose shader reads title memory by address: what its
/// root arguments name gets its copies (`addresses`: its root views;
/// `constants`: its root constants, see the module), every numbered copy
/// has its view in `heap`'s run and is brought up to date when `list` is
/// submitted (and, with `writes`, copied back after). None if the host
/// cannot hold it; the draw is then dropped.
pub(crate) fn ready(
    host_list: &HostList,
    heap: &HostHeap,
    addresses: &[u64],
    constants: &[u32],
    writes: bool,
) -> Option<Ready> {
    // Declared before the table's guard: dropped after it.
    let mut let_go = LetGo(Vec::new());
    let mut lock_guard = memory();
    if lock_guard.is_none() {
        *lock_guard = Memory::new();
    }
    let this_lock_guard = lock_guard.as_mut()?;
    let frame = frame::current();
    this_lock_guard.now = frame;
    if this_lock_guard.frame != frame {
        this_lock_guard.frame = frame;
        this_lock_guard.refused.clear();
        this_lock_guard.take_faults();
        if orphans_let_go() {
            let_go.0.extend(this_lock_guard.orphans());
        }
    }
    for &address in addresses {
        this_lock_guard.name(address);
    }
    // A title address in two constants (low dword, then bits 32 to 39), or
    // in one in 256-byte units. A constant that only looks like one names
    // memory nothing reads; one that is not the title's memory is refused.
    for (index, &constant) in constants.iter().enumerate() {
        if let Some(&high) = constants.get(index + 1)
            && (1..=0xFF).contains(&high)
            && constant >= 0x1_0000
        {
            this_lock_guard.name(u64::from(constant) | u64::from(high) << 32);
        }
        if constant >= 0x0100_0000 {
            this_lock_guard.name(u64::from(constant) << 8);
        }
    }
    let lookup_key = ptr::from_ref(heap) as usize;
    if !this_lock_guard.heaps.contains_key(&lookup_key) {
        // Held for the heap's life: not given back with a list's slots.
        let base = heap.dynamic(COPIES + 1)?;
        heap.null_raw_uav_at(base);
        this_lock_guard.heaps.insert(
            lookup_key,
            HeapRun {
                base,
                shown: Vec::new(),
                handed: 0,
            },
        );
    }
    let (handed, copies) = (this_lock_guard.handed, &this_lock_guard.copies);
    let run = this_lock_guard.heaps.get_mut(&lookup_key)?;
    if run.handed != handed {
        // Slots of numbers handed out (or given back) since: the copy that
        // has the number now, or the null view.
        run.shown.resize(copies.len(), 0);
        for (index, duplicate) in copies.iter().enumerate() {
            let identifier = duplicate.as_ref().map_or(0, |this_copy| this_copy.id);
            if run.shown[index] == identifier {
                continue;
            }
            match duplicate {
                Some(this_copy) => {
                    let (_, length) = this_copy.span();
                    let location = this_copy.section.map_or(0, |this_section| this_section.0);
                    heap.raw_uav_at(
                        run.base + 1 + index as u32,
                        &this_copy.shadow.buffer,
                        location,
                        length,
                    );
                }
                None => heap.null_raw_uav_at(run.base + 1 + index as u32),
            }
            run.shown[index] = identifier;
        }
        run.handed = handed;
    }
    let base = run.base;
    const READ: usize = usize::MAX - 0x6d;
    let first_read = host_list.first_use(READ);
    // Each copy once per list, whichever list numbered it. The title records
    // its lists on several threads, so a copy can be numbered by another list
    // (or by the frame's fault notes) after this list's first dispatch: this
    // list's shaders reach it through the directory all the same, and a copy
    // it has not brought up to date, or not declared written, would be read
    // as it stands and its stores never looked for. Keyed by hand-out (a
    // number given back and handed out again is another copy), and looked
    // over only when numbers were handed out since the list last looked.
    // Keys: bits 63 and 62 set, then the kind in bits 61..59, apart from
    // textures' and the others'.
    //
    // Not every numbered copy: not one nothing named in the last
    // [`IDLE_FRAMES`] frames (by a root view, a constant or a fault). Before,
    // every list with such a shader brought all of them up to date: the 1,023
    // copies of one run, over 4 GB a list, most of the 31 GB a frame asked of
    // the refreshes.
    // shortcut: a shader that reaches a page of an idle copy through a
    // pointer it read (no root view, no constant, no fault: the page has its
    // copy) reads it as it stands; the copy is brought up to date again once
    // something names it.
    let lookup_key =
        |category: usize, value: u64| 3 << 62 | category << 59 | (value as usize & ((1 << 59) - 1));
    let looks = [(0, 2, true), (1, 3, writes)];
    let current_time = this_lock_guard.now;
    for (epoch, each, desired) in looks {
        if !desired || !host_list.first_use(lookup_key(epoch, this_lock_guard.handed)) {
            continue;
        }
        let total = |w: usize, raw_bytes: u64| {
            WHOLE[w].fetch_add(1, Ordering::Relaxed);
            WHOLE[w + 1].fetch_add(raw_bytes, Ordering::Relaxed);
        };
        if each == 2 {
            WHOLE[W_LISTS].fetch_add(1, Ordering::Relaxed);
        }
        for item in this_lock_guard.copies.iter().flatten() {
            if !host_list.first_use(lookup_key(each, item.id)) {
                continue;
            }
            let (begin, length) = item.span();
            if item.used.get() + IDLE_FRAMES <= current_time {
                if each == 2 {
                    total(W_IDLE, length);
                }
                continue;
            }
            if each == 2 {
                total(W_REFRESHED, length);
                item.shadow
                    .refresh(host_list, begin, length, Ask::sizeless(Who::RtWhole));
            } else if item.shadow.uploaded() {
                // A buffer object the title made for the CPU to write and the
                // GPU to read: that a program storing by address could reach
                // its copy through the directory is not a write of it
                // (counted).
                bufobj::directory_declared();
            } else {
                item.shadow.gpu_writes(host_list, begin, length);
            }
        }
    }
    if first_read {
        host_list.keep(&this_lock_guard.directory.0);
        host_list.keep(&this_lock_guard.faults.0);
    }
    Some(Ready {
        directory: this_lock_guard.directory.2,
        faults: this_lock_guard.faults.2,
        base,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A numbered copy another holder still has (the table that hands it
    /// out, a list that reads it) keeps its number however long ago it was
    /// named: its pages stay as shaders reach them.
    #[test]
    fn a_numbered_copy_another_holder_has_keeps_its_number() {
        for holders in [2, 3, 64] {
            assert!(
                !orphaned(holders, 0, 0),
                "{holders} holders, named this frame"
            );
            assert!(
                !orphaned(holders, 0, IDLE_FRAMES),
                "{holders} holders, idle"
            );
            assert!(
                !orphaned(holders, 0, u64::from(u32::MAX)),
                "{holders} holders, idle for a run"
            );
        }
    }

    /// One only the table holds goes once nothing named it for
    /// [`IDLE_FRAMES`] frames, and not a frame earlier: the lists recorded
    /// while it was named have run by then.
    #[test]
    fn a_numbered_copy_only_the_table_holds_goes_once_idle() {
        let consumed = 100;
        for current_time in consumed..consumed + IDLE_FRAMES {
            assert!(
                !orphaned(1, consumed, current_time),
                "named in frame {consumed}, asked in frame {current_time}"
            );
        }
        assert!(orphaned(1, consumed, consumed + IDLE_FRAMES));
        assert!(orphaned(1, consumed, consumed + 10 * IDLE_FRAMES));
        // Named in a frame after the one asked about (another thread moved
        // the frame on): not idle.
        assert!(!orphaned(1, consumed, consumed - 1));
    }
}
