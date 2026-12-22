//! Opt-in observations for heap UAV writes and subsequent indirect reads.

use crate::barriers;
use crate::barriers::Wait;
use crate::flicker;
use crate::host;
use crate::hostmem::Pool;
use crate::queue;
use std::collections::{BTreeSet, VecDeque};
use std::env;
use std::ffi::OsStr;
use std::ptr;
use std::slice;
use std::sync::{Mutex, MutexGuard, OnceLock};
use velo_core::flight;

use crate::host::{HostList, QueueFence};
use crate::shadow::Shadow;
use windows::Win32::Graphics::Direct3D12::{D3D12_RANGE, ID3D12Resource};

pub(crate) const CHUNK_OFFSETS: &str = "792af18f4ca4c474";
pub(crate) fn batch_cull_offsets(shader: &str) -> Option<&'static [(usize, u32)]> {
    // Title view bytes indexed through t252 by the three translated shaders.
    const TREE: &[(usize, u32)] = &[(4, 5920), (5, 32), (5, 64), (5, 96), (5, 128)];
    match shader {
        "55679a0547649d0b" | "89d08e561897d4e5" => Some(TREE),
        "17af15c4015cb4b6" => Some(&TREE[..4]),
        _ => None,
    }
}
const MAX_LIST_NOTES: usize = 128;
const MAX_WRITERS: usize = 128;
const MESH_SAMPLES_PER_FRAME: u32 = 8;

#[derive(Clone, Copy, Debug)]
pub(crate) struct Write {
    pub(crate) frame: u64,
    pub(crate) shader: u64,
    pub(crate) stride: Option<u32>,
    pub(crate) target: Option<(u64, u64)>,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Read {
    pub(crate) frame: u64,
    pub(crate) pso: u128,
    pub(crate) shader: u64,
    pub(crate) kind: u32,
    pub(crate) stride: u32,
    pub(crate) max: u32,
    pub(crate) list: u64,
    pub(crate) copy: u64,
    pub(crate) addr: u64,
    pub(crate) bytes: u64,
    pub(crate) owned: bool,
    pub(crate) unwatched: bool,
    pub(crate) count: bool,
}

#[derive(Clone, Debug)]
pub(crate) struct CullBuffer {
    pub(crate) binding: &'static str,
    pub(crate) slot: u32,
    pub(crate) address: u64,
    pub(crate) bytes: u64,
    pub(crate) copy: Option<u64>,
    pub(crate) copy_gpu: Option<u64>,
    pub(crate) only_held: Option<bool>,
    pub(crate) unwatched: Option<bool>,
}

#[derive(Clone)]
pub(crate) struct CullDispatch {
    pub(crate) title_frame: u64,
    pub(crate) list: u64,
    pub(crate) shader: u64,
    pub(crate) groups: Option<[u32; 3]>,
    pub(crate) indirect: Option<u64>,
    pub(crate) user_data: [Option<u32>; 12],
    pub(crate) buffers: Vec<CullBuffer>,
}

impl CullDispatch {
    pub(crate) fn emit(&self, frame: u64, qpc: u64, submit: u64, submit_qpc: u64) {
        tracing::info!(frame, qpc, submit, submit_qpc, title_frame = self.title_frame, list = self.list,
            shader = %format_args!("{:016x}", self.shader), groups = ?self.groups,
            indirect_args = ?self.indirect, user_data = ?self.user_data,
            s3_texture_fast_clear = crate::barriers::s3_fast_clear_enabled(), "flicker_batch_cull");
        for b in &self.buffers {
            tracing::info!(frame, qpc, submit, list = self.list,
                shader = %format_args!("{:016x}", self.shader), binding = b.binding, slot = b.slot,
                address = b.address, bytes = b.bytes, copy = ?b.copy, copy_gpu = ?b.copy_gpu,
                only_held = ?b.only_held, unwatched = ?b.unwatched, "flicker_batch_cull_buffer");
        }
    }
}

#[derive(Default)]
pub(crate) struct Notes {
    pub(crate) writers: Vec<Write>,
    pub(crate) readers: Vec<Read>,
    pub(crate) culls: Vec<CullDispatch>,
}

impl Notes {
    pub(crate) fn append(&mut self, notes: &Self) {
        self.writers.extend_from_slice(&notes.writers);
        self.readers.extend_from_slice(&notes.readers);
        self.culls.extend_from_slice(&notes.culls);
    }
    pub(crate) fn writer(&mut self, writer: Write) {
        if self.writers.len() < MAX_LIST_NOTES {
            self.writers.push(writer);
        }
    }

