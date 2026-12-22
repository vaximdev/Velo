//! Upload memory for bytes the CPU sends to buffers in the card's memory.
//! A user cuts a piece of `n` bytes, writes the bytes into it, and queues a
//! copy out of it; the submission that takes the copy marks the piece taken
//! by its number. Pieces are cut from arenas of [`ARENA`] bytes, and an arena
//! is cut from again once nothing waits in it and the highest submission
//! that took a piece of it has finished. A piece of more than
//! [`ARENA_PIECE_MOST`] bytes is an upload buffer of its own, which the
//! caller retires once its copy is on a queue.
//!
//! Each user keeps its own [`Staging`] behind its own lock (the buffer
//! objects' uploads, `crate::shadow`; the fed heap, `crate::heapfeed`): the
//! arenas are written only under it.
//!
//! The lock protects the arenas; the host's call that makes upload memory is
//! made with no lock held, since the submitting thread waits for the users'
//! locks. So [`Staging::cut`] never makes memory: where no arena has room
//! and none is free, or the piece is a buffer of its own, it says what is
//! wanted ([`Want`]). The user lets its lock go, has it made
//! ([`Want::make`]), takes the lock again and cuts the piece from what was
//! made ([`Staging::cut_with`]). An arena made by a thread that another
//! thread's arena overtook meanwhile is a spare. Idle spares go back
//! after the load ([`Staging::trim`]).
//!
//! What the users keep for it: a piece's bytes are read and its copy queued
//! in one section of the user's lock, the cut included, so that a later
//! copy holds later bytes whichever threads make them.

use crate::hostmem::Pool;
use windows::Win32::Graphics::Direct3D12::ID3D12Resource;

use crate::host::host;

/// Bytes of an upload arena.
const ARENA: u64 = 16 << 20;
/// An upload of more than this gets a buffer of its own.
const ARENA_PIECE_MOST: u64 = 4 << 20;
const IDLE_MS: u64 = 5_000;

/// Upload memory cut for one upload: the CPU writes the piece, and the
/// copy of the submission that takes it reads it.
pub(crate) struct Piece {
    pub(crate) buffer: ID3D12Resource,
    /// Where the piece begins in `buffer`.
    pub(crate) offset: u64,
    /// Where the CPU writes it (`buffer`'s mapping at `offset`).
    pub(crate) data: *mut u8,
    /// The arena it was cut from; none for a buffer of its own.
    pub(crate) arena: Option<usize>,
}

/// One arena of upload memory.
struct Arena {
    buffer: ID3D12Resource,
    data: *mut u8,
    /// Bytes cut since it was last (re)started.
    used: u64,
    usage: Usage,
}

#[derive(Default)]
struct Usage {
    /// Pieces cut and not yet taken by a submission.
    waiting: u32,
    /// The highest submission that took a piece of it: it is used again
    /// once that one has finished and nothing waits in it.
    sent_in: u64,
    idle_since: Option<u64>,
}

impl Usage {
    fn reusable(&self, finished: u64) -> bool {
        self.waiting == 0 && self.sent_in <= finished
    }

    fn expired(&mut self, finished: u64, current_time: u64) -> bool {
        self.reusable(finished)
            && current_time.saturating_sub(*self.idle_since.get_or_insert(current_time)) >= IDLE_MS
    }
}

/// A user's arenas.
pub(crate) struct Staging {
    // Keep indices stable while queued pieces still refer to them.
    arenas: Vec<Option<Arena>>,
    /// The arena pieces are cut from now.
    current: Option<usize>,
    /// The name its arenas are given on the host.
    name: &'static str,
    /// Told of every upload buffer made: whether an arena, and its bytes.
    made: fn(bool, u64),
}

// SAFETY: the arenas' mappings are written only by the holder of the
// `Staging` (each user keeps it behind its own lock); D3D12 objects are
// free-threaded.
unsafe impl Send for Staging {}

impl Staging {
    /// No arenas yet. `name`: what its arenas are called on the host;
    /// `made`: told of each upload buffer made (whether an arena, bytes).
    pub(crate) const fn new(name: &'static str, created: fn(bool, u64)) -> Staging {
        Staging {
            arenas: Vec::new(),
            current: None,
            name,
            made: created,
        }
    }

