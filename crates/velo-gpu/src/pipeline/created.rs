//! Every pipeline the title creates, kept on disk as the title described
//! it with the containers of its shaders, so that the next start can make
//! the host pipeline of each before the title creates it (`make::listed`).
//!
//! The title creates its whole set while it loads, the same in every run:
//! some 60,000 in its first seconds, before its menu (54,474 vertex and
//! pixel pipelines, its 2,682 compute, 2,829 with a mesh stage), and some
//! 23,500 after the start is pressed, about 23 s before its world's first
//! frame (21,984 of them with a mesh stage: the world's materials); tens
//! more in minutes of play. It never says which of
//! them a place in the world draws with: its own are precompiled, so it
//! creates every permutation and binds what it needs. Compiled anew the
//! second batch takes minutes (3.5 of them on 32 threads) and
//! the title gives it 23 seconds; with this list they are compiled while
//! the menu shows.
//!
//! A record is one creation: its shaders by stage and container hash, then
//! the subobjects of its stream that the graphics state reads
//! (`GraphicsState::read`), as the title passed them, with an input
//! layout's elements and names written out in place of its pointers. A
//! record replayed goes through the same reading as the title's call, so
//! the list outlives a change to how those subobjects are read, and a
//! change to the translator. A subobject type the reading newly takes is
//! not in the records written before: the runs after such a change list
//! those creations again, and the files are then to be deleted for a run
//! to write anew.
//!
//! Three files beside the pipelines' blobs. [`FILE`]: [`TAG`], then each record
//! behind its length. [`SHADERS_FILE`]: the containers the records name.
//! [`QUADS_FILE`]: the keys of the pipelines a draw asked a quad mask
//! variant of, which the title says only at the draw ([`note_quad`]). A
//! run appends what the files lack; creations are told apart by the key a
//! title pipeline has across runs (`make::key_of`: the title's bytes can
//! differ in their padding). The creating thread only puts its record
//! aside ([`note`]); the files are read and written by whoever saves
//! ([`save`]: the blobs' writer, and the end). A run's first save scans the files
//! and works out every record's key, on the saving thread. A file's
//! reading ends at the first record that does not read (one a kill cut
//! short), and the next append writes over it.

use super::SHADERS;
use super::ShaderRegistry;
use super::blobs;
use super::catalog;
use super::make;
use super::shader_hashed;
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::env;
use std::ffi::{CStr, CString};
use std::fs;
use std::fs::{File, OpenOptions};
use std::hash;
use std::io::{self, BufWriter, Seek, SeekFrom, Write};
#[cfg(windows)]
use std::io::{BufRead, BufReader, Read};
use std::mem;
use std::path::Path;
use std::slice;
use std::sync::OnceLock;
use std::sync::{Arc, Mutex};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT;
use windows::core::PCSTR;

use super::Shader;
use super::catalog::{Catalog, ContainerBytes};
use super::host::GraphicsState;
use super::make::{PipelineKey, ShaderKey};

const FILE: &str = "created-pipelines.bin";
const TAG: &[u8; 8] = b"VICPSOS1";
/// The containers of the listed creations' shaders, each behind its length.
const SHADERS_FILE: &str = "created-shaders.bin";
const SHADERS_TAG: &[u8; 8] = b"VICPSHD1";
const CATALOG_BUFFER_CAPACITY: usize = 64 * 1024;
/// The keys of the pipelines a draw asked a quad mask variant of, a line each.
const QUADS_FILE: &str = "quad-pipelines.txt";
/// The keys of the graphics pipelines a draw actually used, a line each.
const DRAWN_FILE: &str = "drawn-pipelines.txt";
const DISPATCHED_COMPUTE_FILE: &str = "dispatched-compute.txt";

/// The stages a record names, by their number in it.
const STAGES: [&str; 8] = [
    "vertex",
    "pixel",
    "domain",
    "hull",
    "geometry",
    "compute",
    "amplification",
    "mesh",
];

/// The input layout's subobject type: the one whose data is pointers.
const INPUT_LAYOUT: u32 = 12;

/// One creation, taken down while the title's description is read.
pub(crate) struct Record {
    /// Per shader: its stage's number, then its container hash.
    shaders: Vec<u8>,
    count: u8,
    /// The subobjects of a stream, each as its type, its length and its
    /// data; `None` for a description that is no stream.
    state: Option<Vec<u8>>,
}

impl Record {
    pub(crate) fn new(stream: bool) -> Record {
        Record {
            shaders: Vec::new(),
            count: 0,
            state: stream.then(Vec::new),
        }
    }

    pub(crate) fn shader(&mut self, this_shader: &Shader) {
        let (Some(stage), Ok(digest)) = (
            STAGES
                .iter()
                .position(|&this_stage| this_stage == this_shader.stage),
            u64::from_str_radix(&this_shader.hash, 16),
        ) else {
            return;
        };
        self.shaders.push(stage as u8);
        self.shaders.extend_from_slice(&digest.to_le_bytes());
        self.count += 1;
    }

    /// Takes down a subobject the graphics state read.
    ///
    /// # Safety
    /// `at` points at a whole subobject of type `kind`, `size` bytes long.
    pub(crate) unsafe fn subobject(&mut self, category: u32, location: *const u8, size: usize) {
        let Some(current_state) = &mut self.state else {
            return;
        };
        let mut payload = Vec::new();
        if category == INPUT_LAYOUT {
            // SAFETY: an input layout's description lies at +8; its
            // elements and their names are the title's, alive for the call.
            unsafe {
                let layout = location
                    .add(8)
                    .cast::<D3D12_INPUT_LAYOUT_DESC>()
                    .read_unaligned();
                if layout.pInputElementDescs.is_null() {
                    return;
                }
                let elements =
                    slice::from_raw_parts(layout.pInputElementDescs, layout.NumElements as usize);
                payload.extend_from_slice(&layout.NumElements.to_le_bytes());
                for element in elements {
                    let name = CStr::from_ptr(element.SemanticName.0.cast()).to_bytes();
                    payload.extend_from_slice(&(name.len() as u32).to_le_bytes());
                    payload.extend_from_slice(name);
                    for field in [
                        element.SemanticIndex,
                        element.Format.0 as u32,
                        element.InputSlot,
                        element.AlignedByteOffset,
                        element.InputSlotClass.0 as u32,
                        element.InstanceDataStepRate,
                    ] {
                        payload.extend_from_slice(&field.to_le_bytes());
                    }
                }
            }
        } else {
            // SAFETY: the caller's subobject; its data begins at +4.
            payload.extend_from_slice(unsafe {
                slice::from_raw_parts(location.add(4), size.saturating_sub(4))
            });
        }
        current_state.extend_from_slice(&category.to_le_bytes());
        current_state.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        current_state.extend_from_slice(&payload);
    }

    fn body(&self) -> Vec<u8> {
        let mut content = vec![self.count];
        content.extend_from_slice(&self.shaders);
        content.push(u8::from(self.state.is_some()));
        content.extend_from_slice(self.state.as_deref().unwrap_or_default());
        content
    }
}

