//! The vehicles' two-layer GPU buffer pool ("standard_vehicle_2lyr_compute",
//! `velo_game::hooks::VehFreeList`): its list walks capped, opt-in.
//!
//! Runs play-20261205-154606 and play-20261206-183355 froze for good: a
//! title job thread walked the pool's free list in `sub_142626830` (first
//! fit) at full CPU for 22 s with the same registers, holding the title
//! lock at title+0x76B8E70, until the title's 30 s watchdog ended the
//! process. The walk's only ways out are "found" and the sentinel, so the
//! free list held a loop that missed the sentinel. Its twin
//! `sub_142626930` (last fit, backward) and the backward walk of the
//! address list in the free path `sub_140AD5100` have the same shape.
//!
//! - `VELO_VEH_FREELIST_GUARD` (on by default; `0` turns it off): the three
//!   functions are detoured. Before
//!   the title's own walk, the same walk is made here, at most once over
//!   each node (the pool's node count, `dword_14908F01C`). If it ends as the
//!   title's would, the title's function runs as it was. If it comes back
//!   to a node, or would read a node past the table, the title's function
//!   is not run: the allocs return 0, the title's own "no room" (their
//!   callers `sub_140BC0530` / `sub_140BC0670` try once more and leave the
//!   vehicle's record without that buffer, `+12` / `+14` zero, which
//!   `sub_140BC0750` and `sub_14082C970` take as "nothing to draw with"),
//!   and the free returns without freeing (its callers ignore its result;
//!   the block stays taken). A warning says so with the loop's nodes, the
//!   first time and then at 2, 4, 8, ... times; the node table and the
//!   pool's globals go to `stalls.log` in `VELO_DATA_DIR` (the run's
//!   `velo-stalls.log`), once a run. The same holds for the links the
//!   title uses at the node its walk stopped on (the block an alloc found,
//!   the next block of a free that merges both neighbours): each must name
//!   a node of the table. And for the free's search for an unused
//!   free-block node: if it would find none and stop on the head (an
//!   `int3` at title+0xAD52AB) or past the table, the free is not run.
//!   The guard also says when an alloc is asked for an owner node that is
//!   still linked (see below): the first 20 times a run with the thread,
//!   the owner's record (`+12`/`+14` sizes, `+24` reference count, `+36`
//!   handle count) and the title's frames on the stack, then their count
//!   at powers of two; a dump of its own the first time.
//! - `VELO_VEH_REALLOC_FREE` (implies the guard; unset, it follows the
//!   guard, so on by default): an alloc for an owner node that is still
//!   linked frees it first (through the guarded free), and returns "no
//!   room" if that free is refused.
//!
//! Why the second switch: `sub_140BC0380` grows a record's block in three
//! steps, each under the lock on its own: an unlocked size check, the free
//! (`sub_140BC04D0`, which does nothing when the record's size word is
//! already 0), then the alloc (`sub_140BC0530`, which zeroes that word and
//! links the owner node in again without asking whether it is still
//! linked). Two job threads on the same record can run them as A free,
//! B free (nothing), A alloc, B alloc: the owner node is then linked twice
//! in the address list. A model of the title's alloc and free (this
//! module's tests) never corrupts the lists without such a double alloc,
//! and with them it reaches free-list loops and endless free walks; with
//! the free-first rule it stays sound. That race is not seen in a run yet:
//! the guard's "still linked" line is what would show it.
//!
//! `vehlock.rs` (`VELO_VEH_LOCK`, on by default) closes the race itself:
//! `sub_140BC0380` runs whole under the pool's lock, so the model's grows
//! never interleave (`grows_under_the_lock_keep_the_lists_sound` below).
//! The guard stays, on by default, as the check that it worked and a
//! backstop for any other path; its walks run inside that lock as before.
//!
//! Every writer of the lists holds the title lock (title+0x76B8E70) and so
//! do the callers of all three functions, so the walk made here reads the
//! lists as the title's own will. With neither switch on nothing is placed.

use crate::vehlock;
use std::env;
use std::fmt::Write as _;
use std::fs::OpenOptions;
use std::mem;
use std::path::Path;
use std::slice;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use velo_game::hooks;

/// Bytes of one node.
const NODE: usize = 20;
/// A link that names no node.
const NONE: u16 = 0xFFFF;
/// Nodes the log line names, at most.
const NAMED: usize = 16;

/// One node of the table: `{u16 addr_next, u16 addr_prev, u16 free_next,
/// u16 free_prev, u32 offset, u32 size, u16, u16}`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Node {
    addr_next: u16,
    addr_prev: u16,
    free_next: u16,
    free_prev: u16,
    offset: u32,
    size: u32,
    tail: u32,
}

impl Node {
    fn read(raw_bytes: &[u8]) -> Self {
        let u16_at =
            |location: usize| u16::from_le_bytes([raw_bytes[location], raw_bytes[location + 1]]);
        let u32_at = |location: usize| {
            u32::from_le_bytes(raw_bytes[location..location + 4].try_into().unwrap())
        };
        Self {
            addr_next: u16_at(0),
            addr_prev: u16_at(2),
            free_next: u16_at(4),
            free_prev: u16_at(6),
            offset: u32_at(8),
            size: u32_at(12),
            tail: u32_at(16),
        }
    }

    /// Not in either list: what `sub_140AD5100` returns early on (size 0,
    /// every link none), and what an unused node is.
    fn unlinked(&self) -> bool {
        self.size == 0
            && [
                self.addr_next,
                self.addr_prev,
                self.free_next,
                self.free_prev,
            ] == [NONE; 4]
    }

    fn text(&self, index: u16) -> String {
        format!(
            "{index}: offset={} size={} addr={}<>{} free={}<>{}",
            self.offset,
            self.size,
            link(self.addr_prev),
            link(self.addr_next),
            link(self.free_prev),
            link(self.free_next)
        )
    }
}

fn link(location: u16) -> String {
    if location == NONE {
        "-".to_owned()
    } else {
        location.to_string()
    }
}

/// The pool as the title's globals give it, read under its lock.
#[derive(Debug, Clone, Copy)]
struct Pool<'a> {
    nodes: &'a [u8],
    first_free: u16,
    head: u16,
    sentinel: u16,
}

impl Pool<'_> {
    fn count(&self) -> usize {
        self.nodes.len() / NODE
    }

    fn node(&self, location: u16) -> Option<Node> {
        let location = usize::from(location);
        (location < self.count())
            .then(|| Node::read(&self.nodes[location * NODE..(location + 1) * NODE]))
    }

    /// A free-block node (`sub_140AD52D0`).
    fn is_free(&self, location: u16) -> bool {
        location >= self.first_free && location != self.head && location != self.sentinel
    }
}

/// What a walk does at a node.
enum Step {
    /// The title's walk ends here.
    Stop,
    /// It goes on to this node.
    Next(u16),
}

/// How a walk the title is about to make would go.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Walk {
    /// It ends (or is not made).
    Ends,
    /// It comes back to a node: `path` from its start, the loop from
    /// `path[from]` on.
    Loops { path: Vec<u16>, from: usize },
    /// It would read node `index` (past the table, or not one a walk may
    /// end on) after `after` (`None`: the first read). Also a link the
    /// title uses at the node its walk stopped on (`after`) that names no
    /// node of the table.
    Off { index: u16, after: Option<u16> },
    /// The free's search for an unused free-block node finds none and stops
    /// on node `at`: the head (the title's `int3` at title+0xAD52AB), the
    /// sentinel, or past the table.
    NoSpare { at: u16 },
}

