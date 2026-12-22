//! Diagnostics: what each host descriptor shows, and the descriptors that
//! show a host object the host has destroyed.
//!
//! A descriptor holds no reference: a slot that shows a texture stays as
//! it was written when the texture is destroyed, and a program that reads
//! it then reads memory the card has unmapped, a page fault of the card.
//! The layer keeps a slot's texture alive by a reference beside the slot
//! (`crate::descriptor::host`, `HostHeap::kept`; a list's and a staged
//! view's own). This record does not rest on those references: every
//! write of a view descriptor tells it the object written ([`wrote`]), and
//! the host tells it each such object's end (`crate::host::watch_shown`).
//! A descriptor that shows the object then is one the references missed:
//! it is said with the place that wrote it ([`gone`]), counted until it is
//! written again, and said again when a stage's list of slots names it
//! ([`listed`]): that stage's program reads the destroyed object.
//!
//! In a build without diagnostics the functions are empty.

use windows::Win32::Graphics::Direct3D12::{D3D12_CPU_DESCRIPTOR_HANDLE, ID3D12Resource};

#[cfg(feature = "diagnostics")]
pub(crate) use on::{WHAT, gone, heap, line, listed, stale_any};

/// The descriptor at `at` was written by `by`: a view of `object`, or one
/// of no host object (a null view, a constant view, a structure's).
#[inline]
pub(crate) fn wrote(
    raw_handle: D3D12_CPU_DESCRIPTOR_HANDLE,
    object: Option<&ID3D12Resource>,
    contents: &'static str,
) {
    #[cfg(feature = "diagnostics")]
    on::wrote(raw_handle.ptr, object, contents);
    #[cfg(not(feature = "diagnostics"))]
    let _ = (raw_handle, object, contents);
}

