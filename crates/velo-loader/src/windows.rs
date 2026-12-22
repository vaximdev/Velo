//! Loading a prepared image as a real Windows module and binding it.

use crate::threads;
use std::collections::HashSet;
use std::ffi::{CString, c_void};
use std::fs;
use std::io;
use std::mem;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::ptr;
use std::sync::Arc;
use std::sync::atomic::AtomicU64;
use std::thread::Builder;
use std::thread::JoinHandle;

use anyhow::{Context, Result, bail};
use velo_pe::{ImageInfo, ImportSymbol};
use windows_sys::Win32::Foundation::{FreeLibrary, HMODULE};
use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryExW};
use windows_sys::Win32::System::Memory::{PAGE_READWRITE, VirtualProtect};

use crate::thunks::{ImportSite, ThunkBlock, UnimplementedPolicy};
use crate::{
    DLL_PROCESS_ATTACH, DLL_PROCESS_DETACH, ImportResolver, PreparedImage, Provenance, Resolution,
    prepare,
};

/// A title image mapped into this process. A clone names the same mapping
/// (no reference of its own): unload one copy only.
#[derive(Debug, Clone)]
pub struct LoadedImage {
    module: HMODULE,
    path: PathBuf,
    info: ImageInfo,
}

// SAFETY: HMODULE is a process-wide handle (the base address); using it from
// any thread is fine.
unsafe impl Send for LoadedImage {}
// SAFETY: as above; `LoadedImage` has no interior mutability.
unsafe impl Sync for LoadedImage {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MissingImport {
    pub dll: String,
    pub symbol: String,
}

/// Outcome of [`LoadedImage::bind_imports`].
#[derive(Debug, Default, Clone)]
pub struct BindReport {
    pub hle: usize,
    pub host: usize,
    pub title: usize,
    pub missing: Vec<MissingImport>,
}

/// Writes the prepared copy into `dir` and maps it with the Windows loader.
///
/// `dir` receives derived game data, so it must be outside the repository.
pub fn load(prepared: &PreparedImage, folder: &Path) -> Result<LoadedImage> {
    velo_core::ensure_outside_repo(folder)?;
    fs::create_dir_all(folder).with_context(|| format!("creating {}", folder.display()))?;
    let path = folder.join(prepared.file_name());
    write_if_changed(&path, &prepared.bytes)?;

    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    // SAFETY: `wide` is a NUL-terminated path. The image has no entry point
    // and no imports, so loading it runs no title code.
    let module = unsafe { LoadLibraryExW(wide.as_ptr(), ptr::null_mut(), 0) };
    if module.is_null() {
        bail!(
            "LoadLibraryExW({}) failed: {}{}",
            path.display(),
            io::Error::last_os_error(),
            if prepared.info.has_relocations {
                ""
            } else {
                " (image has no relocations; its preferred base may be taken)"
            }
        );
    }
    let loaded = LoadedImage {
        module,
        path,
        info: prepared.info.clone(),
    };
    // A DLL indexes its TLS properly; only an exe assumes index 0.
    if !loaded.info.is_dll() {
        // SAFETY: just mapped, and no title code has run.
        unsafe { crate::tls::redirect(loaded.base(), &loaded.info) }?;
    }
    tracing::debug!(
        base = format_args!("{:#x}", loaded.base()),
        preferred = format_args!("{:#x}", loaded.info.image_base),
        path = %loaded.path.display(),
        "image mapped"
    );
    threads::mapped(&loaded);
    Ok(loaded)
}

/// Maps the DLLs the title ships in `title_dir` that `main` imports,
/// directly or through each other, in initialisation order (dependencies
/// first). Only DLL names `wanted` accepts are considered, so DLLs the host
/// or our runtime provide stay with them. Imports are not bound.
pub fn load_title_dlls(
    main: &ImageInfo,
    title_folder: &Path,
    cache_folder: &Path,
    desired: &dyn Fn(&str) -> bool,
) -> Result<Vec<(String, LoadedImage)>> {
    let mut loaded = Vec::new();
    let folders = (title_folder, cache_folder);
    map_imports(main, folders, desired, &mut HashSet::new(), &mut loaded)?;
    Ok(loaded)
}

/// Maps the DLL `name` from `title_dir` like [`load_title_dlls`] does, with
/// the title DLLs it imports (dependencies first, `name` last); empty if
/// `wanted` refuses it or the folder has no such file. For DLLs a title
/// loads itself; `wanted` must refuse those already mapped.
pub fn load_title_dll(
    name: &str,
    title_folder: &Path,
    cache_folder: &Path,
    desired: &dyn Fn(&str) -> bool,
) -> Result<Vec<(String, LoadedImage)>> {
    let mut loaded = Vec::new();
    let folders = (title_folder, cache_folder);
    map_dll(name, folders, desired, &mut HashSet::new(), &mut loaded)?;
    Ok(loaded)
}

fn map_imports(
    image_details: &ImageInfo,
    folders: (&Path, &Path),
    desired: &dyn Fn(&str) -> bool,
    visited: &mut HashSet<String>,
    loaded: &mut Vec<(String, LoadedImage)>,
) -> Result<()> {
    for module in image_details
        .imports
        .iter()
        .chain(&image_details.delay_imports)
    {
        map_dll(&module.dll, folders, desired, visited, loaded)?;
    }
    Ok(())
}

fn map_dll(
    name: &str,
    folders: (&Path, &Path),
    desired: &dyn Fn(&str) -> bool,
    visited: &mut HashSet<String>,
    loaded: &mut Vec<(String, LoadedImage)>,
) -> Result<()> {
    let name = name.to_ascii_lowercase();
    let file_path = folders.0.join(&name);
    if !visited.insert(name.clone()) || !desired(&name) || !file_path.is_file() {
        return Ok(());
    }
    let initial =
        fs::read(&file_path).with_context(|| format!("reading {}", file_path.display()))?;
    let prepared =
        prepare(&initial).with_context(|| format!("preparing {}", file_path.display()))?;
    let picture =
        load(&prepared, folders.1).with_context(|| format!("loading {}", file_path.display()))?;
    map_imports(&picture.info, folders, desired, visited, loaded)?;
    loaded.push((name, picture));
    Ok(())
}

/// Resolves through `inner`, then through the exports of the title's DLLs.
pub struct WithTitleDlls<'a> {
    pub inner: &'a dyn ImportResolver,
    pub dlls: &'a [(String, LoadedImage)],
}