/// This run's creations: their keys and their shaders' hashes, and what
/// of them is not looked up in the files yet (records by key, containers
/// by hash); and the pipelines a draw asked a quad mask variant of.
#[derive(Default)]
struct Noted {
    keys: HashSet<String>,
    fresh: Vec<(String, Vec<u8>)>,
    shaders: HashSet<String>,
    fresh_shaders: Vec<Arc<Shader>>,
    quads: HashSet<String>,
    fresh_quads: Vec<String>,
    drawn: HashSet<String>,
    fresh_drawn: Vec<String>,
    dispatched: HashSet<String>,
    fresh_dispatched: Vec<String>,
}

impl Noted {
    fn note(&mut self, lookup_key: &str, record: &Record, shaders: &[Arc<Shader>]) {
        if self.keys.insert(lookup_key.to_owned()) {
            self.fresh.push((lookup_key.to_owned(), record.body()));
            for shader in shaders {
                if self.shaders.insert(shader.hash.clone()) {
                    self.fresh_shaders.push(Arc::clone(shader));
                }
            }
        }
    }
}

static NOTED: Mutex<Option<Noted>> = Mutex::new(None);

/// The title created the pipeline with `key`, described by `record`, of
/// `shaders`: put aside for the next save, with the containers of its
/// shaders, if this run has not seen the key. Nothing is kept without a
/// cache folder.
pub(crate) fn note(lookup_key: &str, record: &Record, shaders: &[Arc<Shader>]) {
    if blobs::dir().is_none() {
        return;
    }
    let mut noted = NOTED.lock().unwrap_or_else(|error| error.into_inner());
    noted
        .get_or_insert_with(Noted::default)
        .note(lookup_key, record, shaders);
}

/// A draw asked for the quad mask variant of the pipeline with `key`.
pub(crate) fn note_quad(lookup_key: &str) {
    if blobs::dir().is_none() {
        return;
    }
    let mut noted = NOTED.lock().unwrap_or_else(|error| error.into_inner());
    let noted = noted.get_or_insert_with(Noted::default);
    if noted.quads.insert(lookup_key.to_owned()) {
        noted.fresh_quads.push(lookup_key.to_owned());
    }
}

/// A draw asked for the graphics pipeline with `key` (called at most once per
/// pipeline per run from `make::ready`).
pub(crate) fn note_drawn(lookup_key: &str) {
    if blobs::dir().is_none() {
        return;
    }
    let mut noted = NOTED.lock().unwrap_or_else(|error| error.into_inner());
    let noted = noted.get_or_insert_with(Noted::default);
    if noted.drawn.insert(lookup_key.to_owned()) {
        noted.fresh_drawn.push(lookup_key.to_owned());
    }
}

pub(crate) fn note_dispatched_compute(lookup_key: &str) {
    if blobs::dir().is_none() {
        return;
    }
    let mut noted = NOTED.lock().unwrap_or_else(|error| error.into_inner());
    let noted = noted.get_or_insert_with(Noted::default);
    if noted.dispatched.insert(lookup_key.to_owned()) {
        noted.fresh_dispatched.push(lookup_key.to_owned());
    }
}

/// Whether anything waits for a save.
pub(crate) fn waiting() -> bool {
    NOTED
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .as_ref()
        .is_some_and(|noted| {
            !noted.fresh.is_empty()
                || !noted.fresh_shaders.is_empty()
                || !noted.fresh_quads.is_empty()
                || !noted.fresh_drawn.is_empty()
                || !noted.fresh_dispatched.is_empty()
        })
}

/// The files as the saves of this run know them: the keys of the list's
/// records, the hashes of the stored containers, each file's length up to
/// its last whole record, the pipelines with a quad mask variant, and the
/// graphics pipelines draws asked for.
struct Disk {
    keys: HashSet<PipelineKey>,
    whole: u64,
    shaders: HashSet<ShaderKey>,
    shaders_whole: u64,
    quads: HashSet<String>,
    drawn: KeyLog,
    dispatched: KeyLog,
}

#[derive(Default)]
struct KeyLog {
    keys: HashSet<String>,
    whole: u64,
}

static DISK: Mutex<Option<Disk>> = Mutex::new(None);

impl Disk {
    fn read(folder: &Path) -> io::Result<Self> {
        let mut keys = HashSet::new();
        let mut entire = 0;
        Catalog::visit(&folder.join(FILE), |raw_bytes| {
            let mut states = HashMap::new();
            entire = visit_listed(raw_bytes, |record| {
                let graphics = record.intern_graphics(&mut states);
                keys.insert(PipelineKey::parse(&record.key_with(graphics.as_deref())));
            });
        })?;
        let (shaders, shaders_whole) =
            index_shaders(&folder.join(SHADERS_FILE), ShaderKey::from_digest)?;
        Ok(Self {
            keys,
            whole: entire,
            shaders,
            shaders_whole,
            quads: read_key_file(folder, QUADS_FILE),
            // Index drawn keys on their first save, independently of the shader catalog.
            drawn: KeyLog::default(),
            dispatched: KeyLog::default(),
        })
    }
}

impl KeyLog {
    fn append(&mut self, file_path: &Path, waiting: &mut Vec<String>) -> io::Result<()> {
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(file_path)?;
        // A failed write can leave whole keys before a torn one. Re-index on the
        // first nonempty file or a changed length. Normal saves reuse the index.
        if file.metadata()?.len() != self.whole {
            let raw_bytes = fs::read(file_path)?;
            let (keys, entire) = drawn_index(&raw_bytes);
            let mut finish = entire as u64;
            if entire != raw_bytes.len() {
                // Windows append handles cannot truncate. Refuse to trim a file
                // that changed while we were reading it.
                let repair = OpenOptions::new().write(true).open(file_path)?;
                if repair.metadata()?.len() != raw_bytes.len() as u64 {
                    return Err(io::Error::other(
                        "pipeline key history changed during recovery",
                    ));
                }
                repair.set_len(finish)?;
            } else if !raw_bytes.is_empty() && !raw_bytes.ends_with(b"\n") {
                file.write_all(b"\n")?;
                finish += 1;
            }
            self.keys = keys;
            self.whole = finish;
        }
        waiting.retain(|lookup_key| !self.keys.contains(lookup_key));
        let batch: String = waiting
            .iter()
            .map(|lookup_key| format!("{lookup_key}\n"))
            .collect();
        file.write_all(batch.as_bytes())?;
        self.whole += batch.len() as u64;
        Ok(())
    }

    fn save(
        &mut self,
        file_path: &Path,
        mut waiting: Vec<String>,
    ) -> Result<(), (io::Error, Vec<String>)> {
        if waiting
            .iter()
            .all(|lookup_key| self.keys.contains(lookup_key))
        {
            return Ok(());
        }
        match self.append(file_path, &mut waiting) {
            Ok(()) => {
                self.keys.extend(waiting);
                Ok(())
            }
            Err(error) => Err((error, waiting)),
        }
    }
}

fn open_at(file_path: &Path, entire: u64) -> io::Result<File> {
    let mut file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(file_path)?;
    // A clean catalog is appended without truncating an active read-only view.
    if file.metadata()?.len() != entire {
        file.set_len(entire)?;
    }
    file.seek(SeekFrom::Start(entire))?;
    Ok(file)
}

fn buffered_writer<W: Write>(file: W) -> BufWriter<W> {
    BufWriter::with_capacity(CATALOG_BUFFER_CAPACITY, file)
}

/// Writes `bodies`, each behind its length, at `whole` of the file at
/// `path` (behind `tag` in a new file); the file's length then.
fn append<'a>(
    file_path: &Path,
    entire: u64,
    marker: &[u8; 8],
    bodies: impl Iterator<Item = &'a [u8]>,
) -> io::Result<u64> {
    append_records(open_at(file_path, entire)?, entire, marker, bodies)
}

