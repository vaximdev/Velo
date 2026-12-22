//! A take from one of the title's element pools that comes back empty
//! instead of trapping.
//!
//! The take (title+0xC32580) pops the pool's lock-free free list and makes
//! an element in the slot. When the list is empty (head 0x1FFFE) or the
//! pool's storage was never made (its allocation came back null at boot),
//! it runs `int3` at title+0xC32642 and the process dies with
//! `0x80000003`. Its other way out, taken when the key it is asked for is
//! not known, returns 0, and every caller already checks for that: the
//! four calls (title+0x665418, +0x6655F4, +0x1BD8CCD, +0x549D228) test the
//! result before they touch it, and the one that hands it on
//! (title+0x1BD8C90) has a caller (+0x1BD8C2A) that tests it too. So the
//! trap is made a jump to that return, and the take is detoured to count
//! the empty returns that met a full or unbacked pool, said at the 1st,
//! 2nd, 4th, 8th and so on, with the pool's count and elements in use.
//!
//! Always on for the build it knows; nothing is placed unless both sites
//! hold the bytes the table says.

use std::mem;
use std::slice;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use velo_game::hooks;

use velo_game::hooks::PoolFull;

struct At {
    base: usize,
    p: PoolFull,
}

static AT: OnceLock<At> = OnceLock::new();
static ORIGINAL: AtomicUsize = AtomicUsize::new(0);
static EMPTY_TAKES: AtomicU64 = AtomicU64::new(0);

type Take = extern "system" fn(u32, usize, *const usize, usize, u32) -> usize;

/// The pool's header as the take reads it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Header {
    storage: usize,
    count: u32,
    in_use: u32,
    head: u32,
}

/// Why a take came back empty, when the pool is the reason.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Why {
    Full { count: u32, in_use: u32 },
    Unbacked { count: u32 },
}

impl Why {
    fn of(header: Header, empty: u32) -> Option<Self> {
        if header.storage == 0 {
            Some(Self::Unbacked {
                count: header.count,
            })
        } else if header.head == empty {
            Some(Self::Full {
                count: header.count,
                in_use: header.in_use,
            })
        } else {
            None
        }
    }

    fn text(self) -> String {
        match self {
            Self::Full {
                count: total,
                in_use,
            } => format!("every element taken ({in_use} in use of {total})"),
            Self::Unbacked { count: total } => {
                format!("the pool's storage for {total} elements was never made")
            }
        }
    }
}

/// Whether the `n`th empty take (from 1) is said: 1, 2, 4, 8 and so on.
fn said(number: u64) -> bool {
    number.is_power_of_two()
}

/// The header of the pool the title's global at `global` points at, or
/// `None` before the pool is made.
///
/// # Safety
/// `global` is a readable pointer-sized global, and a pool it points at has
/// the layout `p` gives.
unsafe fn header(global: usize, pool_full: &PoolFull) -> Option<Header> {
    let pool = unsafe { (global as *const usize).read_volatile() };
    if pool == 0 {
        return None;
    }
    let u32_at =
        |displacement: usize| unsafe { ((pool + displacement) as *const u32).read_volatile() };
    Some(Header {
        storage: unsafe { ((pool + pool_full.storage_at) as *const usize).read_volatile() },
        count: u32_at(pool_full.count_at),
        in_use: u32_at(pool_full.in_use_at),
        head: u32_at(pool_full.head_at),
    })
}

fn note_empty() {
    let Some(at) = AT.get() else { return };
    let Some(h) = (unsafe { header(at.base + at.p.pool, &at.p) }) else {
        return;
    };
    let Some(why) = Why::of(h, at.p.empty) else {
        return;
    };
    let n = EMPTY_TAKES.fetch_add(1, Ordering::Relaxed) + 1;
    if said(n) {
        tracing::warn!(
            "pool full: a take from the title's pool (title+{:#x}) came back empty instead of trapping at title+{:#x}: {}; {n} so far (said at 1, 2, 4, 8, ...)",
            at.p.pool,
            at.p.trap.rva + 7,
            why.text(),
        );
    }
}