/// The walk from `start`, as `step` goes at each node, made at most once
/// over each node (no allocation unless it does not end): `Ok` with the
/// node it stops on.
fn walk(pool: &Pool, begin: u16, step: impl Fn(&Node) -> Step) -> Result<(u16, Node), Walk> {
    let mut location = begin;
    let mut previous = None;
    for _ in 0..=pool.count() {
        let Some(node) = pool.node(location) else {
            return Err(Walk::Off {
                index: location,
                after: previous,
            });
        };
        match step(&node) {
            Step::Stop => return Ok((location, node)),
            Step::Next(following) => {
                previous = Some(location);
                location = following;
            }
        }
    }
    // More steps than nodes: it came back to one. Again, keeping the path.
    let mut visited = vec![usize::MAX; pool.count()];
    let mut file_path = Vec::new();
    let mut location = begin;
    loop {
        let i = usize::from(location);
        if visited[i] != usize::MAX {
            return Err(Walk::Loops {
                from: visited[i],
                path: file_path,
            });
        }
        visited[i] = file_path.len();
        file_path.push(location);
        match pool.node(location).map(|item| step(&item)) {
            Some(Step::Next(following)) if usize::from(following) < pool.count() => {
                location = following
            }
            // Not reached: the first walk did not end.
            _ => return Err(Walk::Ends),
        }
    }
}

/// The links the title uses at node `at`, where its walk stopped, each
/// one a node of the table, or the first that is not. The title loads
/// them sign-extended and indexes with their low 32 bits, so 0xFFFF lands
/// about 80 GB past the table.
fn links_in(pool: &Pool, location: u16, links: &[u16]) -> Walk {
    match links.iter().find(|&&link| pool.node(link).is_none()) {
        Some(&index) => Walk::Off {
            index,
            after: Some(location),
        },
        None => Walk::Ends,
    }
}

/// `sub_142626830(owner, size)`'s walk: from the head's `free_next`, the
/// first block of `size` or more, or the sentinel. The loop compares the
/// sign-extended link with the zero-extended sentinel; the first test is
/// of 16 bits. On the block found the title links the owner in before it
/// (the block's `addr_prev`, 0x1426268A5) and, on an exact fit, takes the
/// block out of both lists (its `addr_next`, 0x1426268BF, and its free
/// links in `sub_1426268F0`).
fn first_fit(pool: &Pool, size: u32) -> Walk {
    let Some(head) = pool.node(pool.head) else {
        return Walk::Off {
            index: pool.head,
            after: None,
        };
    };
    if head.free_next == pool.sentinel {
        return Walk::Ends;
    }
    let sentinel = u32::from(pool.sentinel);
    let located = walk(pool, head.free_next, |n| {
        if n.size >= size || n.free_next as i16 as i32 as u32 == sentinel {
            Step::Stop
        } else {
            Step::Next(n.free_next)
        }
    });
    match located {
        Ok((location, n)) if n.size == size => links_in(
            pool,
            location,
            &[n.addr_prev, n.addr_next, n.free_prev, n.free_next],
        ),
        Ok((location, n)) if n.size > size => links_in(pool, location, &[n.addr_prev]),
        Ok(_) => Walk::Ends,
        Err(error) => error,
    }
}

/// `sub_142626930(owner, size)`'s walk: from the sentinel's `free_prev`
/// back to the head, the last block of `size` or more. On the block found
/// the title links the owner in after it (the block's `addr_next`,
/// 0x1426269A3) and, on an exact fit, takes the block out of both lists
/// (its `addr_prev`, 0x1426269B9, and its free links in `sub_1426268F0`).
fn last_fit(pool: &Pool, size: u32) -> Walk {
    let Some(sentinel) = pool.node(pool.sentinel) else {
        return Walk::Off {
            index: pool.sentinel,
            after: None,
        };
    };
    if sentinel.free_prev == pool.head {
        return Walk::Ends;
    }
    let head = u32::from(pool.head);
    let located = walk(pool, sentinel.free_prev, |n| {
        if n.size >= size || n.free_prev as i16 as i32 as u32 == head {
            Step::Stop
        } else {
            Step::Next(n.free_prev)
        }
    });
    match located {
        Ok((location, n)) if n.size == size => links_in(
            pool,
            location,
            &[n.addr_next, n.addr_prev, n.free_prev, n.free_next],
        ),
        Ok((location, n)) if n.size > size => links_in(pool, location, &[n.addr_next]),
        Ok(_) => Walk::Ends,
        Err(error) => error,
    }
}

/// The free-block node `sub_140AD5100` takes for the block it frees when
/// neither neighbour is free: the first of size 0 from the first
/// free-block node on (0x140AD51B0; the search does not skip the head or
/// the sentinel), else where the search ends.
fn spare(pool: &Pool) -> u16 {
    let first = usize::from(pool.first_free);
    (first..pool.count())
        .find(|&index| pool.node(index as u16).is_some_and(|value| value.size == 0))
        .unwrap_or(pool.count().max(first)) as u16
}

/// `sub_140AD5100(owner)`'s walk: none if the node is not linked or an
/// address neighbour is a free block (it merges instead; with both free,
/// the second merge, `sub_140AD52F0` at 0x140AD532D, takes the next
/// block's `addr_next` and `free_next`); else an unused free-block node
/// for the block ([`spare`]), then a walk from its `addr_prev` back past
/// owner nodes to the free block or the head the new block is linked in
/// after. The walk in the title reads the lists after the new block took
/// the owner's place; it goes the same way except that it stops at the
/// new block where this one would go on through the owner, so this one
/// ending means the title's does.
fn free_walk(pool: &Pool, holder: u16) -> Walk {
    let Some(node) = pool.node(holder) else {
        return Walk::Off {
            index: holder,
            after: None,
        };
    };
    if node.unlinked() {
        return Walk::Ends;
    }
    for neighbour in [node.addr_prev, node.addr_next] {
        if pool.node(neighbour).is_none() {
            return Walk::Off {
                index: neighbour,
                after: Some(holder),
            };
        }
    }
    match (pool.is_free(node.addr_prev), pool.is_free(node.addr_next)) {
        (true, true) => {
            let following = pool.node(node.addr_next).expect("looked at above");
            return links_in(
                pool,
                node.addr_next,
                &[following.addr_next, following.free_next],
            );
        }
        (true, false) | (false, true) => return Walk::Ends,
        (false, false) => {}
    }
    let location = spare(pool);
    if pool.node(location).is_none() || location == pool.head || location == pool.sentinel {
        return Walk::NoSpare { at: location };
    }
    // The node the walk ends on, and the one before it.
    let mut finish = (node.addr_prev, holder);
    if node.addr_prev < pool.first_free {
        let first_free = pool.first_free;
        let located = walk(pool, node.addr_prev, |n| {
            if n.addr_prev >= first_free {
                Step::Stop
            } else {
                Step::Next(n.addr_prev)
            }
        });
        match located {
            Ok((location, n)) => finish = (n.addr_prev, location),
            Err(error) => return error,
        }
    }
    // It ends on a free block or the head, whose free_next is a node.
    let (location, later) = finish;
    match pool.node(location) {
        Some(n) if location != pool.sentinel && pool.node(n.free_next).is_some() => Walk::Ends,
        _ => Walk::Off {
            index: location,
            after: Some(later),
        },
    }
}

/// Nodes two or more others name as their next in a list: `(node, by)`,
/// at most [`NAMED`]. In a sound pool there are none.
fn named_twice(pool: &Pool, following: impl Fn(&Node) -> u16) -> Vec<(u16, Vec<u16>)> {
    let mut by: Vec<Vec<u16>> = vec![Vec::new(); pool.count()];
    for index in 0..pool.count() {
        let node_result = pool.node(index as u16).unwrap();
        let destination = following(&node_result);
        if !node_result.unlinked() && usize::from(destination) < pool.count() {
            by[usize::from(destination)].push(index as u16);
        }
    }
    by.into_iter()
        .enumerate()
        .filter(|(_, by)| by.len() > 1)
        .map(|(index, by)| (index as u16, by))
        .take(NAMED)
        .collect()
}