fn append_records<'a>(
    file: File,
    entire: u64,
    marker: &[u8; 8],
    bodies: impl Iterator<Item = &'a [u8]>,
) -> io::Result<u64> {
    let mut output = buffered_writer(file);
    let finish = write_records(&mut output, entire, marker, bodies).and_then(|finish| {
        output.flush()?;
        Ok(finish)
    });
    // Discard any unwritten buffer after an error. The next append starts
    // at the last synced boundary and rewrites the batch from there.
    let (file, _) = output.into_parts();
    let finish = finish?;
    file.sync_data()?;
    Ok(finish)
}

fn write_records<'a>(
    output: &mut impl Write,
    mut entire: u64,
    marker: &[u8; 8],
    bodies: impl Iterator<Item = &'a [u8]>,
) -> io::Result<u64> {
    if entire == 0 {
        output.write_all(marker)?;
        entire = marker.len() as u64;
    }
    for content in bodies {
        let length = u32::try_from(content.len()).map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "pipeline catalog record exceeds u32 length",
            )
        })?;
        output.write_all(&length.to_le_bytes())?;
        output.write_all(content)?;
        entire += 4 + u64::from(length);
    }
    Ok(entire)
}

fn append_shaders(file_path: &Path, entire: u64, shaders: &[Arc<Shader>]) -> io::Result<u64> {
    let bodies = shaders.iter().map(|shader| shader.container.as_slice());
    match open_at(file_path, entire) {
        Ok(file) => append_records(file, entire, SHADERS_TAG, bodies),
        #[cfg(windows)]
        Err(error)
            if entire >= SHADERS_TAG.len() as u64
                && error.raw_os_error()
                    == Some(windows_sys::Win32::Foundation::ERROR_USER_MAPPED_FILE as i32) =>
        {
            resume_mapped_append(file_path, entire, bodies)
        }
        Err(error) => Err(error),
    }
}

#[cfg(windows)]
fn resume_mapped_append<'a>(
    file_path: &Path,
    entire: u64,
    bodies: impl Iterator<Item = &'a [u8]>,
) -> io::Result<u64> {
    // A failed append can leave a torn tail after a still-mapped clean prefix.
    // Verify that the tail matches the retried batch, then append only the
    // missing bytes. Never truncate or overwrite bytes in a live view.
    struct Resume {
        prefix: BufReader<io::Take<File>>,
        out: BufWriter<File>,
    }

    impl Write for Resume {
        fn write(&mut self, raw_bytes: &[u8]) -> io::Result<usize> {
            let prefix = self.prefix.fill_buf()?;
            if prefix.is_empty() {
                if self.prefix.get_ref().limit() != 0 {
                    return Err(io::Error::other(
                        "shader catalog changed during append retry",
                    ));
                }
                return self.out.write(raw_bytes);
            }
            let length = prefix.len().min(raw_bytes.len());
            if prefix[..length] != raw_bytes[..length] {
                return Err(io::Error::other(
                    "shader catalog tail does not match the append retry",
                ));
            }
            self.prefix.consume(length);
            Ok(length)
        }

        fn flush(&mut self) -> io::Result<()> {
            self.out.flush()
        }
    }

    let mut input = File::open(file_path)?;
    let length = input.metadata()?.len();
    let Some(stored) = length.checked_sub(entire) else {
        return Err(io::Error::other(
            "shader catalog shrank during append retry",
        ));
    };
    input.seek(SeekFrom::Start(entire))?;
    let output = OpenOptions::new().append(true).open(file_path)?;
    if output.metadata()?.len() != length {
        return Err(io::Error::other(
            "shader catalog changed during append retry",
        ));
    }
    let mut resume = Resume {
        prefix: BufReader::new(input.take(stored)),
        out: buffered_writer(output),
    };
    let finish = write_records(&mut resume, entire, SHADERS_TAG, bodies).and_then(|finish| {
        if finish < length {
            return Err(io::Error::other(
                "shader catalog tail exceeds the append retry",
            ));
        }
        resume.flush()?;
        Ok(finish)
    });
    let (file, _) = resume.out.into_parts();
    let finish = finish?;
    file.sync_data()?;
    Ok(finish)
}

/// Appends what was put aside and the files lack: the containers first,
/// so that the list names no shader the store has not. How many creations
/// it wrote and how many the list holds then; `None` with no cache folder
/// or nothing put aside. What a failed write leaves unwritten is put aside
/// again.
#[inline(never)]
pub(crate) fn save() -> Option<io::Result<(usize, usize)>> {
    let folder = blobs::dir()?;
    // Held over the writes: one save at a time.
    let mut disk = DISK.lock().unwrap_or_else(|error| error.into_inner());
    save_to(folder, &mut disk, &NOTED, append_shaders)
}