extern "system" fn take(
    category: u32,
    source: usize,
    lookup_key: *const usize,
    flag: usize,
    extra: u32,
) -> usize {
    let initial: Take = unsafe { mem::transmute(ORIGINAL.load(Ordering::Acquire)) };
    let actual = initial(category, source, lookup_key, flag, extra);
    if actual == 0 && !lookup_key.is_null() && unsafe { lookup_key.read() } != 0 {
        note_empty();
    }
    actual
}

/// What was placed.
#[derive(Debug, PartialEq, Eq)]
enum Placed {
    Nothing(String),
    TrapOnly(String),
    TrapAndCount,
}

/// Compares both sites, publishes [`AT`], turns the trap, then detours the
/// take; a byte that differs places nothing, and a failed detour keeps the
/// turned trap (it stands alone) without the count.
fn place(
    take_bytes: &[u8],
    trap_bytes: &[u8],
    pool_full: &PoolFull,
    publish: impl FnOnce(),
    turn_trap: impl FnOnce() -> Result<(), String>,
    detour_take: impl FnOnce() -> Result<(), String>,
) -> Placed {
    if take_bytes != pool_full.take.entry {
        return Placed::Nothing(format!(
            "title+{:#x} (the take) is not the code the table names",
            pool_full.take.rva
        ));
    }
    if trap_bytes != pool_full.trap.old {
        return Placed::Nothing(format!(
            "title+{:#x} (the trap) is not the code the table names",
            pool_full.trap.rva
        ));
    }
    publish();
    if let Err(error) = turn_trap() {
        return Placed::Nothing(format!(
            "the trap at title+{:#x} not turned: {error}",
            pool_full.trap.rva + 7
        ));
    }
    match detour_take() {
        Ok(()) => Placed::TrapAndCount,
        Err(error) => Placed::TrapOnly(format!(
            "the take at title+{:#x} not detoured: {error}",
            pool_full.take.rva
        )),
    }
}

