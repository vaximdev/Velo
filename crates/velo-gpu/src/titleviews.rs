//! The title's views of its physical pages, as the runtime maps them
//! (`velo_hle` xmem: each allocation of physical pages a section, each
//! mapping a view of consecutive pages of it): which title memory views
//! show now ([`shown`], what makes it readable in place), and which other
//! addresses show the same bytes ([`aliases_of_block`], for the write
//! guards).

use crate::watch;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Mutex;
use std::sync::MutexGuard;
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::pagetable::AtomicPageBits;

struct Views {
    /// By address: bytes, the section's handle, the offset in it.
    views: BTreeMap<usize, (usize, usize, u64)>,
    /// By section bytes, one 64 KiB block at a time (section, offset): the
    /// addresses of the views' blocks that show them. The title maps the
    /// same physical pages at more than one address (Bink's video planes:
    /// once for the GPU, once 0x600000000 lower for its decoder), and the
    /// write guards must guard every address a block shows at
    /// ([`aliases_of_block`]).
    by_bytes: BTreeMap<(usize, u64), BTreeSet<usize>>,
}

static VIEWS: Mutex<Views> = Mutex::new(Views {
    views: BTreeMap::new(),
    by_bytes: BTreeMap::new(),
});

/// Lock-free 64 KiB page bitmap mirroring every mapped view when all active
/// views are 64 KiB-aligned (`UNALIGNED_VIEWS == 0`), so [`shown`] answers
/// without acquiring `VIEWS`.
static SHOWN_PAGES: AtomicPageBits = AtomicPageBits::new();
static UNALIGNED_VIEWS: AtomicUsize = AtomicUsize::new(0);

/// The unit of [`Views::by_bytes`]: the write guards' block.
const ALIAS_BLOCK: usize = 64 << 10;

fn mark_shown(location: usize, length: usize, add: bool) {
    if length == 0 {
        return;
    }
    let finish = location.saturating_add(length);
    if location.is_multiple_of(ALIAS_BLOCK)
        && length.is_multiple_of(ALIAS_BLOCK)
        && finish == location + length
        && AtomicPageBits::covers(location / ALIAS_BLOCK, finish / ALIAS_BLOCK)
    {
        let (first, latest) = (location / ALIAS_BLOCK, finish / ALIAS_BLOCK);
        if add {
            SHOWN_PAGES.set_range(first, latest);
        } else {
            SHOWN_PAGES.clear_range(first, latest);
        }
    } else if add {
        UNALIGNED_VIEWS.fetch_add(1, Ordering::Release);
    } else {
        UNALIGNED_VIEWS.fetch_sub(1, Ordering::Release);
    }
}

impl Views {
    /// Adds (or, with `add` false, removes) the blocks of the view at `at`
    /// to [`Views::by_bytes`]. Views not aligned to blocks are left out.
    fn index(
        &mut self,
        location: usize,
        (length, section, displacement): (usize, usize, u64),
        add: bool,
    ) {
        if location % ALIAS_BLOCK != 0 || displacement % ALIAS_BLOCK as u64 != 0 {
            return;
        }
        for this_index in 0..length / ALIAS_BLOCK {
            let lookup_key = (section, displacement + (this_index * ALIAS_BLOCK) as u64);
            let address = location + this_index * ALIAS_BLOCK;
            if add {
                self.by_bytes.entry(lookup_key).or_default().insert(address);
            } else if let Some(by_byte) = self.by_bytes.get_mut(&lookup_key) {
                by_byte.remove(&address);
                if by_byte.is_empty() {
                    self.by_bytes.remove(&lookup_key);
                }
            }
        }
    }
}

/// The other addresses (block starts) whose views show the same section
/// bytes as the block at `block` (a block start), if a view holds it.
pub(crate) fn aliases_of_block(block: usize) -> Vec<usize> {
    let views_result = views();
    let Some((&base, &(_, section, displacement))) = views_result
        .views
        .range(..=block)
        .next_back()
        .filter(|(second, w)| **second + w.0 > block)
    else {
        return Vec::new();
    };
    let lookup_key = (section, displacement + (block - base) as u64);
    views_result
        .by_bytes
        .get(&lookup_key)
        .map(|by_byte| {
            by_byte
                .iter()
                .copied()
                .filter(|&this_by_byte| this_by_byte != block)
                .collect()
        })
        .unwrap_or_default()
}