    pub(crate) fn reader(&mut self, reader: Read) {
        if self.readers.len() < MAX_LIST_NOTES {
            self.readers.push(reader);
        }
    }
}

#[derive(Default)]
struct History {
    writers: VecDeque<(u64, Write)>,
    samples: Vec<(QueueFence, ID3D12Resource, Read, u64)>,
    sample_quota: (u64, [u32; 2]),
}

fn history() -> MutexGuard<'static, History> {
    static HISTORY: OnceLock<Mutex<History>> = OnceLock::new();
    HISTORY
        .get_or_init(Mutex::default)
        .lock()
        .unwrap_or_else(|error| error.into_inner())
}

/// Separately opt the actual GPU readbacks into a capture. They insert GPU
/// work and are sampled, so normal flicker recording need not perturb timing.
fn mesh_readback_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| opted_in(env::var_os("VELO_FLICKER_MESH_CHECK").as_deref()))
}

fn opted_in(value: Option<&OsStr>) -> bool {
    value.and_then(OsStr::to_str).is_some_and(|this_value| {
        ["1", "true", "on"]
            .iter()
            .any(|enabled| this_value.trim().eq_ignore_ascii_case(enabled))
    })
}

fn next_present() -> u64 {
    queue::presented() + 1
}

fn read_event(refresh: bool) -> &'static str {
    if refresh {
        "flicker_indirect_refresh"
    } else {
        "flicker_indirect_read"
    }
}

pub(crate) struct Submission {
    ordinal: u64,
    present: u64,
    qpc: u64,
    writers: Vec<Write>,
    earlier: Vec<(u64, Write)>,
    readers: Vec<Read>,
    culls: Vec<CullDispatch>,
    cull_copies: BTreeSet<u64>,
}

impl Submission {
    pub(crate) fn new(ordinal: u64, runs: &[&HostList]) -> Option<Self> {
        let mut notes = Notes::default();
        for run in runs {
            run.flicker_indirect_notes(&mut notes);
        }
        let Notes {
            writers,
            readers,
            culls,
        } = notes;
        if writers.is_empty() && readers.is_empty() && culls.is_empty() {
            return None;
        }
        let earlier = if readers.is_empty() {
            Vec::new()
        } else {
            history().writers.iter().copied().collect()
        };
        let cull_copies = culls
            .iter()
            .flat_map(|cull| &cull.buffers)
            .filter_map(|item| item.copy)
            .collect();
        let current = Self {
            ordinal,
            present: next_present(),
            qpc: flight::qpc_now(),
            writers,
            earlier,
            readers,
            culls,
            cull_copies,
        };
        for &reader in &current.readers {
            current.reader(reader, None);
        }
        Some(current)
    }

    /// Publish only after this submission's lists have gone to the queue.
    pub(crate) fn sent(&self) {
        if !self.culls.is_empty() {
            flicker::submitted_culls(self.ordinal, self.qpc, &self.culls);
        }
        let mut history = history();
        for &writer in &self.writers {
            if writer.shader == 0x792af18f4ca4c474 {
                tracing::info!(frame = self.present, present_id = self.present, title_frame = writer.frame,
                    qpc = self.qpc, submit = self.ordinal,
                    shader = CHUNK_OFFSETS, cb2_x = ?writer.stride, title_uav_range = ?writer.target,
                    "flicker_indirect_writer");
            }
            if history.writers.len() == MAX_WRITERS {
                history.writers.pop_front();
            }
            history.writers.push_back((self.ordinal, writer));
        }
    }

    pub(crate) fn refreshed(&self, shadow: &Shadow, from: usize, to: usize, copied: usize) {
        if self.cull_copies.contains(&shadow.id()) {
            tracing::info!(
                submit = self.ordinal,
                qpc = self.qpc,
                copy = shadow.id(),
                refresh_from = from,
                refresh_to = to,
                bytes_copied = copied,
                only_held = shadow.only_held(),
                unwatched = shadow.unwatched(),
                "flicker_batch_cull_refresh"
            );
        }
        for &reader in &self.readers {
            if reader.copy == shadow.id()
                && overlaps(
                    (reader.addr, reader.bytes),
                    (from as u64, (to - from) as u64),
                )
            {
                self.reader(reader, Some((from, to, copied)));
            }
        }
    }

    fn reader(&self, reader: Read, update: Option<(usize, usize, usize)>) {
        let mut possible = None;
        let mut matching = None;
        for &(submit, writer) in self
            .earlier
            .iter()
            .rev()
            .filter(|(n, w)| *n < self.ordinal && w.frame == reader.frame)
        {
            possible.get_or_insert((submit, writer.shader));
            if writer
                .target
                .is_some_and(|target| overlaps((reader.addr, reader.bytes), target))
            {
                matching = Some((submit, writer.shader));
                break;
            }
        }
        let (from, to, bytes_copied) = update.unwrap_or_default();
        let record = if update.is_some() {
            "refresh"
        } else {
            "submit"
        };
        tracing::info!(frame = self.present, present_id = self.present, title_frame = reader.frame,
            record, qpc = self.qpc, submit = self.ordinal, list = reader.list,
            pso = %format_args!("{:032x}", reader.pso), shader = %format_args!("{:016x}", reader.shader),
            kind = reader.kind, stride = reader.stride,
            max = reader.max, count_buffer = reader.count, copy = reader.copy, address = reader.addr,
            bytes = reader.bytes, only_held = reader.owned, unwatched = reader.unwatched,
            earlier_heap_writer = ?possible, earlier_title_range_overlap = ?matching,
            did_refresh = update.is_some(), refresh_from = from, refresh_to = to, bytes_copied,
            "{}", read_event(update.is_some()));
    }
}