#[cfg(feature = "diagnostics")]
mod on {
    use crate::frame;
    use crate::host;
    use std::array;
    use std::collections::BTreeMap;
    use std::sync::Arc;
    use std::sync::Mutex;
    use std::sync::MutexGuard;
    use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};

    use windows::Win32::Graphics::Direct3D12::ID3D12Resource;
    use windows::core::Interface;

    use crate::host::FastMap;

    /// What `crate::host`'s note of an object's end carries for this record.
    pub(crate) const WHAT: &str = "an object a descriptor showed";

    /// A descriptor's last write of an object.
    #[derive(Clone, Copy)]
    struct Shown {
        object: usize,
        by: &'static str,
        frame: u64,
    }

    /// A descriptor that shows a destroyed object.
    struct Stale {
        shape: Arc<str>,
        by: &'static str,
        /// The frames of the write and of the object's end.
        frames: [u64; 2],
        /// Whether a list that names it was said.
        said: bool,
    }

    /// A host view heap's slots, for a descriptor's place: its first
    /// handle, the handles' step, and where its title slots, its lists'
    /// single slots and its staged views end.
    #[derive(Clone, Copy)]
    struct Heap {
        cpu: usize,
        step: usize,
        ends: [u32; 3],
    }

    #[derive(Default)]
    struct Record {
        /// By descriptor handle.
        shown: FastMap<usize, Shown>,
        /// By object, from its first write into a descriptor to its end:
        /// the descriptors that show it now.
        objects: FastMap<usize, u32>,
        stale: FastMap<usize, Stale>,
        heaps: Vec<Heap>,
    }

    static RECORD: Mutex<Option<Record>> = Mutex::new(None);
    /// The stale descriptors now ([`Record::stale`]'s length).
    static STALE: AtomicUsize = AtomicUsize::new(0);
    /// Since the start: objects destroyed while a descriptor showed them,
    /// those descriptors, the ones written again since, and binds whose
    /// list named one.
    static N: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
    const N_OBJECTS: usize = 0;
    const N_SLOTS: usize = 1;
    const N_REWRITTEN: usize = 2;
    const N_LISTED: usize = 3;
    /// The lines said of each kind.
    const SAID_MOST: u64 = 600;

    fn record() -> MutexGuard<'static, Option<Record>> {
        RECORD.lock().unwrap_or_else(|error| error.into_inner())
    }

    /// A host view heap was made: its first handle, the handles' step, and
    /// the ends of its title slots, single slots and staged views.
    /// The heap starts null: what the record has of handles in its range
    /// (a heap made before in the same memory) is dropped.
    pub(crate) fn heap(cpu: usize, step: u32, ends: [u32; 3]) {
        let mut lock_guard = record();
        let or_insert_with = lock_guard.get_or_insert_with(Default::default);
        let span = cpu..cpu + step as usize * ends[2] as usize;
        let Record {
            shown: displayed,
            objects,
            stale,
            heaps,
        } = or_insert_with;
        displayed.retain(|location, s| {
            let output = !span.contains(location);
            if !output && let Some(this_object) = objects.get_mut(&s.object) {
                *this_object = this_object.saturating_sub(1);
            }
            output
        });
        stale.retain(|location, _| !span.contains(location));
        STALE.store(stale.len(), Relaxed);
        heaps.retain(|this_heap| !span.contains(&this_heap.cpu));
        heaps.push(Heap {
            cpu,
            step: step as usize,
            ends,
        });
    }

    /// Where the descriptor at `at` is.
    fn place(heaps: &[Heap], location: usize) -> String {
        for this_heap in heaps {
            let Some(index) = location
                .checked_sub(this_heap.cpu)
                .map(|item| item / this_heap.step.max(1))
            else {
                continue;
            };
            if index as u64 >= u64::from(this_heap.ends[2]) {
                continue;
            }
            let index = index as u32;
            let region = match index {
                this_index if this_index < this_heap.ends[0] => "a title slot",
                this_index if this_index < this_heap.ends[1] => "a single slot of a list's",
                _ => "a staged view's slot",
            };
            return format!("slot {index} ({region})");
        }
        format!("a descriptor of another heap at {location:#x}")
    }

    pub(super) fn wrote(location: usize, object: Option<&ID3D12Resource>, contents: &'static str) {
        let frame = frame::current();
        let raw_value = object.map_or(0, |this_object| this_object.as_raw() as usize);
        let first = {
            let mut lock_guard = record();
            let or_insert_with = lock_guard.get_or_insert_with(Default::default);
            if or_insert_with.stale.remove(&location).is_some() {
                STALE.store(or_insert_with.stale.len(), Relaxed);
                N[N_REWRITTEN].fetch_add(1, Relaxed);
            }
            let previous = if raw_value == 0 {
                or_insert_with.shown.remove(&location)
            } else {
                or_insert_with.shown.insert(
                    location,
                    Shown {
                        object: raw_value,
                        by: contents,
                        frame,
                    },
                )
            };
            if previous.is_some_and(|this_previous| this_previous.object == raw_value) {
                return;
            }
            if let Some(n) = previous
                .and_then(|this_previous| or_insert_with.objects.get_mut(&this_previous.object))
            {
                *n = n.saturating_sub(1);
            }
            if raw_value == 0 {
                return;
            }
            match or_insert_with.objects.get_mut(&raw_value) {
                Some(this_object) => {
                    *this_object += 1;
                    false
                }
                None => {
                    or_insert_with.objects.insert(raw_value, 1);
                    true
                }
            }
        };
        // The object's first descriptor: its end is told from here on. (The
        // caller holds the object, so it does not end before this.)
        if first && let Some(object) = object {
            // SAFETY: a plain query of a live object.
            let d = unsafe { object.GetDesc() };
            host::watch_shown(
                object,
                format!(
                    "{}x{}x{} levels={} format={} flags={:#x} dimension={}, object {raw_value:#x}",
                    d.Width,
                    d.Height,
                    d.DepthOrArraySize,
                    d.MipLevels,
                    d.Format.0,
                    d.Flags.0,
                    d.Dimension.0
                ),
            );
        }
    }

    /// The host destroyed `object` (`shape`: what it was). Called from the
    /// host's destruction of the object, on whatever thread let go of its
    /// last reference: nothing of the layer's is locked here but the record.
    pub(crate) fn gone(object: usize, shape: &str) {
        let frame = frame::current();
        let mut said = Vec::new();
        {
            let mut lock_guard = record();
            let Some(this_lock_guard) = lock_guard.as_mut() else {
                return;
            };
            if this_lock_guard
                .objects
                .remove(&object)
                .is_none_or(|value| value == 0)
            {
                return;
            }
            let location: Vec<(usize, Shown)> = this_lock_guard
                .shown
                .iter()
                .filter(|(_, s)| s.object == object)
                .map(|(&location, &s)| (location, s))
                .collect();
            if location.is_empty() {
                return;
            }
            N[N_OBJECTS].fetch_add(1, Relaxed);
            N[N_SLOTS].fetch_add(location.len() as u64, Relaxed);
            let shape: Arc<str> = shape.into();
            for (location, s) in location {
                this_lock_guard.shown.remove(&location);
                said.push(format!(
                    "{}, written {} in frame {}",
                    place(&this_lock_guard.heaps, location),
                    s.by,
                    s.frame
                ));
                this_lock_guard.stale.insert(
                    location,
                    Stale {
                        shape: shape.clone(),
                        by: s.by,
                        frames: [s.frame, frame],
                        said: false,
                    },
                );
            }
            STALE.store(this_lock_guard.stale.len(), Relaxed);
        }
        static SAID: AtomicU64 = AtomicU64::new(0);
        if SAID.fetch_add(1, Relaxed) < SAID_MOST {
            let n = said.len();
            said.truncate(12);
            tracing::error!(
                "descriptors of destroyed objects: the host destroyed {shape} in frame {frame} while {n} descriptor(s) showed \
                 it: {}",
                said.join("; ")
            );
        }
    }

    /// Whether any descriptor shows a destroyed object now.
    pub(crate) fn stale_any() -> bool {
        STALE.load(Relaxed) != 0
    }

    /// A bind of `program` reads the list of slots `words` (a word with its
    /// top bit set is no slot); `cpu` gives a slot's handle. Said for each
    /// stale descriptor a list names, once.
    pub(crate) fn listed(
        data_words: &[u32],
        cpu: impl Fn(u32) -> usize,
        program: impl FnOnce() -> String,
    ) {
        if !stale_any() {
            return;
        }
        let frame = frame::current();
        let mut said = Vec::new();
        let mut named = 0;
        {
            let mut lock_guard = record();
            let Some(this_lock_guard) = lock_guard.as_mut() else {
                return;
            };
            for (index, &data_word) in data_words.iter().enumerate() {
                if data_word & (1 << 31) != 0 {
                    continue;
                }
                let location = cpu(data_word);
                let Some(s) = this_lock_guard.stale.get_mut(&location) else {
                    continue;
                };
                named += 1;
                if !s.said {
                    s.said = true;
                    said.push(format!(
                        "entry {index}: {} shows {}, written {} in frame {}, destroyed in frame {}",
                        place(&this_lock_guard.heaps, location),
                        s.shape,
                        s.by,
                        s.frames[0],
                        s.frames[1]
                    ));
                }
            }
        }
        if named == 0 {
            return;
        }
        N[N_LISTED].fetch_add(1, Relaxed);
        static SAID: AtomicU64 = AtomicU64::new(0);
        if !said.is_empty() && SAID.fetch_add(1, Relaxed) < SAID_MOST {
            tracing::error!(
                "descriptors of destroyed objects: in frame {frame} a bind of program {} reads a list of slots that names \
                 {named} of them (each said at its first bind): {}",
                program(),
                said.join("; ")
            );
        }
    }

    /// The report's line: the counts since the start and the stale
    /// descriptors now, by where they are and what wrote them.
    pub(crate) fn line() {
        let n: [u64; 4] = array::from_fn(|i| N[i].load(Relaxed));
        if n[N_OBJECTS] == 0 {
            return;
        }
        let (now, kinds) = {
            let lock_guard = record();
            let Some(this_lock_guard) = lock_guard.as_ref() else {
                return;
            };
            let mut kinds: BTreeMap<(String, &'static str), u32> = BTreeMap::new();
            for (&location, s) in &this_lock_guard.stale {
                let place = place(&this_lock_guard.heaps, location);
                let region = place
                    .split_once('(')
                    .map_or(place.as_str(), |value| value.1.trim_end_matches(')'))
                    .to_owned();
                *kinds.entry((region, s.by)).or_default() += 1;
            }
            (this_lock_guard.stale.len(), kinds)
        };
        let kinds: Vec<String> = kinds
            .into_iter()
            .map(|((region, by), n)| format!("{n} {region} written {by}"))
            .collect();
        tracing::debug!(
            "  descriptors of destroyed objects (must be 0): since the start {} objects destroyed while {} descriptors showed \
             them, {} of those written again since, {} binds whose list of slots named one; now {now}: {}",
            n[N_OBJECTS],
            n[N_SLOTS],
            n[N_REWRITTEN],
            n[N_LISTED],
            if kinds.is_empty() {
                "none".to_owned()
            } else {
                kinds.join(", ")
            }
        );
    }
}