/// For each block of `[at, at + len)` (block starts, from the one `at`
/// lies in): the other addresses that show its bytes, as
/// [`aliases_of_block`] gives them, where they are fewer than `fewer_than`
/// (else none). One look at the views for the whole range: a view's blocks
/// follow one another, so the view a block lies in is looked up again only
/// past the end of the last one.
pub(crate) fn aliases_of_range(
    location: usize,
    length: usize,
    fewer_than: usize,
    mut each: impl FnMut(usize),
) {
    let views_result = views();
    let first = location / ALIAS_BLOCK;
    let finish = location.saturating_add(length).div_ceil(ALIAS_BLOCK);
    // The view the last block lay in: its base and (bytes, section, offset).
    let mut resource_view: Option<(usize, (usize, usize, u64))> = None;
    for block in (first..finish).map(|index| index * ALIAS_BLOCK) {
        if !resource_view.is_some_and(|(base, w)| base <= block && base + w.0 > block) {
            resource_view = views_result
                .views
                .range(..=block)
                .next_back()
                .filter(|(second, w)| **second + w.0 > block)
                .map(|(&second, &w)| (second, w));
        }
        let Some((base, (_, section, displacement))) = resource_view else {
            continue;
        };
        let Some(by_byte) = views_result
            .by_bytes
            .get(&(section, displacement + (block - base) as u64))
        else {
            continue;
        };
        if by_byte.len() - usize::from(by_byte.contains(&block)) < fewer_than {
            by_byte
                .iter()
                .copied()
                .filter(|&this_by_byte| this_by_byte != block)
                .for_each(&mut each);
        }
    }
}

fn views() -> MutexGuard<'static, Views> {
    VIEWS.lock().unwrap_or_else(|error| error.into_inner())
}

/// The runtime mapped `[at, at + len)` as a view of `section` from
/// `offset` on. Call after [`crate::title_memory_remapped`] of the range.
pub fn title_memory_view(location: usize, length: usize, section: usize, displacement: u64) {
    {
        let mut views_result = views();
        if let Some(previous) = views_result
            .views
            .insert(location, (length, section, displacement))
        {
            views_result.index(location, previous, false);
            mark_shown(location, previous.0, false);
        }
        views_result.index(location, (length, section, displacement), true);
        mark_shown(location, length, true);
    }
    // Writable from now on: guarded blocks at other addresses of these
    // bytes are noted written (`crate::watch`; not under our lock, which
    // the guards take after their own).
    watch::views_mapped(location, length);
}

/// What `[at, at + len)` showed is gone ([`crate::title_memory_remapped`]):
/// the views that touch it are forgotten (the runtime tells again those it
/// maps anew).
pub(crate) fn views_gone(location: usize, length: usize) {
    let mut views_result = views();
    if views_result.views.is_empty() {
        return;
    }
    let finish = location.saturating_add(length);
    let first = views_result
        .views
        .range(..=location)
        .next_back()
        .filter(|(base, resource_view)| *base + resource_view.0 > location)
        .map(|(base, _)| *base);
    let missing: Vec<usize> = first
        .into_iter()
        .chain(
            views_result
                .views
                .range(location.saturating_add(1)..finish)
                .map(|(base, _)| *base),
        )
        .collect();
    for base in missing {
        if let Some(resource_view) = views_result.views.remove(&base) {
            views_result.index(base, resource_view, false);
            mark_shown(base, resource_view.0, false);
        }
    }
}

/// Whether views the runtime mapped show every byte of `[at, at + len)`
/// now (`crate::safecopy::read`: what makes a step's source readable
/// in place). Holds only while the caller excludes changes of the mapping
/// over the range (`crate::watch::title_memory_reading_now`).
pub(crate) fn shown(location: usize, length: usize) -> bool {
    let finish = location.saturating_add(length.max(1));
    let first = location / ALIAS_BLOCK;
    let latest = finish.div_ceil(ALIAS_BLOCK);
    if UNALIGNED_VIEWS.load(Ordering::Acquire) == 0 && AtomicPageBits::covers(first, latest) {
        return SHOWN_PAGES.all_set(first, latest);
    }
    let views_result = views();
    let Some((&base, &(raw_bytes, ..))) = views_result
        .views
        .range(..=location)
        .next_back()
        .filter(|(base, resource_view)| *base + resource_view.0 > location)
    else {
        return false;
    };
    let mut reached = base + raw_bytes;
    while reached < finish {
        let Some(&(raw_bytes, ..)) = views_result.views.get(&reached) else {
            return false;
        };
        reached += raw_bytes;
    }
    true
}