fn save_to(
    folder: &Path,
    disk: &mut Option<Disk>,
    noted: &Mutex<Option<Noted>>,
    append_shaders: impl FnOnce(&Path, u64, &[Arc<Shader>]) -> io::Result<u64>,
) -> Option<io::Result<(usize, usize)>> {
    let (renewed, fresh_shaders, fresh_quads, fresh_drawn, fresh_dispatched) = {
        let mut noted = noted
            .lock()
            .unwrap_or_else(|this_error| this_error.into_inner());
        let noted = noted.as_mut()?;
        (
            mem::take(&mut noted.fresh),
            mem::take(&mut noted.fresh_shaders),
            mem::take(&mut noted.fresh_quads),
            mem::take(&mut noted.fresh_drawn),
            mem::take(&mut noted.fresh_dispatched),
        )
    };
    if renewed.is_empty()
        && fresh_shaders.is_empty()
        && fresh_quads.is_empty()
        && fresh_drawn.is_empty()
        && fresh_dispatched.is_empty()
    {
        return None;
    }
    let put_back = |mut new_shaders: Vec<_>,
                    updated,
                    new_quads: Vec<String>,
                    new_drawn: Vec<String>,
                    new_dispatched: Vec<String>| {
        if let Some(noted) = noted
            .lock()
            .unwrap_or_else(|this_error| this_error.into_inner())
            .as_mut()
        {
            if !new_shaders.is_empty() {
                // Retry the same shader prefix even if new records arrived during the write.
                new_shaders.append(&mut noted.fresh_shaders);
                noted.fresh_shaders = new_shaders;
            }
            noted.fresh.extend::<Vec<_>>(updated);
            noted.fresh_quads.extend(new_quads);
            noted.fresh_drawn.extend(new_drawn);
            noted.fresh_dispatched.extend(new_dispatched);
        }
    };
    let disk = match disk {
        Some(disk) => disk,
        slot => match Disk::read(folder) {
            Ok(index) => slot.insert(index),
            Err(error) => {
                put_back(
                    fresh_shaders,
                    renewed,
                    fresh_quads,
                    fresh_drawn,
                    fresh_dispatched,
                );
                return Some(Err(error));
            }
        },
    };
    let new_shaders: Vec<_> = fresh_shaders
        .into_iter()
        .filter(|fresh_shader| !disk.shaders.contains(&ShaderKey::parse(&fresh_shader.hash)))
        .collect();
    let updated: Vec<_> = renewed
        .into_iter()
        .filter(|(lookup_key, _)| !disk.keys.contains(&PipelineKey::parse(lookup_key)))
        .collect();
    let new_quads: Vec<_> = fresh_quads
        .into_iter()
        .filter(|lookup_key| !disk.quads.contains(lookup_key))
        .collect();
    let new_drawn = fresh_drawn;
    let new_dispatched = fresh_dispatched;
    if !new_shaders.is_empty() {
        match append_shaders(&folder.join(SHADERS_FILE), disk.shaders_whole, &new_shaders) {
            Ok(entire) => {
                disk.shaders_whole = entire;
                disk.shaders.extend(
                    new_shaders
                        .iter()
                        .map(|new_shader| ShaderKey::parse(&new_shader.hash)),
                );
            }
            Err(this_error) => {
                put_back(new_shaders, updated, new_quads, new_drawn, new_dispatched);
                return Some(Err(this_error));
            }
        }
    }
    if !updated.is_empty() {
        match append(
            &folder.join(FILE),
            disk.whole,
            TAG,
            updated.iter().map(|(_, content)| content.as_slice()),
        ) {
            Ok(entire) => disk.whole = entire,
            Err(this_error) => {
                put_back(Vec::new(), updated, new_quads, new_drawn, new_dispatched);
                return Some(Err(this_error));
            }
        }
    }
    let total = updated.len();
    disk.keys.extend(
        updated
            .into_iter()
            .map(|(lookup_key, _)| PipelineKey::parse(&lookup_key)),
    );
    if !new_quads.is_empty() {
        let stored = OpenOptions::new()
            .create(true)
            .append(true)
            .open(folder.join(QUADS_FILE))
            .and_then(|mut file| {
                file.write_all(
                    new_quads
                        .iter()
                        .map(|lookup_key| format!("{lookup_key}\n"))
                        .collect::<String>()
                        .as_bytes(),
                )
            });
        match stored {
            Ok(()) => disk.quads.extend(new_quads),
            Err(this_error) => {
                put_back(Vec::new(), Vec::new(), new_quads, new_drawn, new_dispatched);
                return Some(Err(this_error));
            }
        }
    }
    if let Err((e, new_drawn)) = disk.drawn.save(&folder.join(DRAWN_FILE), new_drawn) {
        put_back(
            Vec::new(),
            Vec::new(),
            Vec::new(),
            new_drawn,
            new_dispatched,
        );
        return Some(Err(e));
    }
    if let Err((e, new_dispatched)) = disk
        .dispatched
        .save(&folder.join(DISPATCHED_COMPUTE_FILE), new_dispatched)
    {
        put_back(
            Vec::new(),
            Vec::new(),
            Vec::new(),
            Vec::new(),
            new_dispatched,
        );
        return Some(Err(e));
    }
    Some(Ok((total, disk.keys.len())))
}

#[cfg(test)]
fn shader_index(file_path: &Path) -> io::Result<(HashSet<String>, u64)> {
    index_shaders(file_path, |full| full.to_hex()[..16].to_owned())
}

fn index_shaders<K: Eq + hash::Hash>(
    file_path: &Path,
    lookup_key: impl Fn(blake3::Hash) -> K,
) -> io::Result<(HashSet<K>, u64)> {
    let mut shaders = HashSet::new();
    let mut entire = 0;
    Catalog::visit(file_path, |raw_bytes| {
        entire = visit_shaders(raw_bytes, |full, _| {
            shaders.insert(lookup_key(full));
        });
    })?;
    Ok((shaders, entire))
}

/// Visit only complete records, hashing each container once from its actual bytes.
fn visit_shaders<'a>(raw_bytes: &'a [u8], mut visit: impl FnMut(blake3::Hash, &'a [u8])) -> u64 {
    visit_shader_records(raw_bytes, |container| {
        visit(blake3::hash(container), container)
    })
}

fn visit_shader_records<'a>(raw_bytes: &'a [u8], mut visit: impl FnMut(&'a [u8])) -> u64 {
    if !raw_bytes.starts_with(SHADERS_TAG) {
        return 0;
    }
    let mut location = Reader(&raw_bytes[SHADERS_TAG.len()..]);
    let mut entire = SHADERS_TAG.len();
    while let Some(container) = location
        .u32()
        .and_then(|length| location.bytes(length as usize))
    {
        entire += 4 + container.len();
        visit(container);
    }
    entire as u64
}

/// Reads every distinct console shader container stored in a `created-shaders.bin` catalog.
pub fn read_shader_containers(file_path: &Path) -> io::Result<Vec<Vec<u8>>> {
    let mut visited = HashSet::new();
    let mut output = Vec::new();
    Catalog::visit(file_path, |raw_bytes| {
        let _ = visit_shaders(raw_bytes, |full, container| {
            if visited.insert(*full.as_bytes()) {
                output.push(container.to_vec());
            }
        });
    })?;
    Ok(output)
}

pub(super) fn container_catalog() -> Arc<Catalog> {
    // Keep the writer from truncating a torn file while it is being mapped
    // and checked. Afterwards only a clean, append-only view can stay live.
    let _disk = DISK.lock().unwrap_or_else(|error| error.into_inner());
    Arc::new(
        blobs::dir()
            .and_then(|folder| {
                Catalog::open(&folder.join(SHADERS_FILE), |raw_bytes| {
                    visit_shader_records(raw_bytes, |_| {})
                })
                .ok()
            })
            .unwrap_or_else(Catalog::empty),
    )
}

pub(super) fn guest_shader_mmap() -> bool {
    catalog::parse_mmap(env::var("VELO_GUEST_SHADER_MMAP").ok().as_deref())
}

/// The listed thread owns this index. Many recipes name the same shader: a
/// repeat should neither hash its bytes again nor contend with live creations.
pub(super) struct ListedShaders<'a>(
    HashMap<String, (blake3::Hash, &'a [u8], Option<Arc<Shader>>)>,
    Option<&'a Arc<Catalog>>,
);

impl<'a> ListedShaders<'a> {
    fn new(raw_bytes: &'a [u8]) -> Self {
        let mut entries = HashMap::new();
        visit_shaders(raw_bytes, |full, container| {
            entries.insert(full.to_hex()[..16].to_owned(), (full, container, None));
        });
        Self(entries, None)
    }

    pub(super) fn from_catalog(catalog: &'a Arc<Catalog>, borrow_mapped: bool) -> Self {
        let mut listed = Self::new(catalog.bytes());
        if borrow_mapped && catalog.mapped() && catalog.len() as u64 == catalog.full_len() {
            listed.1 = Some(catalog);
        }
        listed
    }

    pub(super) fn resolve(&mut self, stage: &'static str, short: &str) -> Option<Arc<Shader>> {
        self.resolve_in(&SHADERS, stage, short)
    }

    fn resolve_in(
        &mut self,
        registry: &ShaderRegistry,
        stage: &'static str,
        short: &str,
    ) -> Option<Arc<Shader>> {
        let (full, raw_bytes, retained) = self.0.get_mut(short)?;
        Some(
            retained
                .get_or_insert_with(|| {
                    shader_hashed(registry, stage, raw_bytes, *full, || {
                        if let Some(catalog) = self.1 {
                            // This record was indexed from a subslice of this catalog.
                            let begin = raw_bytes.as_ptr().addr() - catalog.bytes().as_ptr().addr();
                            ContainerBytes::Mapped {
                                catalog: catalog.clone(),
                                start: begin,
                                len: raw_bytes.len(),
                            }
                        } else {
                            ContainerBytes::Owned(Arc::from(*raw_bytes))
                        }
                    })
                })
                .clone(),
        )
    }
}