/// The log line's account of a walk that does not end.
fn describe(pool: &Pool, located: &Walk) -> String {
    match located {
        Walk::Ends => "it ends".to_owned(),
        Walk::Loops {
            path: file_path,
            from: origin,
        } => {
            let cycle = &file_path[*origin..];
            let named: Vec<String> = cycle
                .iter()
                .take(NAMED)
                .map(|&this_cycle| pool.node(this_cycle).unwrap().text(this_cycle))
                .collect();
            format!(
                "it comes back to node {} after {} steps: a loop of {} nodes{} [{}]",
                cycle[0],
                file_path.len(),
                cycle.len(),
                if cycle.len() > NAMED {
                    format!(", the first {NAMED}")
                } else {
                    String::new()
                },
                named.join("; ")
            )
        }
        Walk::Off {
            index,
            after: later,
        } => match later {
            Some(this_later) => format!(
                "it would read node {} (of {}) after node {}",
                link(*index),
                pool.count(),
                pool.node(*this_later)
                    .map_or_else(|| this_later.to_string(), |value| value.text(*this_later))
            ),
            None => format!(
                "it would start at node {} (of {})",
                link(*index),
                pool.count()
            ),
        },
        Walk::NoSpare { at: location } => format!(
            "no unused free-block node for the freed block: the title's search for one stops on node {} (of {}), {}",
            link(*location),
            pool.count(),
            if *location == pool.head {
                "the head, where the title stops on an int3 (title+0xAD52AB)"
            } else if *location == pool.sentinel {
                "the sentinel"
            } else {
                "past the table"
            }
        ),
    }
}

/// The node table and the pool's globals, as text for `stalls.log`.
/// Unused nodes are counted, not listed.
fn dump_text(reason: &str, header_image_offset: usize, header: &[u8], pool: &Pool) -> String {
    let mut contents = format!(
        "veh pool dump (VELO_VEH_FREELIST_GUARD): {reason}\n  globals at title+{header_image_offset:#x}: {}\n  \
         nodes={} first_free={} head={} sentinel={}\n",
        header
            .iter()
            .map(|this_header| format!("{this_header:02x}"))
            .collect::<String>(),
        pool.count(),
        pool.first_free,
        pool.head,
        pool.sentinel
    );
    for (subject, list) in [
        ("addr_next", named_twice(pool, |n| n.addr_next)),
        ("free_next", named_twice(pool, |n| n.free_next)),
    ] {
        for (node, by) in list {
            let _ = writeln!(contents, "  node {node} is the {subject} of {by:?}");
        }
    }
    let _ = writeln!(
        contents,
        "  node addr_next addr_prev free_next free_prev offset size tail"
    );
    let mut unused = 0;
    for index in 0..pool.count() {
        let node_result = pool.node(index as u16).unwrap();
        if node_result.unlinked() && node_result.offset == 0 && node_result.tail == 0 {
            unused += 1;
            continue;
        }
        let _ = writeln!(
            contents,
            "  {index} {} {} {} {} {} {} {:#x}",
            link(node_result.addr_next),
            link(node_result.addr_prev),
            link(node_result.free_next),
            link(node_result.free_prev),
            node_result.offset,
            node_result.size,
            node_result.tail
        );
    }
    let _ = writeln!(
        contents,
        "  ({unused} unused nodes not listed: size 0, every link none, offset 0)"
    );
    contents
}

/// Whether a switch is on: `1`, `on`, `true` or `yes` is on; `0`, `off`,
/// `false`, `no` or an empty value is off; unset or anything else is
/// `default`.
pub(crate) fn on(value: Option<&str>, default: bool) -> bool {
    match value
        .map(|this_value| this_value.trim().to_ascii_lowercase())
        .as_deref()
    {
        Some("1" | "on" | "true" | "yes") => true,
        Some("" | "0" | "off" | "false" | "no") => false,
        _ => default,
    }
}

/// The two switches' values (`VELO_VEH_FREELIST_GUARD`,
/// `VELO_VEH_REALLOC_FREE`) as `(guard, realloc_free)`: the guard is on by
/// default, and the free-first rule follows the guard unless it is set.
fn switches(lock_guard: Option<&str>, realloc_free: Option<&str>) -> (bool, bool) {
    let lock_guard = on(lock_guard, true);
    (lock_guard, on(realloc_free, lock_guard))
}

/// Whether to say a count's line: the first, then at powers of two.
fn say(total: u64) -> bool {
    total.is_power_of_two()
}

/// "Still linked" lines said in full a run; after them, their count at
/// powers of two.
const LINKED_FULL: u64 = 20;
/// Title frames a "still linked" line names, at most.
const CHAIN: usize = 8;

/// What to say for the `count`th "still linked" alloc of a run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Line {
    /// The line with the probe's detail.
    Full,
    /// Only the count.
    Count,
    /// Nothing.
    Quiet,
}

fn linked_line(total: u64) -> Line {
    if (1..=LINKED_FULL).contains(&total) {
        Line::Full
    } else if say(total) {
        Line::Count
    } else {
        Line::Quiet
    }
}

/// The record that owns node `owner`, of `records` (record `i` owns nodes
/// `i` and `i + records`): its index and whether the node is its second
/// buffer's.
fn record_of(holder: u16, records: u32) -> Option<(u32, bool)> {
    let holder = u32::from(holder);
    if holder < records {
        Some((holder, false))
    } else if holder < records.saturating_mul(2) {
        Some((holder - records, true))
    } else {
        None
    }
}

/// Bytes of one record.
const RECORD: usize = 48;

/// The fields of a record (`qword_14908EFF0`, 48 bytes each) the "still
/// linked" line gives.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Record {
    /// +0, +2: its two owner nodes.
    nodes: [u16; 2],
    /// +12, +14: its two buffers' sizes (`sub_140BC0530` zeroes the first
    /// before its alloc, `sub_140BC0670` the second).
    sizes: [u16; 2],
    /// +24: the reference count (u8).
    refs: u8,
    /// +36: entity handles in its list.
    handles: u32,
}

impl Record {
    fn read(raw_bytes: &[u8; RECORD]) -> Self {
        let u16_at =
            |location: usize| u16::from_le_bytes([raw_bytes[location], raw_bytes[location + 1]]);
        Self {
            nodes: [u16_at(0), u16_at(2)],
            sizes: [u16_at(12), u16_at(14)],
            refs: raw_bytes[24],
            handles: u32::from_le_bytes(raw_bytes[36..40].try_into().unwrap()),
        }
    }

    fn text(&self, index: u32, second: bool) -> String {
        format!(
            "record {index} ({} buffer): nodes {}/{} sizes {}/{} refs {} handles {}",
            if second { "second" } else { "first" },
            self.nodes[0],
            self.nodes[1],
            self.sizes[0],
            self.sizes[1],
            self.refs,
            self.handles
        )
    }
}

/// The calling thread, and the title's frames above us.
#[cfg(windows)]
mod host {
    use std::ffi::c_void;
    use std::ptr;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentThreadId() -> u32;
        fn RtlCaptureStackBackTrace(
            skip: u32,
            count: u32,
            frames: *mut *mut c_void,
            hash: *mut u32,
        ) -> u16;
    }

    pub(super) fn thread() -> u32 {
        // SAFETY: no arguments.
        unsafe { GetCurrentThreadId() }
    }

    /// The return addresses on this thread's stack that lie in the title
    /// (`base`, `size` bytes), nearest first, as offsets in it.
    pub(super) fn title_chain(base: usize, size: usize) -> Vec<usize> {
        let mut frames = [ptr::null_mut(); 32];
        // SAFETY: room for the frames asked for.
        let n = unsafe {
            RtlCaptureStackBackTrace(0, frames.len() as u32, frames.as_mut_ptr(), ptr::null_mut())
        };
        frames[..usize::from(n)]
            .iter()
            .map(|&frame| frame as usize)
            .filter(|&item| item >= base && item - base < size)
            .map(|item| item - base)
            .take(super::CHAIN)
            .collect()
    }
}

#[cfg(not(windows))]
mod host {
    pub(super) fn thread() -> u32 {
        0
    }

    pub(super) fn title_chain(_base: usize, _size: usize) -> Vec<usize> {
        Vec::new()
    }
}

fn chain_text(chain: &[usize]) -> String {
    if chain.is_empty() {
        return "none".to_owned();
    }
    chain
        .iter()
        .map(|this_chain| format!("title+{this_chain:#x}"))
        .collect::<Vec<_>>()
        .join(" < ")
}