/// Views covering `[at, at + len)` in address order as `(section_handle,
/// section_offset, title_addr, bytes)`, merging adjacent runs of the same
/// section. Returns `false` if any byte is uncovered.
pub(crate) fn runs(
    location: usize,
    length: usize,
    output: &mut Vec<(usize, u64, usize, usize)>,
) -> bool {
    output.clear();
    let views_result = views();
    let finish = location.saturating_add(length);
    let mut this_location = location;
    while this_location < finish {
        let Some((&base, &(raw_bytes, section, displacement))) = views_result
            .views
            .range(..=this_location)
            .next_back()
            .filter(|(base, resource_view)| *base + resource_view.0 > this_location)
        else {
            return false;
        };
        let second = finish.min(base + raw_bytes);
        let off = displacement + (this_location - base) as u64;
        match output.last_mut() {
            Some(latest) if latest.0 == section && latest.1 + latest.3 as u64 == off => {
                latest.3 += second - this_location
            }
            _ => output.push((section, off, this_location, second - this_location)),
        }
        this_location = second;
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn map(location: usize, length: usize, section: usize, displacement: u64) {
        let mut views_result = views();
        if let Some(previous) = views_result
            .views
            .insert(location, (length, section, displacement))
        {
            views_result.index(location, previous, false);
            mark_shown(location, previous.0, false);
        }
        views_result.index(location, (length, section, displacement), true);
        mark_shown(location, length, true);
    }

    fn by_block(location: usize, length: usize, fewer_than: usize) -> Vec<usize> {
        (location / ALIAS_BLOCK..(location + length).div_ceil(ALIAS_BLOCK))
            .flat_map(|index| {
                let aliases = aliases_of_block(index * ALIAS_BLOCK);
                if aliases.len() < fewer_than {
                    aliases
                } else {
                    Vec::new()
                }
            })
            .collect()
    }

    fn by_range(location: usize, length: usize, fewer_than: usize) -> Vec<usize> {
        let mut output = Vec::new();
        aliases_of_range(location, length, fewer_than, |a| output.push(a));
        output
    }

    #[test]
    fn a_range_gives_what_its_blocks_give() {
        let (section, base) = (0x5ec7_1001, 0x7400_0000_0000);
        let alias_block = ALIAS_BLOCK;
        map(base, 8 * alias_block, section, 0);
        map(
            base + 16 * alias_block,
            8 * alias_block,
            section,
            4 * alias_block as u64,
        );
        map(
            base + 30 * alias_block + 0x1000,
            2 * alias_block,
            section,
            0,
        );
        for index in 0..5 {
            map(
                base + (40 + index) * alias_block,
                alias_block,
                section,
                2 * alias_block as u64,
            );
        }
        for (location, length) in [
            (base, 8 * alias_block),
            (base + 16 * alias_block, 8 * alias_block),
            (base + 4 * alias_block + 0x10, 20 * alias_block),
            (base, 46 * alias_block),
            (base + 29 * alias_block, 3 * alias_block),
        ] {
            for fewer_than in [5, 6, 64] {
                assert_eq!(
                    by_range(location, length, fewer_than),
                    by_block(location, length, fewer_than),
                    "at {location:#x} len {length:#x} under {fewer_than}"
                );
            }
        }
        assert_eq!(
            by_range(base + 16 * alias_block, 4 * alias_block, 64),
            (4..8)
                .map(|index| base + index * alias_block)
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn a_range_no_view_holds_has_no_aliases() {
        assert!(by_range(0x7500_0000_0000, 8 * ALIAS_BLOCK, 64).is_empty());
    }

    #[test]
    fn shown_matches_aligned_contiguous_views_and_views_gone() {
        let (section, base) = (0x5ec7_1003, 0x7300_0000_0000);
        let alias_block = ALIAS_BLOCK;
        map(base, 4 * alias_block, section, 0);
        map(
            base + 4 * alias_block,
            4 * alias_block,
            section,
            4 * alias_block as u64,
        );
        assert!(shown(base, 8 * alias_block));
        assert!(shown(base + 123, 8 * alias_block - 200));
        assert!(!shown(base, 8 * alias_block + 1));
        assert!(!shown(base - 1, alias_block));
        views_gone(base + 4 * alias_block, 4 * alias_block);
        assert!(shown(base, 4 * alias_block));
        assert!(!shown(base, 4 * alias_block + 1));
        views_gone(base, 4 * alias_block);
        assert!(!shown(base, alias_block));
    }
}