/// The keys of the pipelines a draw of some run asked a quad mask variant
/// of.
pub(crate) fn quads() -> HashSet<String> {
    let local = blobs::dir().map_or_else(HashSet::new, |folder| read_key_file(folder, QUADS_FILE));
    seeded(local, |random_seed| random_seed.quads)
}

/// The keys of the graphics pipelines draws of earlier runs asked for.
pub(crate) fn drawn() -> HashSet<String> {
    let local = blobs::dir()
        .and_then(|folder| fs::read(folder.join(DRAWN_FILE)).ok())
        .map_or_else(HashSet::new, |raw_bytes| drawn_index(&raw_bytes).0);
    seeded(local, |random_seed| random_seed.drawn)
}

pub(crate) fn dispatched_compute() -> HashSet<String> {
    blobs::dir()
        .and_then(|folder| fs::read(folder.join(DISPATCHED_COMPUTE_FILE)).ok())
        .map_or_else(HashSet::new, |raw_bytes| drawn_index(&raw_bytes).0)
}

struct Seed {
    drawn: &'static str,
    quads: &'static str,
}

static SEED: OnceLock<Seed> = OnceLock::new();

/// Adds the build's shipped drawn and quad mask variant keys, one per line,
/// to those the cache lists, unless `VELO_SEED_PIPELINES=0`. Only the
/// cache's own keys are written back.
pub fn seed_pipelines(drawn: &'static str, quads: &'static str) {
    if SEED.set(Seed { drawn, quads }).is_ok() {
        tracing::info!(
            drawn = drawn.lines().count(),
            quads = quads.lines().count(),
            on = seeding(),
            "pipelines: the build's seed of drawn pipelines (VELO_SEED_PIPELINES=0 to disable)"
        );
    }
}

fn seeding() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| parse_seeding(env::var("VELO_SEED_PIPELINES").ok().as_deref()))
}

fn parse_seeding(value: Option<&str>) -> bool {
    !matches!(
        value.map(|v| v.trim().to_ascii_lowercase()).as_deref(),
        Some("0" | "false" | "off")
    )
}

fn seeded(local: HashSet<String>, choice: impl FnOnce(&Seed) -> &'static str) -> HashSet<String> {
    match SEED.get() {
        Some(random_seed) => with_seed(local, choice(random_seed), seeding()),
        None => local,
    }
}

fn with_seed(mut keys: HashSet<String>, random_seed: &str, enabled: bool) -> HashSet<String> {
    if enabled {
        keys.extend(
            random_seed
                .lines()
                .filter(|text_line| !text_line.is_empty())
                .map(str::to_owned),
        );
    }
    keys
}

/// make::key_of emits 32 hex digits. Only a short hex suffix is a torn key.
/// Preserve complete keys without LF and leave unfamiliar records intact.
fn drawn_index(raw_bytes: &[u8]) -> (HashSet<String>, usize) {
    let begin = raw_bytes
        .iter()
        .rposition(|&byte| byte == b'\n')
        .map_or(0, |value| value + 1);
    let tail = &raw_bytes[begin..];
    let partial = !tail.is_empty() && tail.len() < 32 && tail.iter().all(u8::is_ascii_hexdigit);
    let entire = if partial { begin } else { raw_bytes.len() };
    let keys = raw_bytes[..entire]
        .split(|&b| b == b'\n')
        .filter_map(|text_line| std::str::from_utf8(text_line).ok())
        .map(str::trim)
        .filter(|text_line| !text_line.is_empty())
        .map(str::to_owned)
        .collect();
    (keys, entire)
}

fn read_key_file(folder: &Path, file: &str) -> HashSet<String> {
    let listed = fs::read_to_string(folder.join(file)).unwrap_or_default();
    listed
        .lines()
        .map(str::trim)
        .filter(|item| !item.is_empty())
        .map(str::to_owned)
        .collect()
}

/// The catalog's exact serialized subobjects, borrowed for one scan.
pub(super) type GraphicsStates<'a> = HashMap<&'a [u8], Arc<GraphicsState>>;

/// One creation read back from the file.
pub(crate) struct Listed<'a> {
    /// Stage and container hash, as `Shader` has them.
    pub(crate) shaders: Vec<(&'static str, String)>,
    /// Complete serialized subobjects. Only tests collect owned records.
    state: Option<Cow<'a, [u8]>>,
}

impl<'a> Listed<'a> {
    pub(super) fn intern_graphics(
        &self,
        states: &mut GraphicsStates<'a>,
    ) -> Option<Arc<GraphicsState>> {
        match self.state.as_ref()? {
            Cow::Borrowed(raw_bytes) => Some(
                states
                    .entry(raw_bytes)
                    .or_insert_with(|| Arc::new(Self::decode_graphics(raw_bytes)))
                    .clone(),
            ),
            // The scan's index borrows its keys. An owned record can be dropped independently.
            Cow::Owned(raw_bytes) => Some(Arc::new(Self::decode_graphics(raw_bytes))),
        }
    }

    /// The graphics state the title's call made of these subobjects.
    fn decode_graphics(raw_bytes: &[u8]) -> GraphicsState {
        let mut graphics = GraphicsState::default();
        let mut location = Reader(raw_bytes);
        while let Some((category, payload)) = location.subobject() {
            if category == INPUT_LAYOUT {
                let Some((names, elements)) = input_layout(payload) else {
                    continue;
                };
                let layout = D3D12_INPUT_LAYOUT_DESC {
                    pInputElementDescs: elements.as_ptr(),
                    NumElements: elements.len() as u32,
                };
                let mut subobject = [0u64; 3];
                subobject[0] = u64::from(category);
                // SAFETY: the layout fits at +8 of the 24 bytes; the state
                // copies the elements and their names (`names` and
                // `elements` live until after the call).
                unsafe {
                    subobject
                        .as_mut_ptr()
                        .cast::<u8>()
                        .add(8)
                        .cast::<D3D12_INPUT_LAYOUT_DESC>()
                        .write_unaligned(layout);
                    graphics.read(category, subobject.as_ptr().cast());
                }
                drop(names);
            } else {
                // The type, then the data as the title had it at +4; the
                // room of the largest subobject, so a short record reads
                // zeros.
                let mut subobject = [0u8; 4 + 336];
                subobject[..4].copy_from_slice(&category.to_le_bytes());
                let length = payload.len().min(336);
                subobject[4..4 + length].copy_from_slice(&payload[..length]);
                // SAFETY: a whole subobject of any type the state reads.
                unsafe { graphics.read(category, subobject.as_ptr()) };
            }
        }
        graphics
    }

    /// The key the title pipeline has across runs (`make::key_of`).
    pub(super) fn key_with(&self, graphics: Option<&GraphicsState>) -> String {
        make::key_of(
            self.shaders
                .iter()
                .map(|(stage, digest)| (*stage, digest.as_str())),
            graphics,
        )
    }

    #[cfg(test)]
    fn key(&self) -> String {
        self.key_with(self.state.as_deref().map(Self::decode_graphics).as_ref())
    }
}