/// Where the pool's globals are in the image, and the switches.
struct Places {
    base: usize,
    image_size: usize,
    records: usize,
    record_count: usize,
    count: usize,
    table: usize,
    first_free: usize,
    head: usize,
    sentinel: usize,
    header: usize,
    header_len: usize,
    realloc_free: bool,
}

static PLACES: OnceLock<Places> = OnceLock::new();
/// The three functions as they were.
static FIRST_FIT: AtomicUsize = AtomicUsize::new(0);
static LAST_FIT: AtomicUsize = AtomicUsize::new(0);
static FREE: AtomicUsize = AtomicUsize::new(0);
/// Walks refused, allocs for a linked owner, and the dumps written.
static REFUSED: AtomicU64 = AtomicU64::new(0);
static LINKED: AtomicU64 = AtomicU64::new(0);
static DUMPED_LOOP: AtomicBool = AtomicBool::new(false);
static DUMPED_LINKED: AtomicBool = AtomicBool::new(false);

/// Runs `f` with the pool as the title's globals give it now; `None` before
/// the title made it.
///
/// # Safety
/// Called under the pool's lock (title+0x76B8E70), by a caller of one of
/// the three functions.
unsafe fn with_pool<T>(places: &Places, callback: impl FnOnce(&Pool, &[u8]) -> T) -> Option<T> {
    // SAFETY: the title's globals in its mapped image; the lock is held, so
    // nothing writes them meanwhile.
    unsafe {
        let total = ((places.base + places.count) as *const u32).read() as usize;
        let table = ((places.base + places.table) as *const usize).read();
        if table == 0 || total == 0 || total > usize::from(u16::MAX) {
            return None;
        }
        let pool = Pool {
            nodes: slice::from_raw_parts(table as *const u8, total * NODE),
            first_free: ((places.base + places.first_free) as *const u16).read(),
            head: ((places.base + places.head) as *const u16).read(),
            sentinel: ((places.base + places.sentinel) as *const u16).read(),
        };
        let header = slice::from_raw_parts(
            (places.base + places.header) as *const u8,
            places.header_len,
        );
        Some(callback(&pool, header))
    }
}

/// The record that owns node `owner`, as the title's globals give it now;
/// `None` before the title made the records, or for a node no record owns.
///
/// # Safety
/// As [`with_pool`].
unsafe fn record(places: &Places, holder: u16) -> Option<(u32, bool, Record)> {
    // SAFETY: the title's globals in its mapped image; the record is in the
    // table the title made for `records` of them.
    unsafe {
        let records = ((places.base + places.record_count) as *const u32).read();
        let (index, second) = record_of(holder, records)?;
        let table = ((places.base + places.records) as *const usize).read();
        if table == 0 {
            return None;
        }
        let raw_bytes = ((table + RECORD * index as usize) as *const [u8; RECORD]).read_unaligned();
        Some((index, second, Record::read(&raw_bytes)))
    }
}

/// Appends `text` to `stalls.log` in `VELO_DATA_DIR` (the runner copies it
/// into the run as `velo-stalls.log`), as velo-gpu's stall reports do.
fn to_stalls_log(contents: &str) {
    use std::io::Write;
    let Some(folder) = env::var_os("VELO_DATA_DIR") else {
        tracing::warn!("veh pool: no VELO_DATA_DIR, so no dump");
        return;
    };
    let path = Path::new(&folder).join("stalls.log");
    match OpenOptions::new().create(true).append(true).open(&path) {
        Ok(mut file) => {
            let _ = file.write_all(contents.as_bytes());
            tracing::warn!(
                "veh pool: the node table and the pool's globals are in {} (velo-stalls.log in the run)",
                path.display()
            );
        }
        Err(e) => tracing::warn!("veh pool: no dump: {}: {e}", path.display()),
    }
}

/// A walk that would not end: said, dumped once, counted.
fn refused(what: &str, pool: &Pool, header: &[u8], places: &Places, located: &Walk) {
    let count = REFUSED.fetch_add(1, Ordering::Relaxed) + 1;
    let account = describe(pool, located);
    if say(count) {
        tracing::warn!(
            "veh pool: {what}: {account}; not run, the title gets its own \"no room\" (or the block stays taken) \
             (VELO_VEH_FREELIST_GUARD; {count} walks refused this run)"
        );
    }
    if !DUMPED_LOOP.swap(true, Ordering::Relaxed) {
        to_stalls_log(&dump_text(
            &format!("{what}: {account}"),
            places.header,
            header,
            pool,
        ));
    }
}

/// The guarded free: `Ok` when the title's free ran (or had nothing to do),
/// `Err` when its walk would not have ended and it did not run.
///
/// # Safety
/// As [`with_pool`].
unsafe fn free_checked(places: &Places, holder: u64) -> Result<u64, ()> {
    // SAFETY: by contract.
    let refuse = unsafe {
        with_pool(places, |pool, header| {
            let located = free_walk(pool, holder as u16);
            let refuse = located != Walk::Ends;
            if refuse {
                refused(
                    &format!("the free of owner node {} (sub_140AD5100)", holder as u16),
                    pool,
                    header,
                    places,
                    &located,
                );
            }
            refuse
        })
    };
    if refuse == Some(true) {
        return Err(());
    }
    // SAFETY: the function as it was, with its own argument.
    let initial: extern "system" fn(u64) -> u64 =
        unsafe { mem::transmute(FREE.load(Ordering::Acquire)) };
    Ok(initial(holder))
}

/// In place of `sub_140AD5100(owner)`.
extern "system" fn freed(holder: u64) -> u64 {
    let place = PLACES.get().expect("placed after the places");
    // SAFETY: the title's callers hold the lock.
    vehlock::held(|| unsafe { free_checked(place, holder) }.unwrap_or(0))
}

/// An alloc (first or last fit): the owner's state looked at, then the
/// walk; the title's function runs if it would end.
fn alloc(
    initial: &AtomicUsize,
    which: &str,
    owner: u64,
    size: u64,
    walk_of: fn(&Pool, u32) -> Walk,
) -> u64 {
    let place = PLACES.get().expect("placed after the places");
    let index = owner as u16;
    // SAFETY: the title's callers hold the lock.
    let linked = unsafe {
        with_pool(place, |pool, header| {
            pool.node(index)
                .filter(|item| !item.unlinked())
                .map(|item| (item, header.to_vec()))
        })
    }
    .flatten();
    if let Some((node, header)) = linked {
        let count = LINKED.fetch_add(1, Ordering::Relaxed) + 1;
        let text_line = linked_line(count);
        let probe = if text_line == Line::Full {
            // SAFETY: as above.
            let owner_record = unsafe { record(place, index) }.map_or_else(
                || "no record".to_owned(),
                |(i, second, r)| r.text(i, second),
            );
            format!(
                "; thread {}, {owner_record}, title chain {}",
                host::thread(),
                chain_text(&host::title_chain(place.base, place.image_size))
            )
        } else {
            String::new()
        };
        let what = format!(
            "an alloc ({which}) of {size} for owner node {} that is still linked, never freed ({count} this run{probe})",
            node.text(index)
        );
        let then = if place.realloc_free {
            "it is freed first (VELO_VEH_REALLOC_FREE)"
        } else {
            "linking it again breaks the pool's lists (VELO_VEH_REALLOC_FREE=1 frees it first)"
        };
        match text_line {
            Line::Full if count == LINKED_FULL => tracing::warn!(
                "veh pool: {what}: {then} (VELO_VEH_FREELIST_GUARD; the next ones are counted, not said)"
            ),
            Line::Full => tracing::warn!("veh pool: {what}: {then} (VELO_VEH_FREELIST_GUARD)"),
            Line::Count => tracing::warn!(
                "veh pool: {count} allocs for a still-linked owner node this run, the first {LINKED_FULL} said in \
                 full: {then} (VELO_VEH_FREELIST_GUARD)"
            ),
            Line::Quiet => {}
        }
        if !DUMPED_LINKED.swap(true, Ordering::Relaxed) {
            // SAFETY: as above.
            unsafe {
                with_pool(place, |pool, _| {
                    to_stalls_log(&dump_text(&what, place.header, &header, pool))
                })
            };
        }
        if place.realloc_free {
            // SAFETY: as above.
            if unsafe { free_checked(place, owner) }.is_err() {
                return 0;
            }
        }
    }
    // SAFETY: as above.
    let refuse = unsafe {
        with_pool(place, |pool, header| {
            let located = walk_of(pool, size as u32);
            let refuse = located != Walk::Ends;
            if refuse {
                refused(
                    &format!(
                        "the alloc ({which}) of {} for owner node {index}",
                        size as u32
                    ),
                    pool,
                    header,
                    place,
                    &located,
                );
            }
            refuse
        })
    };
    if refuse == Some(true) {
        return 0;
    }
    // SAFETY: the function as it was, with its own arguments.
    let initial: extern "system" fn(u64, u64) -> u64 =
        unsafe { mem::transmute(initial.load(Ordering::Acquire)) };
    initial(owner, size)
}