    /// Upload memory for `len` bytes: from an arena, or a buffer of its own
    /// over [`ARENA_PIECE_MOST`]. Makes nothing: where that takes upload
    /// memory not yet made, what is wanted, which the caller makes with its
    /// lock let go and cuts from with [`Staging::cut_with`].
    pub(crate) fn cut(&mut self, length: u64) -> Result<Piece, Want> {
        let (name, created) = (self.name, self.made);
        let expected = |owned| Want {
            len: length,
            own: owned,
            name,
            made: created,
        };
        if length > ARENA_PIECE_MOST {
            return Err(expected(true));
        }
        let piece = length.max(1).next_multiple_of(16);
        if !self.has_room(piece) {
            let finished = crate::host::finished();
            let free = self.arenas.iter().position(|arena| {
                arena
                    .as_ref()
                    .is_some_and(|this_arena| this_arena.usage.reusable(finished))
            });
            let Some(this_free) = free else {
                return Err(expected(false));
            };
            self.arenas[this_free].as_mut().unwrap().used = 0;
            self.current = Some(this_free);
        }
        Ok(self.cut_current(piece))
    }

    /// Upload memory for `len` bytes from `made` (a [`Want`]'s, made with
    /// no lock held): a buffer of its own is the piece; an arena is added
    /// to the arenas, becomes the current one if that has no room for the
    /// piece, and the piece is cut from the current one. `Err(made)`, with
    /// nothing changed, where `made` cannot hold the piece (an arena for a
    /// piece over [`ARENA_PIECE_MOST`], a buffer of its own shorter than
    /// `len`): never for the `len` of the [`Want`] it was made for. The
    /// caller drops it with its lock let go.
    pub(crate) fn cut_with(&mut self, length: u64, created: Made) -> Result<Piece, Made> {
        if created.own {
            if created.len < length {
                return Err(created);
            }
            return Ok(Piece {
                buffer: created.buffer,
                offset: 0,
                data: created.data,
                arena: None,
            });
        }
        if length > ARENA_PIECE_MOST {
            return Err(created);
        }
        let arena = Some(Arena {
            buffer: created.buffer,
            data: created.data,
            used: 0,
            usage: Usage::default(),
        });
        let position_result = self
            .arenas
            .iter()
            .position(Option::is_none)
            .unwrap_or(self.arenas.len());
        if position_result == self.arenas.len() {
            self.arenas.push(arena);
        } else {
            self.arenas[position_result] = arena;
        }
        let piece = length.max(1).next_multiple_of(16);
        if !self.has_room(piece) {
            self.current = Some(position_result);
        }
        Ok(self.cut_current(piece))
    }

    /// [`Staging::cut_with`] of `made` where there is some and it holds the
    /// piece, else [`Staging::cut`]. What of `made` is not used stays in it,
    /// for the caller to drop with its lock let go.
    pub(crate) fn cut_from(
        &mut self,
        length: u64,
        created: &mut Option<Made>,
    ) -> Result<Piece, Want> {
        match created
            .take()
            .map(|this_created| self.cut_with(length, this_created))
        {
            Some(Ok(piece)) => Ok(piece),
            Some(Err(error)) => {
                *created = Some(error);
                self.cut(length)
            }
            None => self.cut(length),
        }
    }

    fn has_room(&self, piece: u64) -> bool {
        self.current.is_some_and(|this_current| {
            self.arenas[this_current].as_ref().unwrap().used + piece <= ARENA
        })
    }

    /// A piece of `piece` bytes (on 16) from the current arena, which has
    /// room for it.
    fn cut_current(&mut self, piece: u64) -> Piece {
        let this_current = self.current.expect("an arena with room is current");
        let this_arena = self.arenas[this_current].as_mut().unwrap();
        let location = this_arena.used;
        this_arena.used += piece;
        this_arena.usage.waiting += 1;
        this_arena.usage.idle_since = None;
        // SAFETY: inside the arena's mapping (`ARENA` bytes).
        Piece {
            buffer: this_arena.buffer.clone(),
            offset: location,
            data: unsafe { this_arena.data.add(location as usize) },
            arena: Some(this_current),
        }
    }

    /// Returns a cloned handle to the live upload buffer backing `arena`.
    pub(crate) fn buffer(&self, arena: usize) -> ID3D12Resource {
        self.arenas[arena]
            .as_ref()
            .expect("live arena")
            .buffer
            .clone()
    }

    /// A piece cut from arena `arena` (a [`Piece`]'s) is taken by
    /// submission `number`: the arena is used again once that one has
    /// finished. Nothing for a buffer of its own.
    pub(crate) fn taken(&mut self, arena: Option<usize>, number: u64) {
        if let Some(this_arena) = arena {
            let usage = &mut self.arenas[this_arena].as_mut().unwrap().usage;
            usage.waiting = usage.waiting.saturating_sub(1);
            usage.sent_in = usage.sent_in.max(number);
        }
    }