fn overlaps((first, length): (u64, u64), (second, another): (u64, u64)) -> bool {
    length > 0
        && another > 0
        && first < second.saturating_add(another)
        && second < first.saturating_add(length)
}

/// Read the first active record without rewriting it or changing the PSO.
/// Budget readbacks across recording threads and retain them until their
/// queue fence completes. A count buffer needs its first count as well.
pub(crate) fn record_check(
    host_list: &HostList,
    source: (&ID3D12Resource, u64),
    total: Option<(&ID3D12Resource, u64)>,
    reader: Read,
) {
    if !mesh_readback_enabled() {
        return;
    }
    {
        let mut current_state = history();
        if current_state.sample_quota.0 != reader.frame {
            current_state.sample_quota = (reader.frame, [0; 2]);
        }
        let bucket = usize::from(reader.kind == 2);
        if current_state.sample_quota.1[bucket] >= MESH_SAMPLES_PER_FRAME
            || current_state.samples.len() >= 128
        {
            return;
        }
        current_state.sample_quota.1[bucket] += 1;
    }
    let Some(readback) = host::host().and_then(|host| host.read_back_buffer(Pool::ReadBack, 16))
    else {
        return;
    };
    barriers::flush(host_list);
    barriers::wait(host_list, Wait::BufferCopyBefore);
    // SAFETY: both live copies were bounds-checked by execute_indirect.
    unsafe {
        host_list
            .list
            .CopyBufferRegion(&readback, 0, source.0, source.1, 12);
        if let Some((counter, displacement)) = total {
            host_list
                .list
                .CopyBufferRegion(&readback, 12, counter, displacement, 4);
        }
    }
    barriers::wait(host_list, Wait::BufferCopyAfter);
    barriers::flush(host_list);
    host_list.keep(&readback);
    host_list.after_signal(move |fence| {
        history()
            .samples
            .push((fence, readback, reader, next_present()))
    });
}

pub(crate) fn poll_mesh() {
    let mut current_state = history();
    current_state.samples.retain(|(fence, buffer, reader, present)| {
        if !fence.is_complete() {
            return true;
        }
        let size = if reader.count { 16 } else { 12 };
        let mut pointer = ptr::null_mut();
        let span = D3D12_RANGE { Begin: 0, End: size };
        // SAFETY: the completion fence orders a live readback of this size.
        if unsafe { buffer.Map(0, Some(&span), Some(&mut pointer)) }.is_ok() && !pointer.is_null() {
            let data_words = unsafe { slice::from_raw_parts(pointer.cast::<u32>(), size / 4) };
            let [x, y, z] = [data_words[0], data_words[1], data_words[2]];
            let active = data_words.get(3).is_none_or(|&data_word| data_word != 0);
            let invalid = active && (x > 65535 || if reader.kind == 2 { y > 65535 || z > 65535 } else { y != 1 || z != 1 });
            let kind = if reader.kind == 2 { "dispatch" } else { "mesh" };
            let event = if reader.kind == 2 { "flicker_dispatch_record" } else { "flicker_mesh_record" };
            tracing::info!(frame = *present, present_id = *present, title_frame = reader.frame,
                qpc = velo_core::flight::qpc_now(), list = reader.list,
                pso = %format_args!("{:032x}", reader.pso), shader = %format_args!("{:016x}", reader.shader),
                kind, address = reader.addr, stride = reader.stride, x, y, z, active, invalid, "{event}");
            unsafe { buffer.Unmap(0, Some(&D3D12_RANGE { Begin: 0, End: 0 })) };
        }
        false
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mesh_readback_runs_only_when_asked_for() {
        assert!(!opted_in(None));
        for off in ["", "0", "false", "off", "no", "2"] {
            assert!(!opted_in(Some(std::ffi::OsStr::new(off))), "{off:?}");
        }
        for enabled in ["1", "true", "ON", " on "] {
            assert!(opted_in(Some(std::ffi::OsStr::new(enabled))), "{enabled:?}");
        }
    }

    #[test]
    fn refresh_rows_carry_their_own_event_so_submit_rows_are_counted_once() {
        assert_eq!(read_event(false), "flicker_indirect_read");
        assert_eq!(read_event(true), "flicker_indirect_refresh");
        assert!(!read_event(true).contains(read_event(false)));
    }
}