/// An input layout's names and elements from a record's data.
fn input_layout(payload: &[u8]) -> Option<(Vec<CString>, Vec<D3D12_INPUT_ELEMENT_DESC>)> {
    let mut location = Reader(payload);
    let total = location.u32()?;
    let mut names = Vec::new();
    let mut fields = Vec::new();
    for _ in 0..total {
        let length = location.u32()? as usize;
        names.push(CString::new(location.bytes(length)?).ok()?);
        fields.push([
            location.u32()?,
            location.u32()?,
            location.u32()?,
            location.u32()?,
            location.u32()?,
            location.u32()?,
        ]);
    }
    let elements = names
        .iter()
        .zip(fields)
        .map(|(name, field)| D3D12_INPUT_ELEMENT_DESC {
            SemanticName: PCSTR(name.as_ptr().cast()),
            SemanticIndex: field[0],
            Format: DXGI_FORMAT(field[1] as i32),
            InputSlot: field[2],
            AlignedByteOffset: field[3],
            InputSlotClass: D3D12_INPUT_CLASSIFICATION(field[4] as i32),
            InstanceDataStepRate: field[5],
        })
        .collect();
    Some((names, elements))
}

struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn bytes(&mut self, length: usize) -> Option<&'a [u8]> {
        let (claimed, remainder) = self.0.split_at_checked(length)?;
        self.0 = remainder;
        Some(claimed)
    }

    fn u8(&mut self) -> Option<u8> {
        self.bytes(1).map(|byte| byte[0])
    }

    fn u32(&mut self) -> Option<u32> {
        self.bytes(4)
            .and_then(|value| value.try_into().ok())
            .map(u32::from_le_bytes)
    }

    fn subobject(&mut self) -> Option<(u32, &'a [u8])> {
        let category = self.u32()?;
        let length = self.u32()? as usize;
        Some((category, self.bytes(length)?))
    }

    fn u64(&mut self) -> Option<u64> {
        self.bytes(8)
            .and_then(|value| value.try_into().ok())
            .map(u64::from_le_bytes)
    }
}

/// One record's body.
fn listed(content: &[u8]) -> Option<Listed<'_>> {
    let mut location = Reader(content);
    let mut shaders = Vec::new();
    for _ in 0..location.u8()? {
        let stage = *STAGES.get(usize::from(location.u8()?))?;
        shaders.push((stage, format!("{:016x}", location.u64()?)));
    }
    let current_state = match location.u8()? {
        0 => None,
        _ => {
            let raw_bytes = location.0;
            while !location.0.is_empty() {
                location.subobject()?;
            }
            Some(Cow::Borrowed(raw_bytes))
        }
    };
    Some(Listed {
        shaders,
        state: current_state,
    })
}

/// Visits each valid recipe in file order, returning the append boundary.
/// Process one at a time so the decoded graphics state of every earlier
/// recipe does not accumulate while the pending pipelines are made.
fn visit_listed<'a>(raw_bytes: &'a [u8], mut visit: impl FnMut(Listed<'a>)) -> u64 {
    if !raw_bytes.starts_with(TAG) {
        return 0;
    }
    let mut location = Reader(&raw_bytes[TAG.len()..]);
    let mut entire = TAG.len();
    while let Some(record) = location
        .u32()
        .and_then(|length| Some((length, location.bytes(length as usize)?)))
        .and_then(|(length, content)| listed(content).map(|item| (length, item)))
    {
        entire += 4 + record.0 as usize;
        visit(record.1);
    }
    entire as u64
}

#[cfg(test)]
fn parse(raw_bytes: &[u8]) -> (Vec<Listed<'static>>, u64) {
    let mut records = Vec::new();
    let entire = visit_listed(raw_bytes, |record| {
        records.push(Listed {
            shaders: record.shaders,
            state: record
                .state
                .map(|current_state| Cow::Owned(current_state.into_owned())),
        })
    });
    (records, entire)
}

/// Visits every saved creation, or nothing without a catalog file.
pub(super) fn visit_list(
    mut visit: impl for<'a> FnMut(Listed<'a>, &mut GraphicsStates<'a>),
) -> (u64, bool) {
    blobs::dir()
        .and_then(|folder| {
            Catalog::visit(&folder.join(FILE), |raw_bytes| {
                let mut states = HashMap::new();
                visit_listed(raw_bytes, |listed| visit(listed, &mut states));
            })
            .ok()
        })
        .unwrap_or_default()
}

#[cfg(test)]
#[path = "created/tests.rs"]
mod registration_tests;