impl ImportResolver for WithTitleDlls<'_> {
    fn resolve(&self, library: &str, symbol: &ImportSymbol) -> Resolution {
        let located = self.inner.resolve(library, symbol);
        if located != Resolution::Missing {
            return located;
        }
        self.dlls
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case(library))
            .and_then(|(_, picture)| picture.export_symbol(symbol))
            .map_or(Resolution::Missing, |address| Resolution::Found {
                address,
                provenance: Provenance::Title,
            })
    }
}

fn write_if_changed(file_path: &Path, raw_bytes: &[u8]) -> Result<()> {
    if fs::read(file_path).is_ok_and(|existing| existing == raw_bytes) {
        return Ok(());
    }
    let scratch = file_path.with_extension("tmp");
    fs::write(&scratch, raw_bytes).with_context(|| format!("writing {}", scratch.display()))?;
    fs::rename(&scratch, file_path)
        .with_context(|| format!("renaming to {}", file_path.display()))?;
    Ok(())
}

impl LoadedImage {
    pub fn base(&self) -> usize {
        self.module as usize
    }

    /// Parsed from the original image (imports, entry point, TLS callbacks).
    pub fn info(&self) -> &ImageInfo {
        &self.info
    }

    /// Address of an export of the image, if it has one by that name.
    pub fn export(&self, name: &str) -> Option<usize> {
        let name = CString::new(name).ok()?;
        // SAFETY: valid module handle and NUL-terminated name.
        unsafe { GetProcAddress(self.module, name.as_ptr().cast()) }
            .map(|item| item as *const () as usize)
    }