/// In place of `sub_142626830(owner, size) -> found`.
extern "system" fn first_fit_alloc(holder: u64, size: u64) -> u64 {
    vehlock::held(|| {
        alloc(
            &FIRST_FIT,
            "first fit, sub_142626830",
            holder,
            size,
            first_fit,
        )
    })
}

/// In place of `sub_142626930(owner, size) -> found`.
extern "system" fn last_fit_alloc(holder: u64, size: u64) -> u64 {
    vehlock::held(|| alloc(&LAST_FIT, "last fit, sub_142626930", holder, size, last_fit))
}

/// Detours the pool's two allocs and its free in the image at `base`, if a
/// switch is on and it is a build we have them for. Call before the title
/// runs.
pub fn install(blake3_hex: &str, base: usize, image_size: usize) {
    let (lock_guard, realloc_free) = switches(
        env::var("VELO_VEH_FREELIST_GUARD").ok().as_deref(),
        env::var("VELO_VEH_REALLOC_FREE").ok().as_deref(),
    );
    if !lock_guard && !realloc_free {
        tracing::info!(
            "veh pool: VELO_VEH_FREELIST_GUARD=0: the vehicle buffer pool's walks are not guarded"
        );
        return;
    }
    if realloc_free && !lock_guard {
        tracing::info!(
            "veh pool: VELO_VEH_REALLOC_FREE frees through the guarded free: VELO_VEH_FREELIST_GUARD is on too"
        );
    }
    let Some(v) = hooks::hooks(blake3_hex).and_then(|value| value.veh_free_list) else {
        tracing::warn!(
            "hook: none for this build (vehicle buffer pool): no VELO_VEH_FREELIST_GUARD"
        );
        return;
    };
    let _ = PLACES.set(Places {
        base,
        image_size,
        records: v.records,
        record_count: v.record_count,
        count: v.count,
        table: v.table,
        first_free: v.first_free,
        head: v.head,
        sentinel: v.sentinel,
        header: v.header,
        header_len: v.header_len,
        realloc_free,
    });
    // The free first: the allocs call it.
    let placed = [
        (
            &v.free,
            freed as *const () as usize,
            &FREE,
            "free sub_140AD5100",
        ),
        (
            &v.first_fit,
            first_fit_alloc as *const () as usize,
            &FIRST_FIT,
            "first fit sub_142626830",
        ),
        (
            &v.last_fit,
            last_fit_alloc as *const () as usize,
            &LAST_FIT,
            "last fit sub_142626930",
        ),
    ]
    .into_iter()
    .filter(|&(f, hook, initial, name)| {
        // SAFETY: the table is for this exact image (its hash), mapped at `base`; the entry is
        // compared by the call; the hook has the function's signature; no title code runs yet.
        match unsafe { velo_loader::detour(base + f.rva, f.entry, f.rip_relative, hook, initial) } {
            Ok(()) => true,
            Err(e) => {
                tracing::warn!(
                    "hook: vehicle buffer pool {name} at title+{:#x} not placed: {e}",
                    f.rva
                );
                false
            }
        }
    })
    .count();
    if FREE.load(Ordering::Acquire) == 0 {
        // The allocs' free-first calls the function itself.
        FREE.store(base + v.free.rva, Ordering::Release);
    }
    tracing::info!(
        "veh pool: walks of the vehicle buffer pool's lists are capped at its node count; a walk that would not end \
         is not run and the title gets \"no room\" (VELO_VEH_FREELIST_GUARD, on by default; {placed} of 3 functions \
         detoured; \
         allocs for a still-linked owner node {})",
        if realloc_free {
            "free it first (VELO_VEH_REALLOC_FREE)"
        } else {
            "are said, not changed"
        }
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The pool's lists as the title keeps them, in memory: a model of
    /// `sub_145BA9270` (init), `sub_142626830` (alloc), `sub_140AD5100`
    /// with `sub_140AD52F0` (free, merge), from their disassembly.
    struct Model {
        nodes: Vec<Node>,
        first_free: u16,
        head: u16,
        sentinel: u16,
        /// What a write past the table lands on (the title's would land
        /// on whatever lies there).
        outside: Node,
    }

    const UNUSED: Node = Node {
        addr_next: NONE,
        addr_prev: NONE,
        free_next: NONE,
        free_prev: NONE,
        offset: 0,
        size: 0,
        tail: 0,
    };

    impl Model {
        fn new(records: u16, arena: u32) -> Self {
            let total = 4 * records + 3;
            let mut m = Self {
                nodes: vec![UNUSED; usize::from(total)],
                first_free: 2 * records,
                head: total - 2,
                sentinel: total - 1,
                outside: UNUSED,
            };
            let (h, s, b) = (m.head, m.sentinel, m.first_free);
            m.n(h).free_next = b;
            m.n(h).addr_next = b;
            m.n(s).free_prev = b;
            m.n(s).addr_prev = b;
            *m.n(b) = Node {
                addr_next: s,
                addr_prev: h,
                free_next: s,
                free_prev: h,
                offset: 0,
                size: arena,
                tail: 0,
            };
            m
        }

        fn n(&mut self, location: u16) -> &mut Node {
            match self.nodes.get_mut(usize::from(location)) {
                Some(node) => node,
                None => &mut self.outside,
            }
        }

        fn bytes(&self) -> Vec<u8> {
            let mut b = Vec::new();
            for node in &self.nodes {
                for item in [
                    node.addr_next,
                    node.addr_prev,
                    node.free_next,
                    node.free_prev,
                ] {
                    b.extend(item.to_le_bytes());
                }
                b.extend(node.offset.to_le_bytes());
                b.extend(node.size.to_le_bytes());
                b.extend(node.tail.to_le_bytes());
            }
            b
        }

        fn check<T>(&self, callback: impl FnOnce(&Pool) -> T) -> T {
            let raw_bytes = self.bytes();
            callback(&Pool {
                nodes: &raw_bytes,
                first_free: self.first_free,
                head: self.head,
                sentinel: self.sentinel,
            })
        }

        fn unlink_free(&mut self, number: u16) {
            let (p, nx) = (self.n(number).free_prev, self.n(number).free_next);
            self.n(p).free_next = nx;
            self.n(nx).free_prev = p;
            let n_result = self.n(number);
            (
                n_result.addr_next,
                n_result.addr_prev,
                n_result.free_next,
                n_result.free_prev,
            ) = (NONE, NONE, NONE, NONE);
        }

        /// `sub_142626830`; `None` where the title would not come back.
        fn alloc(&mut self, number: u16, size: u32) -> Option<bool> {
            if self.check(|p| first_fit(p, size)) != Walk::Ends {
                return None;
            }
            let mut this_free_next = self.n(self.head).free_next;
            if this_free_next == self.sentinel {
                return Some(false);
            }
            while self.n(this_free_next).size < size {
                this_free_next = self.n(this_free_next).free_next;
                if this_free_next == self.sentinel {
                    return Some(false);
                }
            }
            let exact = self.n(this_free_next).size == size;
            self.n(number).size = size;
            self.n(this_free_next).size -= size;
            self.n(number).offset = self.n(this_free_next).offset;
            self.n(this_free_next).offset += size;
            let address_previous = self.n(this_free_next).addr_prev;
            self.n(number).addr_prev = address_previous;
            self.n(address_previous).addr_next = number;
            if exact {
                let address_next = self.n(this_free_next).addr_next;
                self.n(number).addr_next = address_next;
                self.n(address_next).addr_prev = number;
                self.unlink_free(this_free_next);
            } else {
                self.n(number).addr_next = this_free_next;
                self.n(this_free_next).addr_prev = number;
            }
            Some(true)
        }

        fn is_free(&self, x: u16) -> bool {
            x >= self.first_free && x != self.head && x != self.sentinel
        }

        fn merge(&mut self, a1: u16, a2: u16) {
            let missing = if a1 < self.first_free {
                self.n(a2).size += self.n(a1).size;
                self.n(a2).offset = self.n(a1).offset;
                self.n(a1).size = 0;
                let address_previous = self.n(a1).addr_prev;
                self.n(a2).addr_prev = address_previous;
                self.n(address_previous).addr_next = a2;
                a1
            } else {
                self.n(a1).size += self.n(a2).size;
                self.n(a2).size = 0;
                let address_next = self.n(a2).addr_next;
                self.n(a1).addr_next = address_next;
                self.n(address_next).addr_prev = a1;
                if a2 >= self.first_free {
                    let this_free_next = self.n(a2).free_next;
                    self.n(a1).free_next = this_free_next;
                    self.n(this_free_next).free_prev = a1;
                }
                a2
            };
            let n_result = self.n(missing);
            (
                n_result.addr_next,
                n_result.addr_prev,
                n_result.free_next,
                n_result.free_prev,
            ) = (NONE, NONE, NONE, NONE);
        }

        /// `sub_140AD5100`; `None` where the title would not come back or
        /// would write past the table.
        fn free(&mut self, number: u16) -> Option<()> {
            if self.check(|p| free_walk(p, number)) != Walk::Ends {
                return None;
            }
            let n = *self.n(number);
            if n.unlinked() {
                return Some(());
            }
            let (previous, following) = (n.addr_prev, n.addr_next);
            if self.is_free(previous) {
                self.merge(previous, number);
                if self.is_free(following) {
                    self.merge(previous, following);
                }
                return Some(());
            }
            if self.is_free(following) {
                self.merge(number, following);
                return Some(());
            }
            let r = (self.first_free..self.sentinel)
                .find(|&index| self.nodes[usize::from(index)].size == 0)?;
            if r == self.head {
                return None;
            }
            self.n(r).size = n.size;
            self.n(r).offset = n.offset;
            self.n(number).size = 0;
            self.n(r).addr_next = following;
            self.n(r).addr_prev = previous;
            self.n(number).addr_next = NONE;
            self.n(number).addr_prev = NONE;
            self.n(previous).addr_next = r;
            self.n(following).addr_prev = r;
            let mut this_previous = previous;
            while this_previous < self.first_free {
                this_previous = self.n(this_previous).addr_prev;
            }
            let this_free_next = self.n(this_previous).free_next;
            self.n(r).free_prev = this_previous;
            self.n(r).free_next = this_free_next;
            self.n(this_previous).free_next = r;
            self.n(this_free_next).free_prev = r;
            Some(())
        }

        /// Every free block reachable from the head, the sentinel at the end.
        fn sound(&self) -> bool {
            self.check(|p| {
                let mut location = p.node(p.head).unwrap().free_next;
                for _ in 0..p.count() {
                    if location == p.sentinel {
                        return true;
                    }
                    match p.node(location) {
                        Some(n) => location = n.free_next,
                        None => return false,
                    }
                }
                false
            })
        }
    }

    /// A small deterministic generator (xorshift).
    struct Rand(u64);
    impl Rand {
        fn next(&mut self, below: u64) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0 % below
        }
    }

    /// How a model run ended.
    #[derive(Debug)]
    enum End {
        /// Sound after every step.
        Sound,
        /// The lists broke (a free-list loop, a link past the table) and no
        /// walk was refused yet.
        Broken,
        /// The guard refused a walk: alloc (true) or free (false), and how.
        Refused(bool, Walk),
    }

    /// 400 random allocs and frees over 16 owner nodes; with `double`,
    /// sometimes an alloc for a node still linked (the race), and with
    /// `free_first`, the alloc frees such a node first. With `on_broken`
    /// it goes on after the lists broke, until a walk is refused.
    fn run(random_seed: u64, double: bool, free_first: bool, on_broken: bool) -> End {
        let mut model = Model::new(8, 2000);
        let mut r = Rand(random_seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
        let mut broken = false;
        for _ in 0..400 {
            let o = r.next(16) as u16;
            let size = 1 + r.next(199) as u32;
            let linked = !model.nodes[usize::from(o)].unlinked();
            let mut free = linked;
            if linked && double && r.next(50) == 0 {
                if free_first && model.free(o).is_none() {
                    return End::Refused(false, model.check(|p| free_walk(p, o)));
                }
                free = false;
            }
            let came_back = if free {
                model.free(o)
            } else {
                model.alloc(o, size).map(|_| ())
            };
            if came_back.is_none() {
                return End::Refused(
                    !free,
                    model.check(|p| {
                        if free {
                            free_walk(p, o)
                        } else {
                            first_fit(p, size)
                        }
                    }),
                );
            }
            if !model.sound() {
                broken = true;
                if !on_broken {
                    return End::Broken;
                }
            }
        }
        if broken { End::Broken } else { End::Sound }
    }

    #[test]
    fn the_model_stays_sound_without_a_double_alloc() {
        for random_seed in 0..200 {
            let end = run(random_seed, false, false, false);
            assert!(matches!(end, End::Sound), "seed {random_seed}: {end:?}");
        }
    }

    #[test]
    fn a_double_alloc_breaks_the_lists_and_freeing_first_does_not() {
        let broken = (0..200)
            .filter(|&seed| !matches!(run(seed, true, false, false), End::Sound))
            .count();
        assert!(broken > 100, "{broken} of 200 runs broke");
        for random_seed in 0..200 {
            let end = run(random_seed, true, true, false);
            assert!(matches!(end, End::Sound), "seed {random_seed}: {end:?}");
        }
    }

    /// Two threads grow owner node `o` with `sub_140BC0380`'s three
    /// steps each: the unlocked size check, the free (if too small), the
    /// alloc (if too small). Unlocked, the six steps interleave at random;
    /// `locked` (`vehlock.rs`), one thread's three run together. Between
    /// rounds a random owner is freed, so the pool keeps changing. `true`
    /// while the lists stay sound and no node is linked twice.
    fn grows(random_seed: u64, locked: bool) -> bool {
        let mut model = Model::new(8, 4000);
        let mut r = Rand(random_seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
        for _ in 0..300 {
            let o = r.next(16) as u16;
            let wants = [1 + r.next(199) as u32, 1 + r.next(199) as u32];
            let (mut step, mut grow) = ([0usize; 2], [false; 2]);
            while step != [3, 3] {
                let t = match (locked, step) {
                    (true, [s, _]) if s < 3 => 0,
                    (true, _) => 1,
                    (false, [3, _]) => 1,
                    (false, [_, 3]) => 0,
                    (false, _) => r.next(2) as usize,
                };
                let succeeded = match step[t] {
                    0 => {
                        grow[t] = model.nodes[usize::from(o)].size < wants[t];
                        true
                    }
                    1 if grow[t] => model.free(o).is_some(),
                    2 if grow[t] => model.alloc(o, wants[t]).is_some(),
                    _ => true,
                };
                step[t] += 1;
                if !succeeded
                    || !model.sound()
                    || !model.check(|p| named_twice(p, |n| n.addr_next)).is_empty()
                {
                    return false;
                }
            }
            if r.next(3) == 0 && model.free(r.next(16) as u16).is_none() {
                return false;
            }
        }
        true
    }

    #[test]
    fn grows_under_the_lock_keep_the_lists_sound() {
        let broken = (0..200)
            .filter(|&random_seed| !grows(random_seed, false))
            .count();
        assert!(broken > 50, "{broken} of 200 unlocked runs broke");
        for random_seed in 0..200 {
            assert!(
                grows(random_seed, true),
                "seed {random_seed}: a locked run broke"
            );
        }
    }

    #[test]
    fn the_guard_refuses_the_loops_a_double_alloc_makes() {
        let ends: Vec<End> = (0..200)
            .map(|random_seed| run(random_seed, true, false, true))
            .collect();
        let allocation_loops = ends
            .iter()
            .filter(|e| matches!(e, End::Refused(true, Walk::Loops { .. })))
            .count();
        let free_refused = ends
            .iter()
            .filter(|e| matches!(e, End::Refused(false, _)))
            .count();
        assert!(
            allocation_loops > 0,
            "no alloc walk loop in 200 runs: {ends:?}"
        );
        assert!(free_refused > 0, "no free walk refused in 200 runs");
        // The loop named is one: its first node is where it came back to.
        for finish in &ends {
            if let End::Refused(
                _,
                Walk::Loops {
                    path: file_path,
                    from: origin,
                },
            ) = finish
            {
                let latest = *file_path.last().unwrap();
                assert!(file_path[*origin..].contains(&latest));
            }
        }
        // The forward and backward walks of a sound pool end, found or not.
        let mut sound = Model::new(4, 1000);
        sound.alloc(0, 100).unwrap();
        sound.alloc(1, 100).unwrap();
        assert_eq!(sound.check(|p| first_fit(p, 10)), Walk::Ends);
        assert_eq!(sound.check(|p| first_fit(p, 5000)), Walk::Ends);
        assert_eq!(sound.check(|p| last_fit(p, 5000)), Walk::Ends);
    }

    /// A table of free blocks linked 2 -> 3 -> 4 -> 2 (forward) and the
    /// same backward, head 5, sentinel 6, the head's links into the loop.
    fn looped() -> Model {
        let mut model = Model::new(1, 0);
        model.nodes = vec![UNUSED; 7];
        (model.first_free, model.head, model.sentinel) = (2, 5, 6);
        for (i, following, previous) in [(2u16, 3u16, 4u16), (3, 4, 2), (4, 2, 3)] {
            *model.n(i) = Node {
                addr_next: following,
                addr_prev: previous,
                free_next: following,
                free_prev: previous,
                offset: 0,
                size: 10,
                tail: 0,
            };
        }
        model.n(5).free_next = 2;
        model.n(6).free_prev = 4;
        model
    }

    #[test]
    fn both_fits_refuse_a_loop_and_name_its_nodes() {
        let looped_result = looped();
        assert_eq!(
            looped_result.check(|p| first_fit(p, 11)),
            Walk::Loops {
                path: vec![2, 3, 4],
                from: 0
            }
        );
        assert_eq!(
            looped_result.check(|p| last_fit(p, 11)),
            Walk::Loops {
                path: vec![4, 3, 2],
                from: 0
            }
        );
        // Room in the loop: the title's walk stops at the first block.
        assert_eq!(looped_result.check(|p| first_fit(p, 10)), Walk::Ends);
        let contents = looped_result.check(|p| describe(p, &first_fit(p, 11)));
        assert!(contents.contains("a loop of 3 nodes"), "{contents}");
        assert!(
            contents.contains("2: offset=0 size=10 addr=4<>3 free=4<>3"),
            "{contents}"
        );
    }

    #[test]
    fn a_link_past_the_table_is_refused() {
        let mut looped_result = looped();
        looped_result.n(3).free_next = 40;
        assert_eq!(
            looped_result.check(|p| first_fit(p, 11)),
            Walk::Off {
                index: 40,
                after: Some(3)
            }
        );
        looped_result.n(5).free_next = NONE;
        assert_eq!(
            looped_result.check(|p| first_fit(p, 11)),
            Walk::Off {
                index: NONE,
                after: None
            }
        );
    }

    #[test]
    fn the_free_walk_ends_at_a_free_block_or_the_head() {
        // Owners 0..7 (four records), arena 1000: 0, 1, 2 allocated in
        // address order, the rest free.
        let mut model = Model::new(4, 1000);
        for index in 0..3 {
            model.alloc(index, 100).unwrap();
        }
        // Owner 1: neighbours 0 and 2 are owners, so it walks to the head.
        assert_eq!(model.check(|p| free_walk(p, 1)), Walk::Ends);
        // Owner 2: next is the free block, so it merges and does not walk.
        assert_eq!(model.check(|p| free_walk(p, 2)), Walk::Ends);
        // Not linked: nothing to do.
        assert_eq!(model.check(|p| free_walk(p, 5)), Walk::Ends);
        model.free(1).unwrap();
        assert!(model.sound());
    }

    #[test]
    fn the_free_walk_refuses_a_loop_of_owners_and_an_end_on_the_sentinel() {
        let mut model = Model::new(4, 1000);
        for this_index in 0..3 {
            model.alloc(this_index, 100).unwrap();
        }
        // 1's walk goes 0 -> ...; make 0's addr_prev 1 (a loop of owners).
        model.n(0).addr_prev = 1;
        assert_eq!(
            model.check(|p| free_walk(p, 1)),
            Walk::Loops {
                path: vec![0, 1],
                from: 0
            }
        );
        model.n(0).addr_prev = model.sentinel;
        let sentinel = model.sentinel;
        assert_eq!(
            model.check(|p| free_walk(p, 1)),
            Walk::Off {
                index: sentinel,
                after: Some(0)
            }
        );
        model.n(0).addr_prev = 70;
        assert_eq!(
            model.check(|p| free_walk(p, 1)),
            Walk::Off {
                index: 70,
                after: Some(0)
            }
        );
        // A neighbour past the table.
        model.n(1).addr_next = 90;
        assert_eq!(
            model.check(|p| free_walk(p, 1)),
            Walk::Off {
                index: 90,
                after: Some(1)
            }
        );
    }

    #[test]
    fn a_found_block_with_a_link_past_the_table_is_refused() {
        // Owners 0..7, free-block nodes 8..16, head 17, sentinel 18: one
        // free block, node 8, of 1000.
        let renewed = || Model::new(4, 1000);
        let fresh_result = renewed();
        for size in [10, 1000] {
            assert_eq!(fresh_result.check(|p| first_fit(p, size)), Walk::Ends);
            assert_eq!(fresh_result.check(|p| last_fit(p, size)), Walk::Ends);
        }
        // First fit links the owner in before the block: its addr_prev,
        // always.
        let mut fresh_result = renewed();
        fresh_result.n(8).addr_prev = NONE;
        assert_eq!(
            fresh_result.check(|p| first_fit(p, 10)),
            Walk::Off {
                index: NONE,
                after: Some(8)
            }
        );
        assert_eq!(
            fresh_result.check(|p| first_fit(p, 1000)),
            Walk::Off {
                index: NONE,
                after: Some(8)
            }
        );
        // Last fit takes it only on an exact fit.
        assert_eq!(fresh_result.check(|p| last_fit(p, 10)), Walk::Ends);
        assert_eq!(
            fresh_result.check(|p| last_fit(p, 1000)),
            Walk::Off {
                index: NONE,
                after: Some(8)
            }
        );
        // Last fit links the owner in after the block: its addr_next,
        // always; first fit only on an exact fit.
        let mut fresh_result = renewed();
        fresh_result.n(8).addr_next = 40;
        assert_eq!(
            fresh_result.check(|p| last_fit(p, 10)),
            Walk::Off {
                index: 40,
                after: Some(8)
            }
        );
        assert_eq!(fresh_result.check(|p| first_fit(p, 10)), Walk::Ends);
        assert_eq!(
            fresh_result.check(|p| first_fit(p, 1000)),
            Walk::Off {
                index: 40,
                after: Some(8)
            }
        );
        // The free links: only an exact fit takes the block out.
        for free_link in [true, false] {
            let mut fresh_result = renewed();
            if free_link {
                fresh_result.n(8).free_prev = 0x8000;
            } else {
                fresh_result.n(8).free_next = 0x8000;
            }
            assert_eq!(fresh_result.check(|p| first_fit(p, 10)), Walk::Ends);
            assert_eq!(fresh_result.check(|p| last_fit(p, 10)), Walk::Ends);
            assert_eq!(
                fresh_result.check(|p| first_fit(p, 1000)),
                Walk::Off {
                    index: 0x8000,
                    after: Some(8)
                }
            );
            assert_eq!(
                fresh_result.check(|p| last_fit(p, 1000)),
                Walk::Off {
                    index: 0x8000,
                    after: Some(8)
                }
            );
        }
        // The log line names the block.
        let mut fresh_result = renewed();
        fresh_result.n(8).addr_prev = NONE;
        let contents = fresh_result.check(|p| describe(p, &first_fit(p, 10)));
        assert!(
            contents.contains("it would read node - (of 19) after node 8: offset=0 size=1000"),
            "{contents}"
        );
    }

    #[test]
    fn a_free_between_two_free_blocks_checks_the_next_ones_links() {
        // Owners 0, 1, 2 in address order, then 1 freed: head, 0, 9 (free),
        // 2, 8 (free), sentinel. Owner 2 has a free block on both sides.
        let mut model = Model::new(4, 1000);
        for this_index in 0..3 {
            model.alloc(this_index, 100).unwrap();
        }
        model.free(1).unwrap();
        assert!(model.sound());
        assert_eq!((model.nodes[2].addr_prev, model.nodes[2].addr_next), (9, 8));
        assert_eq!(model.check(|p| free_walk(p, 2)), Walk::Ends);
        let sound = model.nodes.clone();
        model.n(8).free_next = NONE;
        assert_eq!(
            model.check(|p| free_walk(p, 2)),
            Walk::Off {
                index: NONE,
                after: Some(8)
            }
        );
        // Owner 0 merges with one block only: the next block's links are
        // not used.
        assert_eq!(model.check(|p| free_walk(p, 0)), Walk::Ends);
        model.nodes.clone_from(&sound);
        model.n(8).addr_next = 50;
        assert_eq!(
            model.check(|p| free_walk(p, 2)),
            Walk::Off {
                index: 50,
                after: Some(8)
            }
        );
        model.nodes.clone_from(&sound);
        model.free(2).unwrap();
        assert!(model.sound());
    }

    #[test]
    fn a_free_with_no_unused_free_block_node_is_refused() {
        // Owners 0, 1, 2 in address order: owner 1 needs an unused
        // free-block node (9 now).
        let mut model = Model::new(4, 1000);
        for index in 0..3 {
            model.alloc(index, 100).unwrap();
        }
        assert_eq!(model.check(spare), 9);
        assert_eq!(model.check(|p| free_walk(p, 1)), Walk::Ends);
        // Every free-block node in use: the search stops on the head.
        for index in 9..17 {
            model.n(index).size = 1;
        }
        let (head, total) = (model.head, model.nodes.len() as u16);
        assert_eq!(model.check(|p| free_walk(p, 1)), Walk::NoSpare { at: head });
        let contents = model.check(|p| describe(p, &free_walk(p, 1)));
        assert!(
            contents
                .contains("stops on node 17 (of 19), the head, where the title stops on an int3"),
            "{contents}"
        );
        // Owners next to a free block merge and need none.
        assert_eq!(model.check(|p| free_walk(p, 2)), Walk::Ends);
        // Head and sentinel of a size too: past the table.
        model.n(head).size = 1;
        let sentinel = model.sentinel;
        model.n(sentinel).size = 1;
        assert_eq!(
            model.check(|p| free_walk(p, 1)),
            Walk::NoSpare { at: total }
        );
        model.n(sentinel).size = 0;
        assert_eq!(
            model.check(|p| free_walk(p, 1)),
            Walk::NoSpare { at: sentinel }
        );
    }

    #[test]
    fn the_still_linked_line_is_full_twenty_times_then_counted() {
        let full = (1..=1000)
            .filter(|&index| linked_line(index) == Line::Full)
            .count();
        assert_eq!(full, 20);
        assert_eq!(linked_line(0), Line::Quiet);
        assert_eq!(linked_line(1), Line::Full);
        assert_eq!(linked_line(20), Line::Full);
        assert_eq!(linked_line(21), Line::Quiet);
        assert_eq!(linked_line(31), Line::Quiet);
        assert_eq!(linked_line(32), Line::Count);
        assert_eq!(linked_line(64), Line::Count);
        assert_eq!(linked_line(100), Line::Quiet);
    }

    #[test]
    fn the_record_of_a_node() {
        assert_eq!(record_of(0, 1400), Some((0, false)));
        assert_eq!(record_of(0x459, 1400), Some((0x459, false)));
        assert_eq!(record_of(1400, 1400), Some((0, true)));
        assert_eq!(record_of(2799, 1400), Some((1399, true)));
        assert_eq!(record_of(2800, 1400), None);
        assert_eq!(record_of(5, 0), None);
        let mut raw_bytes = [0u8; RECORD];
        raw_bytes[0..2].copy_from_slice(&0x459u16.to_le_bytes());
        raw_bytes[2..4].copy_from_slice(&(0x459u16 + 1400).to_le_bytes());
        raw_bytes[12..14].copy_from_slice(&0x81u16.to_le_bytes());
        raw_bytes[14..16].copy_from_slice(&7u16.to_le_bytes());
        raw_bytes[24] = 2;
        raw_bytes[36..40].copy_from_slice(&3u32.to_le_bytes());
        let read_result = Record::read(&raw_bytes);
        assert_eq!(
            read_result,
            Record {
                nodes: [0x459, 0x459 + 1400],
                sizes: [0x81, 7],
                refs: 2,
                handles: 3
            }
        );
        assert_eq!(
            read_result.text(0x459, false),
            "record 1113 (first buffer): nodes 1113/2513 sizes 129/7 refs 2 handles 3"
        );
        assert_eq!(
            chain_text(&[0xBC_0576, 0xBC_03B5]),
            "title+0xbc0576 < title+0xbc03b5"
        );
        assert_eq!(chain_text(&[]), "none");
    }

    #[test]
    fn the_dump_lists_used_nodes_and_double_names() {
        let mut model = Model::new(4, 1000);
        model.alloc(0, 100).unwrap();
        model.alloc(1, 100).unwrap();
        model.alloc(0, 50).unwrap();
        let contents = model.check(|p| dump_text("test", 0x908_F018, &[0xAB, 0x01], p));
        assert!(contents.starts_with("veh pool dump (VELO_VEH_FREELIST_GUARD): test\n  globals at title+0x908f018: ab01\n"), "{contents}");
        assert!(
            contents.contains("nodes=19 first_free=8 head=17 sentinel=18"),
            "{contents}"
        );
        assert!(contents.contains("is the addr_next of"), "{contents}");
        assert!(contents.contains("unused nodes not listed"), "{contents}");
        assert!(contents.contains("\n  0 "), "{contents}");
        // A sound pool names no node twice.
        let mut sound = Model::new(4, 1000);
        sound.alloc(0, 100).unwrap();
        assert!(sound.check(|p| named_twice(p, |n| n.addr_next)).is_empty());
        assert!(sound.check(|p| named_twice(p, |n| n.free_next)).is_empty());
    }

    #[test]
    fn switches_and_counts() {
        assert!(on(Some("1"), false));
        assert!(on(Some(" 1 "), false));
        assert!(on(Some("yes"), false));
        assert!(!on(None, false));
        assert!(on(None, true));
        assert!(!on(Some("0"), true));
        assert!(!on(Some("0 "), true));
        assert!(on(Some("2"), true));
        // Both on by default; 0 on the guard turns both off; the free-first
        // rule can be turned off alone, or on alone (it implies the guard).
        assert_eq!(switches(None, None), (true, true));
        assert_eq!(switches(Some("0"), None), (false, false));
        assert_eq!(switches(None, Some("0")), (true, false));
        assert_eq!(switches(Some("0"), Some("1")), (false, true));
        assert_eq!(switches(Some("1"), Some("1")), (true, true));
        assert!(say(1) && say(2) && say(4) && say(1024));
        assert!(!say(3) && !say(5) && !say(0));
    }
}