/// Turns the pool take's trap into its empty return and counts the empty
/// takes, in the image at `base`, if it is the build the table is for.
/// Call before the title runs.
pub fn install(blake3_hex: &str, base: usize) {
    let Some(p) = hooks::hooks(blake3_hex).and_then(|value| value.pool_full) else {
        tracing::debug!("hook: none for this build (pool full)");
        return;
    };
    let take_bytes =
        unsafe { slice::from_raw_parts((base + p.take.rva) as *const u8, p.take.entry.len()) };
    let trap_bytes =
        unsafe { slice::from_raw_parts((base + p.trap.rva) as *const u8, p.trap.old.len()) };
    let positioned = place(
        take_bytes,
        trap_bytes,
        &p,
        || {
            let _ = AT.set(At { base, p });
        },
        || {
            unsafe { velo_loader::patch(base + p.trap.rva, p.trap.old, p.trap.new) }
                .map_err(|error| error.to_string())
        },
        || {
            unsafe {
                velo_loader::detour(
                    base + p.take.rva,
                    p.take.entry,
                    p.take.rip_relative,
                    take as *const () as usize,
                    &ORIGINAL,
                )
            }
            .map_err(|error| error.to_string())
        },
    );
    match positioned {
        Placed::TrapAndCount => tracing::info!(
            "hook: a full pool's take returns empty instead of trapping at title+{:#x}; empty takes are counted",
            p.trap.rva + 7
        ),
        Placed::TrapOnly(why) => tracing::warn!(
            "hook: a full pool's take returns empty instead of trapping at title+{:#x}, but {why}; empty takes are not counted",
            p.trap.rva + 7
        ),
        Placed::Nothing(why) => tracing::warn!("hook: {why}; a full pool's take still traps"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use velo_game::hooks;

    const BUILD: &str = "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93";

    fn table() -> PoolFull {
        hooks::hooks(BUILD)
            .and_then(|value| value.pool_full)
            .expect("1.0.2.1 pool_full entry")
    }

    #[test]
    fn the_empty_takes_said_are_the_powers_of_two() {
        let said_at: Vec<u64> = (1..=100).filter(|&index| said(index)).collect();
        assert_eq!(said_at, [1, 2, 4, 8, 16, 32, 64]);
        assert!(!said(0));
    }

    #[test]
    fn why_tells_a_full_pool_from_an_unbacked_one() {
        let header = Header {
            storage: 0x1000,
            count: 8,
            in_use: 8,
            head: 0x1_FFFE,
        };
        assert_eq!(
            Why::of(header, 0x1_FFFE),
            Some(Why::Full {
                count: 8,
                in_use: 8
            })
        );
        assert_eq!(
            Why::of(
                Header {
                    storage: 0,
                    ..header
                },
                0x1_FFFE
            ),
            Some(Why::Unbacked { count: 8 })
        );
        assert_eq!(Why::of(Header { head: 3, ..header }, 0x1_FFFE), None);
        assert!(
            Why::Full {
                count: 8,
                in_use: 8
            }
            .text()
            .contains("8 in use of 8")
        );
    }

    #[test]
    fn header_reads_the_pool_the_global_points_at() {
        let table_result = table();
        let mut pool = [0u64; 8];
        pool[0] = 0xABC0;
        pool[1] = 0x0000_0010_0000_0130;
        pool[2] = 7;
        pool[4] = 0x0004_0000_0001_FFFE;
        let global = pool.as_mut_ptr() as usize;
        let none = 0usize;
        let actual = unsafe { header(&global as *const usize as usize, &table_result) };
        assert_eq!(
            actual,
            Some(Header {
                storage: 0xABC0,
                count: 0x10,
                in_use: 7,
                head: 0x1_FFFE
            })
        );
        assert_eq!(
            unsafe { header(&none as *const usize as usize, &table_result) },
            None
        );
    }

    #[test]
    fn retail_bytes_place_both_in_order_and_publish_first() {
        let table_result = table();
        let steps = std::cell::RefCell::new(Vec::new());
        let positioned = place(
            table_result.take.entry,
            table_result.trap.old,
            &table_result,
            || steps.borrow_mut().push("publish"),
            || {
                steps.borrow_mut().push("trap");
                Ok(())
            },
            || {
                steps.borrow_mut().push("detour");
                Ok(())
            },
        );
        assert_eq!(positioned, Placed::TrapAndCount);
        assert_eq!(*steps.borrow(), ["publish", "trap", "detour"]);
    }

    #[test]
    fn other_bytes_at_either_site_place_nothing() {
        let table_result = table();
        let mut take = table_result.take.entry.to_vec();
        take[0] ^= 1;
        let mut trap = table_result.trap.old.to_vec();
        trap[2] = 0x90;
        let already = table_result.trap.new;
        for (take_bytes, trap_bytes) in [
            (&take[..], table_result.trap.old),
            (table_result.take.entry, &trap[..]),
            (table_result.take.entry, already),
        ] {
            let steps = std::cell::RefCell::new(Vec::<&str>::new());
            let placed = place(
                take_bytes,
                trap_bytes,
                &table_result,
                || steps.borrow_mut().push("publish"),
                || {
                    steps.borrow_mut().push("trap");
                    Ok(())
                },
                || {
                    steps.borrow_mut().push("detour");
                    Ok(())
                },
            );
            assert!(matches!(placed, Placed::Nothing(_)), "{placed:?}");
            assert!(steps.borrow().is_empty());
        }
    }

    #[test]
    fn a_failed_detour_keeps_the_turned_trap_and_a_failed_turn_stops_there() {
        let table_result = table();
        let placed = place(
            table_result.take.entry,
            table_result.trap.old,
            &table_result,
            || {},
            || Ok(()),
            || Err("no room".into()),
        );
        assert!(
            matches!(placed, Placed::TrapOnly(ref why) if why.contains("no room")),
            "{placed:?}"
        );
        let detoured = std::cell::Cell::new(false);
        let placed = place(
            table_result.take.entry,
            table_result.trap.old,
            &table_result,
            || {},
            || Err("protect".into()),
            || {
                detoured.set(true);
                Ok(())
            },
        );
        assert!(
            matches!(placed, Placed::Nothing(ref why) if why.contains("protect")),
            "{placed:?}"
        );
        assert!(!detoured.get());
    }

    #[cfg(windows)]
    mod run {
        use super::*;
        use std::mem;
        use std::ptr;
        use windows_sys::Win32::System::Memory::{
            MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_EXECUTE_READWRITE, VirtualAlloc, VirtualFree,
        };

        /// The pool header the take reads, as words: storage, stride and
        /// count, elements in use, a word the take does not read, the head,
        /// the links, the in-use mask, and `built`, which the fixture's
        /// element-making tail sets.
        #[repr(C)]
        struct Pool([u64; 8]);

        impl Pool {
            fn in_use(&self) -> u32 {
                self.0[2] as u32
            }
            fn head(&self) -> u64 {
                self.0[4]
            }
            fn built(&self) -> u64 {
                self.0[7]
            }
            fn unbuild(&mut self) {
                self.0[7] = 0;
            }
        }

        const WINDOW: usize = 0x5F;
        const BUILT: usize = 0x69;
        const DONE: usize = 0x10C;

        /// A take in the shape of the title's, `take(pool) -> element or 0`:
        /// the same free-list pop and the same two branches to the trap
        /// (empty list, no storage), the table's ten bytes at [`WINDOW`],
        /// an element-making tail just after them that marks `built`, and
        /// the epilogue where the window's `jmp rel32` lands.
        fn fixture(window: &[u8]) -> Vec<u8> {
            let mut code = vec![0xCCu8; DONE + 5];
            let head: &[u8] = &[
                0x57, 0x31, 0xFF, 0x48, 0x8B, 0x41, 0x20, 0x3D, 0xFE, 0xFF, 0x01, 0x00, 0x74, 0x58,
                0x4C, 0x8B, 0x59, 0x28, 0x41, 0x89, 0xC1, 0x49, 0x89, 0xC2, 0x89, 0xC2, 0x49, 0xB8,
                0x00, 0x00, 0x00, 0x00, 0xFF, 0xFF, 0xFF, 0xFF, 0x4D, 0x21, 0xC2, 0x47, 0x8B, 0x1C,
                0x8B, 0x41, 0x81, 0xE3, 0xFF, 0xFF, 0x01, 0x00, 0x4D, 0x09, 0xD3, 0xF0, 0x4C, 0x0F,
                0xB1, 0x59, 0x20, 0x75, 0xCA, 0xF0, 0xFF, 0x41, 0x10, 0x8B, 0x41, 0x30, 0x4C, 0x8B,
                0x41, 0x28, 0x43, 0x09, 0x04, 0x88, 0x48, 0x8B, 0x39, 0x48, 0x85, 0xFF, 0x74, 0x12,
                0x8B, 0x41, 0x08, 0x0F, 0xAF, 0xC2, 0x48, 0x01, 0xC7, 0xEB, 0x0A,
            ];
            assert_eq!(head.len(), WINDOW);
            code[..WINDOW].copy_from_slice(head);
            code[WINDOW..WINDOW + window.len()].copy_from_slice(window);
            let tail: &[u8] = &[
                0x48, 0xC7, 0x41, 0x38, 0x01, 0x00, 0x00, 0x00, 0xE9, 0x96, 0x00, 0x00, 0x00,
            ];
            code[BUILT..BUILT + tail.len()].copy_from_slice(tail);
            code[DONE..].copy_from_slice(&[0x48, 0x89, 0xF8, 0x5F, 0xC3]);
            code
        }

        /// Runs the fixture with the table's window turned by
        /// `velo_loader::patch` (the call `install` makes), on `pool`.
        fn take_turned(pool_full: &PoolFull, pool: &mut Pool) -> usize {
            let code = fixture(pool_full.trap.old);
            let page = unsafe {
                VirtualAlloc(
                    ptr::null(),
                    4096,
                    MEM_COMMIT | MEM_RESERVE,
                    PAGE_EXECUTE_READWRITE,
                )
            } as *mut u8;
            assert!(!page.is_null());
            unsafe { ptr::copy_nonoverlapping(code.as_ptr(), page, code.len()) };
            let window = page as usize + WINDOW;
            unsafe { velo_loader::patch(window, pool_full.trap.old, pool_full.trap.new) }
                .expect("the window holds the table's old bytes");
            let run: extern "system" fn(*mut Pool) -> usize = unsafe { mem::transmute(page) };
            let actual = run(pool);
            unsafe { VirtualFree(page.cast(), 0, MEM_RELEASE) };
            actual
        }

        fn links(total: u32) -> Vec<u32> {
            (0..total)
                .map(|index| {
                    if index + 1 == total {
                        0x3_FFFE
                    } else {
                        (index + 1) | 0x2_0000
                    }
                })
                .collect()
        }

        fn pool(storage: &mut [u8], links: &mut [u32], head: u64) -> Pool {
            let storage = if storage.is_empty() {
                0
            } else {
                storage.as_mut_ptr() as u64
            };
            Pool([
                storage,
                0x130 | (links.len() as u64) << 32,
                0,
                0,
                head,
                links.as_mut_ptr() as u64,
                0x1_FFFF,
                0,
            ])
        }

        #[test]
        fn the_unturned_window_still_holds_the_trap() {
            let table_result = table();
            let code = fixture(table_result.trap.old);
            assert_eq!(code[WINDOW + 7], 0xCC);
            assert_eq!(
                code[0x0E + 0x58],
                0xCC,
                "the empty-list branch lands on the trap"
            );
            assert_eq!(
                code[0x54 + 0x12],
                0xCC,
                "the no-storage branch lands on the trap"
            );
            assert_eq!(
                WINDOW + 7 + 0xA6,
                DONE,
                "the empty return's jmp lands on the epilogue"
            );
        }

        #[test]
        fn a_free_element_is_taken_and_made() {
            let table_result = table();
            let mut storage = vec![0u8; 0x130 * 4];
            let mut links_result = links(4);
            let mut pool = pool(&mut storage, &mut links_result, 0);
            let turned = take_turned(&table_result, &mut pool);
            assert_eq!(turned, storage.as_ptr() as usize);
            assert_eq!(pool.head() as u32, 1);
            assert_eq!(pool.in_use(), 1);
            assert_eq!(pool.built(), 1);
            assert_eq!(links_result[0] & 0x1_FFFF, 0x1_FFFF);

            let mut pool2 = self::pool(&mut storage, &mut links_result, 2);
            assert_eq!(
                take_turned(&table_result, &mut pool2),
                storage.as_ptr() as usize + 2 * 0x130
            );
            assert_eq!(pool2.head() as u32, 3);
        }

        #[test]
        fn an_empty_free_list_returns_zero_and_makes_nothing() {
            let table_result = table();
            let mut storage = vec![0u8; 0x130 * 2];
            let mut links_result = links(2);
            let mut pool = pool(&mut storage, &mut links_result, 0x1_FFFE);
            assert_eq!(take_turned(&table_result, &mut pool), 0);
            assert_eq!(pool.built(), 0);
            assert_eq!(pool.in_use(), 0);
            assert_eq!(pool.head(), 0x1_FFFE);
        }

        #[test]
        fn a_pool_without_storage_returns_zero_and_makes_nothing() {
            let table_result = table();
            let mut links_result = links(3);
            let mut pool = pool(&mut [], &mut links_result, 0);
            assert_eq!(take_turned(&table_result, &mut pool), 0);
            assert_eq!(pool.built(), 0);
            assert_eq!(pool.in_use(), 1, "the title had already popped the slot");
        }

        #[test]
        fn taking_every_element_then_one_more_returns_zero() {
            let table_result = table();
            let mut storage = vec![0u8; 0x130 * 3];
            let mut links_result = links(3);
            let mut pool = pool(&mut storage, &mut links_result, 0);
            let mut actual = Vec::new();
            for _ in 0..4 {
                pool.unbuild();
                actual.push(take_turned(&table_result, &mut pool));
            }
            let base = storage.as_ptr() as usize;
            assert_eq!(actual, [base, base + 0x130, base + 0x260, 0]);
            assert_eq!(pool.in_use(), 3);
            assert_eq!(pool.built(), 0);
        }
    }
}