    /// Address of an export, by name or ordinal.
    pub fn export_symbol(&self, symbol: &ImportSymbol) -> Option<usize> {
        match symbol {
            ImportSymbol::Name { name, .. } => self.export(name),
            // SAFETY: MAKEINTRESOURCE-style ordinal lookup on a valid module.
            ImportSymbol::Ordinal(ordinal) => {
                unsafe { GetProcAddress(self.module, *ordinal as usize as _) }
                    .map(|item| item as *const () as usize)
            }
        }
    }

    /// Fills every IAT slot of the image.
    ///
    /// Each import goes to `resolver`; whatever it cannot resolve gets an
    /// unimplemented-import stub that behaves according to `policy`.
    pub fn bind_imports(
        &self,
        resolver: &dyn ImportResolver,
        policy: UnimplementedPolicy,
    ) -> Result<BindReport> {
        let mut summary = BindReport::default();
        let mut slots: Vec<(u32, usize)> = Vec::with_capacity(self.info.import_count());
        let mut unresolved: Vec<(u32, &str, &ImportSymbol)> = Vec::new();

        // Delay-load slots are bound eagerly too, so the title's own
        // delay-load helper (which would ask the host) never runs.
        for module in self.info.imports.iter().chain(&self.info.delay_imports) {
            for record in &module.entries {
                match resolver.resolve(&module.dll, &record.symbol) {
                    Resolution::Found {
                        address,
                        provenance,
                    } => {
                        match provenance {
                            Provenance::Hle => summary.hle += 1,
                            Provenance::Host => summary.host += 1,
                            Provenance::Title => summary.title += 1,
                        }
                        slots.push((record.iat_slot_rva, address));
                    }
                    Resolution::Missing => {
                        unresolved.push((record.iat_slot_rva, &module.dll, &record.symbol));
                    }
                }
            }
        }

        if !unresolved.is_empty() {
            let mut block = ThunkBlock::new(unresolved.len())?;
            for (slot, library, symbol) in unresolved {
                let site: &'static ImportSite = Box::leak(Box::new(ImportSite {
                    dll: library.to_owned(),
                    symbol: symbol.to_string(),
                    policy,
                    calls: AtomicU64::new(0),
                }));
                slots.push((slot, block.emit(site)?));
                summary.missing.push(MissingImport {
                    dll: site.dll.clone(),
                    symbol: site.symbol.clone(),
                });
            }
            block.seal()?;
        }

        self.write_slots(&slots)?;
        Ok(summary)
    }

    /// The IAT slot (RVA) of the import of a DLL whose name holds `dll`
    /// (any case) and whose symbol name holds `symbol`, and the address it
    /// was bound to; None if the image has no such import.
    pub fn bound_import(&self, library: &str, symbol: &str) -> Option<(u32, usize)> {
        let library = library.to_ascii_lowercase();
        let record = self
            .info
            .imports
            .iter()
            .filter(|import| import.dll.to_ascii_lowercase().contains(&library))
            .flat_map(|import| &import.entries)
            .find(
                |e| matches!(&e.symbol, ImportSymbol::Name { name, .. } if name.contains(symbol)),
            )?;
        let slot = (self.base() + record.iat_slot_rva as usize) as *const u64;
        // SAFETY: the parser only yields slots inside the image, which are
        // readable once mapped.
        Some((record.iat_slot_rva, unsafe { slot.read_volatile() }
            as usize))
    }

    /// Puts `hook` in the IAT slot [`Self::bound_import`] finds, once
    /// imports are bound; returns what the slot held (the function to call
    /// on). None if the image has no such import. The title must not run
    /// yet.
    pub fn hook_import(&self, library: &str, symbol: &str, hook: usize) -> Result<Option<usize>> {
        let Some((image_offset, initial)) = self.bound_import(library, symbol) else {
            return Ok(None);
        };
        self.write_slots(&[(image_offset, hook)])?;
        Ok(Some(initial))
    }

    fn in_code(&self, image_offset: u32, length: u32) -> Option<bool> {
        const SCN_MEM_EXECUTE: u32 = 0x2000_0000;
        let finish = image_offset.checked_add(length)?;
        self.info
            .sections
            .iter()
            .find(|section| {
                let section_end = section.rva.checked_add(section.virtual_size);
                image_offset >= section.rva
                    && section_end.is_some_and(|section_end| finish <= section_end)
            })
            .map(|section| section.characteristics & SCN_MEM_EXECUTE != 0)
    }

    fn pointer_slot(&self, image_offset: u32) -> Result<*mut usize, SlotError> {
        if !image_offset
            .checked_add(8)
            .is_some_and(|finish| finish <= self.info.size_of_image)
        {
            return Err(SlotError::OutsideImage { rva: image_offset });
        }
        if !image_offset.is_multiple_of(8) {
            return Err(SlotError::Misaligned { rva: image_offset });
        }
        if self.in_code(image_offset, 8) != Some(false) {
            return Err(SlotError::NotData { rva: image_offset });
        }
        Ok((self.base() + image_offset as usize) as *mut usize)
    }

    /// The address of the code at `rva`, in a code section.
    pub fn code_address(&self, image_offset: u32) -> Result<usize, SlotError> {
        if image_offset >= self.info.size_of_image {
            return Err(SlotError::OutsideImage { rva: image_offset });
        }
        if self.in_code(image_offset, 1) != Some(true) {
            return Err(SlotError::NotCode { rva: image_offset });
        }
        Ok(self.base() + image_offset as usize)
    }

    /// The pointer in the slot at `rva`, read before a hook is placed there.
    ///
    /// # Safety
    /// No title thread runs yet, and the slot's page is readable.
    pub unsafe fn read_pointer(&self, image_offset: u32) -> Result<usize, SlotError> {
        let slot = self.pointer_slot(image_offset)?;
        Ok(unsafe { slot.read_volatile() })
    }

    /// Puts `pointer` in the slot at `rva`, for a hook placed before the
    /// title runs.
    ///
    /// # Safety
    /// No title thread runs yet.
    pub unsafe fn write_pointer(&self, image_offset: u32, pointer: usize) -> Result<(), SlotError> {
        let slot = self.pointer_slot(image_offset)?;
        unsafe { write_slot(slot, image_offset, pointer) }
    }

    /// Protects and restores each slot on its own: import tables can sit in
    /// sections with different protections (delay-load tables in `.didat`).
    fn write_slots(&self, slots: &[(u32, usize)]) -> Result<()> {
        for &(image_offset, address) in slots {
            let slot = (self.base() + image_offset as usize) as *mut u64;
            let mut previous = 0;
            // SAFETY: the parser only yields slots inside the image.
            if unsafe { VirtualProtect(slot as *const c_void, 8, PAGE_READWRITE, &mut previous) }
                == 0
            {
                bail!(
                    "VirtualProtect(IAT slot {image_offset:#x}) failed: {}",
                    io::Error::last_os_error()
                );
            }
            // SAFETY: inside the image, now writable, 8-byte aligned by the PE format.
            unsafe { slot.write_volatile(address as u64) };
            let mut ignored = 0;
            // SAFETY: restoring the protection we just changed.
            unsafe { VirtualProtect(slot as *const c_void, 8, previous, &mut ignored) };
        }
        Ok(())
    }

    /// Calls the image's TLS callbacks with `reason` (e.g. `DLL_PROCESS_ATTACH`).
    ///
    /// # Safety
    /// Runs title code. Imports must be bound first.
    pub unsafe fn run_tls_callbacks(&self, reason: u32) {
        // SAFETY: forwarded from the caller.
        unsafe { self.tls_callbacks(reason, ptr::null_mut()) }
    }

    /// Invokes a single TLS callback matching `target_rva` iff it is listed in
    /// the image's TLS directory (`VELO_TLS_ELIDE=1` CRT `__dyn_tls_init` only).
    ///
    /// # Safety
    /// See [`Self::run_tls_callbacks`].
    unsafe fn run_single_tls_callback(&self, target_image_offset: u32, reason: u32) -> bool {
        let Some(tls) = &self.info.tls else {
            return false;
        };
        if !tls.callback_rvas.contains(&target_image_offset) {
            return false;
        }
        type TlsCallback = unsafe extern "system" fn(*mut c_void, u32, *mut c_void);
        // SAFETY: `target_rva` is verified present in `tls.callback_rvas`.
        let callback: TlsCallback =
            unsafe { mem::transmute(self.base() + target_image_offset as usize) };
        // SAFETY: caller guarantees imports are bound.
        unsafe { callback(self.module, reason, ptr::null_mut()) };
        true
    }

    /// # Safety
    /// See [`Self::run_tls_callbacks`].
    unsafe fn tls_callbacks(&self, reason: u32, reserved: *mut c_void) {
        let Some(tls) = &self.info.tls else { return };
        for &image_offset in &tls.callback_rvas {
            type TlsCallback = unsafe extern "system" fn(*mut c_void, u32, *mut c_void);
            // SAFETY: the RVA came from the image's own TLS directory.
            let callback: TlsCallback =
                unsafe { mem::transmute(self.base() + image_offset as usize) };
            // SAFETY: the caller guarantees imports are bound.
            unsafe { callback(self.module, reason, reserved) };
        }
    }

    /// Initialises a DLL as the Windows loader would: its TLS callbacks,
    /// then `DllMain(DLL_PROCESS_ATTACH)`. From then on it hears of every
    /// thread start and end (see `threads`).
    ///
    /// # Safety
    /// Runs title code. Imports must be bound first, and the DLLs this one
    /// depends on attached.
    pub unsafe fn attach(&self) -> Result<()> {
        // SAFETY: forwarded from the caller.
        if unsafe { self.notify(DLL_PROCESS_ATTACH, true, ptr::null_mut()) } == Some(0) {
            bail!("DllMain returned FALSE");
        }
        threads::attached(self.base());
        Ok(())
    }

    /// `DLL_PROCESS_DETACH` as `FreeLibrary` sends it (TLS callbacks, then
    /// `DllMain`); the image hears of no more threads.
    ///
    /// # Safety
    /// Runs title code. The image must have been attached (or its attach
    /// failed), and no other thread may be using it.
    pub unsafe fn detach(&self) {
        threads::detached(self.base());
        // SAFETY: forwarded from the caller.
        unsafe { self.notify(DLL_PROCESS_DETACH, true, ptr::null_mut()) };
    }

    /// Runs the image's TLS callbacks with `reason`, then, if `dll_main` and
    /// the image is a DLL with an entry point, its `DllMain`, whose result
    /// is returned. `reserved` is the entry points' third argument.
    ///
    /// # Safety
    /// Runs title code. Imports must be bound first.
    pub(crate) unsafe fn notify(
        &self,
        reason: u32,
        library_main: bool,
        reserved: *mut c_void,
    ) -> Option<i32> {
        // SAFETY: forwarded from the caller.
        unsafe { self.tls_callbacks(reason, reserved) };
        if !library_main || !self.info.is_dll() || self.info.entry_rva == 0 {
            return None;
        }
        type DllMain = unsafe extern "system" fn(*mut c_void, u32, *mut c_void) -> i32;
        // SAFETY: the entry RVA came from the original image header.
        let main: DllMain = unsafe { mem::transmute(self.base() + self.info.entry_rva as usize) };
        // SAFETY: forwarded from the caller.
        Some(unsafe { main(self.module, reason, reserved) })
    }

    /// Starts the title: on a new thread with the stack size from the image
    /// header, attaches `dlls` in order (see [`Self::attach`]), runs the
    /// image's TLS callbacks (`DLL_PROCESS_ATTACH`), then its original entry
    /// point. `on_start` runs first on that thread, before any title code.
    /// Returns the thread so the caller can join it.
    ///
    /// # Safety
    /// Runs title code. Imports of the image and of `dlls` must be bound.
    pub unsafe fn spawn_main(
        self: Arc<Self>,
        dlls: Vec<(String, LoadedImage)>,
        on_start: fn(),
    ) -> Result<JoinHandle<Result<u32>>> {
        if self.info.entry_rva == 0 {
            bail!("image has no entry point");
        }
        let stack = usize::try_from(self.info.stack_reserve)
            .unwrap_or(usize::MAX)
            .max(1 << 20);
        Builder::new()
            .name("title-main".into())
            .stack_size(stack)
            .spawn(move || {
                on_start();
                #[cfg(feature = "diagnostics")]
                crate::tls_watch::arm_this_thread();
                for (name, library) in &dlls {
                    // SAFETY: forwarded from the caller of `spawn_main`.
                    unsafe { library.attach() }.with_context(|| format!("attaching {name}"))?;
                }
                // SAFETY: forwarded from the caller of `spawn_main`.
                unsafe { self.run_tls_callbacks(DLL_PROCESS_ATTACH) };
                // Only when `VELO_TLS_ELIDE=1` actually elided guards: eagerly run
                // ONLY the single verified CRT `__dyn_tls_init` callback (DLL_THREAD_ATTACH = 2)
                // on `title-main` before `threads::attached`. Every guest worker thread spawned
                // after `threads::attached(self.base())` automatically receives `DLL_THREAD_ATTACH`
                // on all TLS callbacks (including `__dyn_tls_init`) via `.CRT$XLAV` `threads::on_thread`
                // before entering its thread start routine, with zero double-attach on non-CRT callbacks.
                if !self.info.is_dll()
                    && crate::tls::elide_enabled()
                    && let Some(target_image_offset) = crate::tls::dyn_tls_init_target_rva()
                {
                    // SAFETY: verified CRT `__dyn_tls_init` callback from TLS directory.
                    unsafe { self.run_single_tls_callback(target_image_offset, 2) };
                }
                threads::attached(self.base());
                type Entry = unsafe extern "system" fn(*mut c_void) -> u32;
                // SAFETY: the entry RVA came from the original image header.
                let record: Entry =
                    unsafe { mem::transmute(self.base() + self.info.entry_rva as usize) };
                // SAFETY: forwarded from the caller of `spawn_main`.
                Ok(unsafe { record(ptr::null_mut()) })
            })
            .context("spawning title main thread")
    }

    /// Unmaps the image.
    ///
    /// # Safety
    /// No title code may be running or run later, and no pointer into the
    /// image may be used afterwards.
    pub unsafe fn unload(self) {
        threads::unmapped(self.base());
        // SAFETY: guaranteed by the caller.
        unsafe { FreeLibrary(self.module) };
    }
}

/// Why an address in an image could not be used for a hook.
#[derive(Debug, thiserror::Error)]
pub enum SlotError {
    #[error("{rva:#x} is outside the image")]
    OutsideImage { rva: u32 },
    #[error("the pointer slot at {rva:#x} is not 8-byte aligned")]
    Misaligned { rva: u32 },
    #[error("the pointer slot at {rva:#x} is not in a data section")]
    NotData { rva: u32 },
    #[error("{rva:#x} is not in a code section")]
    NotCode { rva: u32 },
    #[error("the page of the slot at {rva:#x} could not be made writable: {error}")]
    Unwritable { rva: u32, error: io::Error },
}

unsafe fn write_slot(slot: *mut usize, image_offset: u32, value: usize) -> Result<(), SlotError> {
    let mut previous = 0;
    if unsafe { VirtualProtect(slot as *const c_void, 8, PAGE_READWRITE, &mut previous) } == 0 {
        return Err(SlotError::Unwritable {
            rva: image_offset,
            error: io::Error::last_os_error(),
        });
    }
    unsafe { slot.write_volatile(value) };
    let mut ignored = 0;
    unsafe { VirtualProtect(slot as *const c_void, 8, previous, &mut ignored) };
    Ok(())
}