    /// Takes spare arenas no upload has used for a while. Keep the current
    /// arena ready for the next cut. The caller drops the returned buffers
    /// outside its lock.
    pub(crate) fn trim(&mut self, finished: u64, current_time: u64) -> Vec<ID3D12Resource> {
        let mut released = Vec::new();
        for (index, slot) in self.arenas.iter_mut().enumerate() {
            if Some(index) != self.current
                && slot
                    .as_mut()
                    .is_some_and(|this_slot| this_slot.usage.expired(finished, current_time))
            {
                released.push(slot.take().unwrap().buffer);
            }
        }
        released
    }
}

/// Upload memory a [`Staging::cut`] wants made: an arena, or a buffer of
/// its own of `len` bytes.
pub(crate) struct Want {
    len: u64,
    own: bool,
    name: &'static str,
    made: fn(bool, u64),
}

impl Want {
    /// Length in bytes when this request is for a dedicated buffer (`own == true`).
    pub(crate) fn own_len(&self) -> Option<u64> {
        self.own.then_some(self.len)
    }

    /// Returns this request with an adjusted length (e.g. rounded up with headroom).
    pub(crate) fn with_len(mut self, length: u64) -> Self {
        self.len = length;
        self
    }

    /// Makes it on the host, with no lock of the user's held (the host's
    /// call may wait). `None` if the host made no upload buffer.
    pub(crate) fn make(self) -> Option<Made> {
        let host = host()?;
        let raw_bytes = if self.own { self.len } else { ARENA };
        let (buffer, payload) = host.upload_buffer(Pool::Upload, raw_bytes)?;
        if !self.own {
            let name = self.name;
            crate::host::name(&buffer, || name.into());
        }
        (self.made)(!self.own, raw_bytes);
        Some(Made {
            buffer,
            data: payload,
            own: self.own,
            len: raw_bytes,
        })
    }
}

/// Upload memory made for a [`Want`], for [`Staging::cut_with`].
pub(crate) struct Made {
    buffer: ID3D12Resource,
    data: *mut u8,
    own: bool,
    len: u64,
}

impl Made {
    /// Wraps a reused dedicated upload buffer (`own: true`) from a pool.
    pub(crate) fn own_buffer(buffer: ID3D12Resource, payload: *mut u8, length: u64) -> Self {
        Self {
            buffer,
            data: payload,
            own: true,
            len: length,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_spare_waits_for_every_piece_and_its_last_submission() {
        let mut usage = Usage {
            waiting: 1,
            sent_in: 12,
            idle_since: None,
        };
        assert!(!usage.expired(12, 0));
        assert!(!usage.expired(12, IDLE_MS));
        usage.waiting = 0;
        usage.sent_in = 14;
        assert!(!usage.expired(13, 2 * IDLE_MS));
        let idle_since = 3 * IDLE_MS;
        assert!(!usage.expired(14, idle_since));
        assert!(!usage.expired(14, idle_since + IDLE_MS - 1));
        assert!(usage.expired(14, idle_since + IDLE_MS));
    }

    #[test]
    #[ignore = "requires D3D12 upload buffers"]
    fn trimming_a_spare_preserves_the_indices_of_queued_uploads() {
        let mut staging = Staging::new("test upload", |_, _| {});
        let make = || {
            Want {
                len: ARENA_PIECE_MOST,
                own: false,
                name: "test upload",
                made: |_, _| {},
            }
            .make()
            .unwrap()
        };
        let first = staging.cut_with(ARENA_PIECE_MOST, make()).ok().unwrap();
        for _ in 1..ARENA / ARENA_PIECE_MOST {
            let piece = staging.cut(ARENA_PIECE_MOST).ok().unwrap();
            staging.taken(piece.arena, 7);
        }
        let active = staging.cut_with(ARENA_PIECE_MOST, make()).ok().unwrap();
        assert_eq!(first.arena, Some(0));
        assert_eq!(active.arena, Some(1));

        assert!(staging.trim(7, IDLE_MS).is_empty());
        staging.taken(first.arena, 8);
        assert!(staging.trim(7, IDLE_MS * 2).is_empty());
        assert!(staging.trim(8, IDLE_MS * 3).is_empty());
        let released = staging.trim(8, IDLE_MS * 4);
        assert_eq!(released.as_slice(), &[first.buffer]);
        assert!(staging.arenas[0].is_none());
        staging.taken(active.arena, 9);
        let _ = staging.cut_with(ARENA_PIECE_MOST, make()).ok().unwrap();
        assert_eq!(staging.arenas.len(), 2);
        assert_eq!(staging.arenas[1].as_ref().unwrap().usage.sent_in, 9);
    }
}