#[cfg(test)]
#[path = "created/retry_tests.rs"]
mod retry_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mapped_and_owned_catalogs_resolve_the_same_keys_and_recipes() {
        let folder =
            std::env::temp_dir().join(format!("velo-mapped-catalog-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let file_path = folder.join(FILE);
        let open = |mmap| {
            Catalog::open_with(&file_path, mmap, |raw_bytes| {
                visit_listed(raw_bytes, |_| {})
            })
            .unwrap()
        };
        assert!(open(true).bytes().is_empty());
        std::fs::write(&file_path, []).unwrap();
        assert_eq!(open(true).len(), 0);

        let recipe = [0, 0];
        let mut clean = Vec::new();
        write_records(&mut clean, 0, TAG, [&recipe[..], &recipe[..]].into_iter()).unwrap();
        std::fs::write(&file_path, &clean).unwrap();
        let mapped = open(true);
        let duplicate = open(false);
        assert!(mapped.mapped());
        assert!(!duplicate.mapped());
        let keys = |catalog: &Catalog| {
            parse(catalog.bytes())
                .0
                .iter()
                .map(Listed::key)
                .collect::<Vec<_>>()
        };
        assert_eq!(keys(&mapped), keys(&duplicate));
        assert_eq!(keys(&mapped).len(), 2);
        assert_eq!(mapped.bytes(), duplicate.bytes());
        // Appends are visible on the next open. An in-use view keeps its
        // original length and does not block a clean append.
        append(
            &file_path,
            clean.len() as u64,
            TAG,
            [&recipe[..]].into_iter(),
        )
        .unwrap();
        assert_eq!(keys(&mapped).len(), 2);
        assert_eq!(keys(&open(true)).len(), 3);
        drop(mapped);

        let good_end = std::fs::metadata(&file_path).unwrap().len();
        let mut file = OpenOptions::new().append(true).open(&file_path).unwrap();
        file.write_all(&u32::MAX.to_le_bytes()).unwrap();
        file.write_all(&[0, 0]).unwrap();
        drop(file);
        let torn = open(true);
        assert!(
            !torn.mapped(),
            "must release the file mapping before truncate"
        );
        assert_eq!(torn.len() as u64, good_end);
        assert_eq!(torn.full_len(), good_end + 6);
        assert_eq!(keys(&torn).len(), 3);
        drop(open_at(&file_path, good_end).unwrap());
        assert_eq!(std::fs::metadata(&file_path).unwrap().len(), good_end);
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn guest_catalog_borrows_clean_views_and_owns_fallbacks() {
        let scratch = registration_tests::TestDir::new();
        let file_path = scratch.0.join(SHADERS_FILE);
        let code: &[u8] = b"guest payload from a clean mapped catalog";
        let following: &[u8] = b"new guest shader appended while the view lives";
        let finish = append(&file_path, 0, SHADERS_TAG, [code].into_iter()).unwrap();
        let open = |mapped| {
            Arc::new(
                Catalog::open_with(&file_path, mapped, |raw_bytes| {
                    visit_shader_records(raw_bytes, |_| {})
                })
                .unwrap(),
            )
        };
        let digest = blake3::hash(code);
        let short_hash = digest.to_hex();
        let resolve = |catalog: &Arc<Catalog>, enabled| {
            // A test registry guarantees the temp file is unmapped before deletion.
            let registry = Mutex::new(None);
            ListedShaders::from_catalog(catalog, enabled)
                .resolve_in(&registry, "pixel", &short_hash[..16])
                .unwrap()
        };

        let mapped = resolve(&open(true), super::super::catalog::parse_mmap(None));
        assert!(mapped.container.is_mapped());
        assert_eq!(mapped.container.as_slice(), code);
        assert_eq!(blake3::hash(&mapped.container), digest);

        let after_append =
            append(&file_path, finish, SHADERS_TAG, [following].into_iter()).unwrap();
        assert_eq!(mapped.container.as_slice(), code);
        assert_eq!(open(true).full_len(), after_append);
        drop(mapped);

        let clean = open(true);
        assert!(clean.mapped());
        let disabled = resolve(&clean, super::super::catalog::parse_mmap(Some("0")));
        assert!(!disabled.container.is_mapped());
        assert_eq!(disabled.container.as_slice(), code);
        drop(clean);
        assert!(!resolve(&open(false), true).container.is_mapped());

        let mut file = OpenOptions::new().append(true).open(&file_path).unwrap();
        file.write_all(&42u32.to_le_bytes()).unwrap();
        file.write_all(b"torn").unwrap();
        drop(file);
        let torn = open(true);
        assert_eq!(torn.full_len(), after_append + 8);
        assert_eq!(torn.len() as u64, after_append);
        let owned = resolve(&torn, true);
        assert!(!owned.container.is_mapped());
        assert_eq!(blake3::hash(&owned.container), digest);
        drop(open_at(&file_path, after_append).unwrap());
        assert_eq!(std::fs::metadata(&file_path).unwrap().len(), after_append);
        std::fs::remove_file(&file_path).unwrap();
    }

    #[test]
    fn mapped_shader_append_resumes_a_partial_tail() {
        let scratch = registration_tests::TestDir::new();
        let file_path = scratch.0.join(SHADERS_FILE);
        let first: &[u8] = b"mapped guest container";
        let second: &[u8] = b"guest container written in two parts";
        let finish = append(&file_path, 0, SHADERS_TAG, [first].into_iter()).unwrap();
        let mapped = Catalog::open_with(&file_path, true, |raw_bytes| {
            visit_shader_records(raw_bytes, |_| {})
        })
        .unwrap();
        assert!(mapped.mapped());
        let mut file = OpenOptions::new().append(true).open(&file_path).unwrap();
        file.write_all(&(second.len() as u32).to_le_bytes())
            .unwrap();
        file.write_all(&second[..8]).unwrap();
        drop(file);

        let partial = std::fs::read(&file_path).unwrap();
        assert!(resume_mapped_append(&file_path, finish, [&second[1..]].into_iter()).is_err());
        assert_eq!(std::fs::read(&file_path).unwrap(), partial);
        let expected_end = finish + 4 + second.len() as u64;
        assert_eq!(
            resume_mapped_append(&file_path, finish, [second].into_iter()).unwrap(),
            expected_end
        );
        let raw_bytes = std::fs::read(&file_path).unwrap();
        let mut records = Vec::new();
        assert_eq!(
            visit_shader_records(&raw_bytes, |raw_bytes| records.push(raw_bytes)),
            expected_end
        );
        assert_eq!(records, [first, second]);
        assert_eq!(mapped.bytes(), &raw_bytes[..finish as usize]);
    }

    #[test]
    fn recipes_intern_the_complete_serialized_graphics_state() {
        let mut content = vec![1, 1];
        content.extend_from_slice(&1u64.to_le_bytes());
        content.push(1);
        let mut offsets = Vec::new();
        for (category, length) in [(8u32, 336u32), (10, 44), (11, 52), (12, 33)] {
            content.extend_from_slice(&category.to_le_bytes());
            content.extend_from_slice(&length.to_le_bytes());
            offsets.push(content.len());
            content.resize(content.len() + length as usize, 0);
        }
        let layout = offsets[3];
        content[layout..layout + 9].copy_from_slice(&[1, 0, 0, 0, 1, 0, 0, 0, b'P']);
        offsets[3] += 8;

        let mut recipes = vec![content.clone(), content.clone()];
        recipes[1][2] = 2; // a different shader can use exactly the same graphics state
        for displacement in offsets {
            let mut modified = content.clone();
            modified[displacement] ^= 1;
            recipes.push(modified);
        }
        let mut catalog = Vec::new();
        write_records(&mut catalog, 0, TAG, recipes.iter().map(Vec::as_slice)).unwrap();
        let mut states = HashMap::new();
        let mut decoded = Vec::new();
        assert_eq!(
            visit_listed(&catalog, |record| {
                decoded.push(record.intern_graphics(&mut states).unwrap());
            }),
            catalog.len() as u64
        );
        assert!(Arc::ptr_eq(&decoded[0], &decoded[1]));
        assert!(
            decoded[2..]
                .iter()
                .all(|current_state| !Arc::ptr_eq(&decoded[0], current_state))
        );
        assert_eq!(states.len(), 5);

        let (owned, _) = parse(&catalog);
        let mut owned_states = HashMap::new();
        let replayed = owned[0].intern_graphics(&mut owned_states).unwrap();
        assert_eq!(replayed.describe(), decoded[0].describe());
        assert!(owned_states.is_empty());
    }

    #[test]
    fn visiting_recipes_stops_at_the_start_of_a_bad_record() {
        let recipe = [0, 0];
        let mut file = TAG.to_vec();
        file.extend_from_slice(&2u32.to_le_bytes());
        file.extend_from_slice(&recipe);
        let entire = file.len() as u64;
        for content in [&[1, 255][..], &recipe] {
            file.extend_from_slice(&(content.len() as u32).to_le_bytes());
            file.extend_from_slice(content);
        }
        let mut visited = 0;
        assert_eq!(visit_listed(&file, |_| visited += 1), entire);
        assert_eq!(visited, 1);
        assert_eq!(
            visit_listed(b"wrong tag", |_| panic!("unexpected recipe")),
            0
        );
    }

    #[test]
    #[ignore = "offline timing: VELO_LIST_BENCH_DIR is a private, populated pipeline cache"]
    fn compare_catalog_peak() {
        let Some(folder) = std::env::var_os("VELO_LIST_BENCH_DIR").map(std::path::PathBuf::from)
        else {
            return;
        };
        let raw_bytes = std::fs::read(folder.join(FILE)).unwrap();
        let capacity = |record: &Listed| {
            record.shaders.capacity() * std::mem::size_of::<(&str, String)>()
                + record
                    .shaders
                    .iter()
                    .map(|(_, digest)| digest.capacity())
                    .sum::<usize>()
                + match &record.state {
                    Some(Cow::Owned(current_state)) => current_state.capacity(),
                    _ => 0,
                }
        };
        let mut expected = None;
        for visit in [false, true, true, false] {
            let begin = std::time::Instant::now();
            let mut count = 0;
            let mut digest = blake3::Hasher::new();
            let mut largest = 0;
            let mut total = 0;
            let mut consume = |record: &Listed| {
                count += 1;
                digest.update(record.key().as_bytes());
                let raw_bytes = capacity(record);
                total += raw_bytes;
                largest = largest.max(raw_bytes);
            };
            let (entire, slots) = if visit {
                (visit_listed(&raw_bytes, |record| consume(&record)), 1)
            } else {
                let (records, entire) = parse(&raw_bytes);
                records.iter().for_each(consume);
                (entire, records.capacity())
            };
            let peak = slots * std::mem::size_of::<Listed>() + if visit { largest } else { total };
            assert!(count > 0);
            let result = (count, entire, digest.finalize());
            assert_eq!(*expected.get_or_insert(result), result);
            println!(
                "catalog visit={visit}: {count} recipes, {peak} recipe bytes live, {} ms",
                begin.elapsed().as_millis()
            );
        }
    }

    #[test]
    fn listed_shaders_share_live_creations_and_ignore_a_torn_last_record() {
        let payload = b"synthetic listed shader";
        let mut file = SHADERS_TAG.to_vec();
        file.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        file.extend_from_slice(payload);
        let entire = file.len();
        file.extend_from_slice(&12u32.to_le_bytes());
        file.push(9);
        let mut total = 0;
        assert_eq!(visit_shaders(&file, |_, _| total += 1), entire as u64);
        assert_eq!(total, 1);
        let alive = super::super::shader("pixel", payload);
        let mut stored = ListedShaders::new(&file);
        assert!(stored.resolve("pixel", "not in the file").is_none());
        for _ in 0..2 {
            assert!(Arc::ptr_eq(
                &alive,
                &stored.resolve("pixel", &alive.hash).unwrap()
            ));
        }
    }

    #[test]
    fn drawn_pipeline_keys_save_deduplicate_and_reload() {
        let dir = std::env::temp_dir().join(format!(
            "velo-drawn-keys-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let noted = Mutex::new(Some(Noted {
            drawn: HashSet::from(["aaa".to_owned(), "bbb".to_owned()]),
            fresh_drawn: vec!["aaa".to_owned(), "bbb".to_owned()],
            ..Noted::default()
        }));
        let mut disk = None;
        assert!(matches!(
            save_to(&dir, &mut disk, &noted, append_shaders),
            Some(Ok((0, 0)))
        ));
        assert_eq!(
            read_key_file(&dir, DRAWN_FILE),
            HashSet::from(["aaa".to_owned(), "bbb".to_owned()])
        );
        // Re-noting an existing key and a new key appends only the new key on disk.
        {
            let mut lock_guard = noted.lock().unwrap();
            let this_lock_guard = lock_guard.as_mut().unwrap();
            this_lock_guard.fresh_drawn.push("aaa".to_owned());
            this_lock_guard.fresh_drawn.push("ccc".to_owned());
        }
        assert!(matches!(
            save_to(&dir, &mut disk, &noted, append_shaders),
            Some(Ok((0, 0)))
        ));
        let to_string = std::fs::read_to_string(dir.join(DRAWN_FILE)).unwrap();
        let lines: Vec<&str> = to_string.lines().collect();
        assert_eq!(lines, vec!["aaa", "bbb", "ccc"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn dispatched_compute_keys_save_without_a_cap_deduplicate_and_reload_beside_drawn_ones() {
        let dir = std::env::temp_dir().join(format!(
            "velo-dispatched-keys-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let many: Vec<String> = (0..5000).map(|index| format!("{index:032x}")).collect();
        let noted = Mutex::new(Some(Noted {
            dispatched: many.iter().cloned().collect(),
            fresh_dispatched: many.clone(),
            drawn: HashSet::from(["d1".to_owned()]),
            fresh_drawn: vec!["d1".to_owned()],
            ..Noted::default()
        }));
        let mut disk = None;
        assert!(matches!(
            save_to(&dir, &mut disk, &noted, append_shaders),
            Some(Ok((0, 0)))
        ));
        let on_disk = |file| drawn_index(&std::fs::read(dir.join(file)).unwrap()).0;
        assert_eq!(
            on_disk(DISPATCHED_COMPUTE_FILE),
            many.iter().cloned().collect::<HashSet<_>>()
        );
        assert_eq!(on_disk(DRAWN_FILE), HashSet::from(["d1".to_owned()]));
        {
            let mut lock_guard = noted.lock().unwrap();
            let this_lock_guard = lock_guard.as_mut().unwrap();
            this_lock_guard.fresh_dispatched.push(many[7].clone());
            this_lock_guard
                .fresh_dispatched
                .push("ffffffffffffffffffffffffffffffff".to_owned());
        }
        assert!(matches!(
            save_to(&dir, &mut disk, &noted, append_shaders),
            Some(Ok((0, 0)))
        ));
        let to_string = std::fs::read_to_string(dir.join(DISPATCHED_COMPUTE_FILE)).unwrap();
        let lines: Vec<&str> = to_string.lines().collect();
        assert_eq!(lines.len(), 5001);
        assert_eq!(lines.last(), Some(&"ffffffffffffffffffffffffffffffff"));
        assert_eq!(
            read_key_file(&dir, DRAWN_FILE),
            HashSet::from(["d1".to_owned()])
        );
        assert!(
            noted
                .lock()
                .unwrap()
                .as_ref()
                .unwrap()
                .fresh_dispatched
                .is_empty()
        );
        let mut reread = None;
        noted
            .lock()
            .unwrap()
            .as_mut()
            .unwrap()
            .fresh_dispatched
            .push(many[0].clone());
        assert!(matches!(
            save_to(&dir, &mut reread, &noted, append_shaders),
            Some(Ok((0, 0)))
        ));
        assert_eq!(
            std::fs::read_to_string(dir.join(DISPATCHED_COMPUTE_FILE))
                .unwrap()
                .lines()
                .count(),
            5001
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    #[ignore = "offline timing: VELO_LIST_BENCH_DIR is a private, populated pipeline cache"]
    fn compare_listed_shader_resolution() {
        use std::time::Instant;
        let Some(folder) = std::env::var_os("VELO_LIST_BENCH_DIR").map(std::path::PathBuf::from)
        else {
            return;
        };
        let recipes = parse(&std::fs::read(folder.join(FILE)).unwrap()).0;
        let raw_bytes = std::fs::read(folder.join(SHADERS_FILE)).unwrap();
        let mut expected = None;
        for fast in [false, true, true, false] {
            let began = Instant::now();
            let mut stored = ListedShaders::new(&raw_bytes);
            let mut consumed = 0;
            let mut fingerprint = blake3::Hasher::new();
            for recipe in &recipes {
                for (stage, short) in &recipe.shaders {
                    let s = if fast {
                        stored.resolve(stage, short).unwrap()
                    } else {
                        super::super::shader(stage, stored.0.get(short).unwrap().1)
                    };
                    fingerprint.update(s.stage.as_bytes());
                    fingerprint.update(s.hash.as_bytes());
                    consumed += 1;
                }
            }
            let digest = fingerprint.finalize();
            assert_eq!(expected.get_or_insert(digest), &digest);
            println!(
                "listed resolver cached={fast} records={} references={consumed} containers={} ms={:.2}",
                recipes.len(),
                stored.0.len(),
                began.elapsed().as_secs_f64() * 1000.0
            );
        }
    }
}
