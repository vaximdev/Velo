//! Hands the redrawn icon movie to the title.
//!
//! The UI runtime asks one title function, through a pointer, for the address
//! of every movie it loads. [`install`] puts [`movie_address`] in that
//! pointer. The streaming store hands a movie over as an address in memory;
//! when that movie is the icon movie, a redrawn copy is kept. A movie that
//! later loads the icon movie by name is answered with the copy's address;
//! one that asks while the copy is still being drawn gets the original.
//! Nothing else about a request changes.

use std::cell::OnceCell;
use std::ffi::{CString, c_char, c_void};
use std::mem;
use std::mem::offset_of;
use std::slice;
use std::sync::atomic::{AtomicU8, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock, PoisonError};

use velo_formats::gfx;
use velo_loader::{LoadedImage, SlotError};

use super::{
    Exported, HookOffsets, ICON_CLASS, LIVE_PLATFORM, LOOK_MARKERS, LOOK_PROBE, Refusal, Style,
    font::Fonts, icon_class, icon_number, with_alternates,
};

/// The size of the buffer a string's text is read into: text of 511 bytes
/// and its NUL at most.
const TEXT_BUFFER_BYTES: usize = 512;
/// The largest movie copied: the icon movie is 28 KB (Series 1.0.2.1), and
/// a larger one costs a copy and a parse on the loading thread for nothing.
const LARGEST_MOVIE_BYTES: usize = 256 << 10;
/// The most distinct icon movies redrawn in one run; the title has one.
const MOST_DRAWN: usize = 8;
/// The most places in the store remembered at once; the oldest go first.
const MOST_STORED: usize = 64;
/// A UI runtime string is a pointer to a block, with flags in these bits
/// (seen in the strings the title passes, Series 1.0.2.1).
const STRING_FLAG_MASK: usize = 3;
/// Where the text starts in a string's block, after a size and a count
/// (seen there too).
const STRING_TEXT_OFFSET_BYTES: usize = 12;

/// A UI runtime string: a pointer to a block, with flags in its low bits.
#[repr(transparent)]
#[derive(Clone, Copy, Debug)]
struct UiString(usize);

/// The start of what the UI runtime passes to describe the movie it wants:
/// the kind of request and the movie's name. The parent's path follows, and
/// is not read.
#[repr(C)]
struct Location {
    kind: u32,
    name: UiString,
}

const _: () = assert!(offset_of!(Location, kind) == 0 && offset_of!(Location, name) == 8);

/// The requests the hook acts on, by the kind the record names (seen in the
/// title's requests while its first screen loads, Series 1.0.2.1).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Request {
    /// Kind 0: the streaming store has just read the movie into memory.
    HandedOver,
    /// Kind 3: a movie loads another movie by name.
    LoadedByAMovie,
}

impl TryFrom<u32> for Request {
    type Error = u32;

    fn try_from(category: u32) -> Result<Self, u32> {
        match category {
            0 => Ok(Self::HandedOver),
            3 => Ok(Self::LoadedByAMovie),
            another => Err(another),
        }
    }
}

type BuildAddress = unsafe extern "system" fn(*mut c_void, *mut UiString, *const Location);
type AssignString = unsafe extern "system" fn(*mut UiString, *const c_char);

/// The title's own functions, set once before the pointer is replaced.
struct Title {
    build_address: BuildAddress,
    assign_string: AssignString,
}

static TITLE: OnceLock<Title> = OnceLock::new();

/// Gives the look the icons show now: a style, or `None` for the title's own
/// Xbox pictures. Called on the UI thread as icons load and draw.
pub type Pick = Box<dyn Fn() -> Option<Style> + Send + Sync>;

/// The looks the icon movie is served in.
pub enum Looks {
    /// One style, drawn once, for the whole run.
    Fixed(Style),
    /// Every look, the icons on screen following the pick as it changes.
    Live(Pick),
}

struct Choice {
    styles: Vec<Style>,
    pick: Pick,
    live: bool,
}

impl From<Looks> for Choice {
    fn from(looks: Looks) -> Self {
        match looks {
            Looks::Fixed(style) => Self {
                styles: vec![style],
                pick: Box::new(move || Some(style)),
                live: false,
            },
            Looks::Live(choice) => Self {
                styles: vec![Style::KeyCaps, Style::PlayStation, Style::Steam],
                pick: Box::new(move || live_style(MODE.load(Ordering::Relaxed), &choice)),
                live: true,
            },
        }
    }
}

// Catalog order: Auto, Xbox, PlayStation, Keyboard, Steam.
static MODE: AtomicU8 = AtomicU8::new(0);

pub fn set_mode(value: u8) {
    MODE.store(value, Ordering::Relaxed);
}

fn live_style(chosen_mode: u8, auto: &dyn Fn() -> Option<Style>) -> Option<Style> {
    match chosen_mode {
        1 => None,
        2 => Some(Style::PlayStation),
        3 => Some(Style::KeyCaps),
        4 => Some(Style::Steam),
        _ => auto(),
    }
}

static CHOICE: OnceLock<Choice> = OnceLock::new();

fn styles() -> &'static [Style] {
    CHOICE
        .get()
        .map_or(&[Style::KeyCaps], |choice| &choice.styles)
}

fn live() -> bool {
    CHOICE.get().is_some_and(|choice| choice.live)
}

fn pick() -> Option<Style> {
    CHOICE
        .get()
        .map_or(Some(Style::KeyCaps), |choice| (choice.pick)())
}

static LOGGED: AtomicU8 = AtomicU8::new(u8::MAX);

fn choice_code(style: Option<Style>) -> u8 {
    match style {
        None => 0,
        Some(Style::KeyCaps) => 1,
        Some(Style::PlayStation) => 2,
        Some(Style::Steam) => 3,
    }
}

fn log_choice(style: Option<Style>) {
    if LOGGED.swap(choice_code(style), Ordering::Relaxed) == choice_code(style) {
        return;
    }
    match style {
        None => tracing::info!("prompts: the title loads the icon movie with its Xbox pictures"),
        Some(Style::KeyCaps) => {
            tracing::info!("prompts: the title loads the icon movie with key caps")
        }
        Some(Style::Steam) => {
            tracing::info!("prompts: the title loads the icon movie with Steam glyphs")
        }
        Some(Style::PlayStation) => {
            tracing::info!("prompts: the title loads the icon movie with PlayStation symbols");
        }
    }
}

/// Warnings logged once each, however often their cause comes back.
#[derive(Clone, Copy, Debug)]
enum Warning {
    Unreadable,
    NothingDrawn,
    TooManyMovies,
    NoAlternates,
}

static WARNED: AtomicU8 = AtomicU8::new(0);

fn warn_once(warning: Warning) {
    let bit = 1 << warning as u8;
    if WARNED.fetch_or(bit, Ordering::Relaxed) & bit == 0 {
        tracing::warn!(
            ?warning,
            "prompts: the icon movie keeps its gamepad pictures"
        );
    }
}

/// A movie the store handed over and our redrawn copy of it.
struct Drawn {
    original: Box<[u8]>,
    style: Style,
    redrawn: &'static [u8],
}

/// Where the store keeps a movie we have a redrawn copy of.
struct Stored {
    tag: String,
    address: usize,
    len: usize,
    served: Vec<(Option<Style>, &'static [u8])>,
}

struct Combined {
    original: Box<[u8]>,
    base: Option<Style>,
    movie: &'static [u8],
}

struct Kept {
    drawn: Vec<Drawn>,
    refused: Vec<(Style, Box<[u8]>)>,
    combined: Vec<Combined>,
    stored: Vec<Stored>,
}

/// Held only to look up or change an entry: never across a call into the
/// title, a redraw or a log line.
static KEPT: Mutex<Kept> = Mutex::new(Kept {
    drawn: Vec::new(),
    refused: Vec::new(),
    combined: Vec::new(),
    stored: Vec::new(),
});

fn kept() -> MutexGuard<'static, Kept> {
    KEPT.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Why the hook was not placed.
#[derive(Debug, thiserror::Error)]
pub enum Refused {
    #[error("the pointer does not lead to code of the image")]
    NotATitlePointer,
    #[error("the hook is already placed")]
    AlreadyPlaced,
    #[error(transparent)]
    Slot(#[from] SlotError),
}

/// Replaces the title's movie address pointer with [`movie_address`], which
/// answers each load of the icon movie with it in the look `looks` gives.
/// With [`Looks::Live`] the served movie carries every look, and the icons on
/// screen follow the pick as it changes. The pointer is read and checked, and
/// the title's functions kept, before it is written.
///
/// # Safety
///
/// `image` is the mapped and bound image of the build `offsets` belong to,
/// and no title thread runs yet.
pub unsafe fn install(
    picture: &LoadedImage,
    offsets: HookOffsets,
    looks: Looks,
) -> Result<(), Refused> {
    let assign_string = picture.code_address(offsets.string_assign.0)?;
    let slot = offsets.movie_address_builder.0;
    // SAFETY: no title thread runs, per the caller.
    let build_address = unsafe { picture.read_pointer(slot) }?;
    let builder_offset = build_address
        .checked_sub(picture.base())
        .and_then(|displacement| u32::try_from(displacement).ok())
        .ok_or(Refused::NotATitlePointer)?;
    if picture.code_address(builder_offset).is_err() {
        return Err(Refused::NotATitlePointer);
    }
    // SAFETY: both addresses are code of the build the offsets belong to,
    // checked to lie in its code sections, and the types are those
    // functions' arguments.
    let title = unsafe {
        Title {
            build_address: mem::transmute::<usize, BuildAddress>(build_address),
            assign_string: mem::transmute::<usize, AssignString>(assign_string),
        }
    };
    TITLE.set(title).map_err(|_| Refused::AlreadyPlaced)?;
    CHOICE
        .set(Choice::from(looks))
        .map_err(|_| Refused::AlreadyPlaced)?;
    let hook: BuildAddress = movie_address;
    // SAFETY: no title thread runs, per the caller.
    unsafe { picture.write_pointer(slot, hook as usize) }?;
    if !live() {
        return Ok(());
    }
    let lookup = class_lookup as ClassLookup as usize;
    let positioned = picture
        .code_address(offsets.class_lookup.0)
        .map_err(|this_error| this_error.to_string())
        .and_then(|location| {
            unsafe {
                velo_loader::detour(
                    location,
                    offsets.class_lookup_entry,
                    &[],
                    lookup,
                    &CLASS_LOOKUP,
                )
            }
            .map_err(|this_error| this_error.to_string())
        });
    if let Err(error) = positioned {
        tracing::warn!(%error, "prompts: icons on screen change look only when the icon movie loads again");
    }
    Ok(())
}

/// A movie in memory, as the title's address text names it:
/// `memory:$<address, hex>,<length>,<number>:<tag>`.
#[derive(Debug, PartialEq, Eq)]
struct InMemory<'a> {
    address: usize,
    len: usize,
    tag: &'a str,
}

impl<'a> InMemory<'a> {
    /// `None` when the text names no movie, or one shorter than a movie's
    /// header or larger than this module copies.
    fn parse(contents: &'a str) -> Option<Self> {
        let (fields, marker) = contents.strip_prefix("memory:$")?.split_once(':')?;
        let mut fields = fields.split(',');
        let address = usize::from_str_radix(fields.next()?, 16).ok()?;
        let length: usize = fields.next()?.parse().ok()?;
        (address != 0 && (gfx::HEADER_BYTES..=LARGEST_MOVIE_BYTES).contains(&length)).then_some(
            Self {
                address,
                len: length,
                tag: marker,
            },
        )
    }
}

/// The address text for one of our movies, tagged with the name the movie
/// was asked for by. With the store's own tag in the text instead, the
/// title's screen stayed black (Series 1.0.2.1, measured).
fn address_text(movie: &[u8], name: &str) -> Option<CString> {
    CString::new(format!(
        "memory:${:016X},{},0:velo:{name}",
        movie.as_ptr().addr(),
        movie.len()
    ))
    .ok()
}

/// The text of a UI runtime string, read into a buffer of our own.
struct UiText {
    bytes: [u8; TEXT_BUFFER_BYTES],
    len: usize,
}

impl UiText {
    fn as_str(&self) -> &str {
        self.bytes
            .get(..self.len)
            .and_then(|contents| std::str::from_utf8(contents).ok())
            .unwrap_or_default()
    }

    /// The text of `string`. `None` when it is empty, does not fit the
    /// buffer with its NUL, or is not UTF-8.
    ///
    /// # Safety
    ///
    /// `string` is a live UI runtime string that no other thread changes.
    unsafe fn read(string: UiString) -> Option<Self> {
        let block = string.0 & !STRING_FLAG_MASK;
        if block == 0 {
            return None;
        }
        let origin = block.checked_add(STRING_TEXT_OFFSET_BYTES)? as *const u8;
        let mut contents = Self {
            bytes: [0; TEXT_BUFFER_BYTES],
            len: 0,
        };
        for index in 0..TEXT_BUFFER_BYTES {
            // SAFETY: the text ends in a NUL, and the read stops at it.
            let byte = unsafe { origin.add(index).read() };
            if byte == 0 {
                contents.len = index;
                let valid = std::str::from_utf8(contents.bytes.get(..index)?).is_ok();
                return (valid && index > 0).then_some(contents);
            }
            *contents.bytes.get_mut(index)? = byte;
        }
        None
    }
}

/// A copy of the movie at `memory`; `None` when its header does not name
/// an uncompressed movie of that length.
///
/// # Safety
///
/// `memory` names bytes the title holds readable for this call.
unsafe fn copy_of(memory: &InMemory) -> Option<Box<[u8]>> {
    let origin = memory.address as *const u8;
    // SAFETY: the first bytes of the ones the title names; `InMemory`
    // names at least a header's worth.
    let header = unsafe { origin.cast::<[u8; gfx::HEADER_BYTES]>().read_unaligned() };
    if !gfx::names_movie(&header, memory.len) {
        return None;
    }
    let mut duplicate = Vec::with_capacity(memory.len);
    // SAFETY: the title names these bytes, and the copy has room for them;
    // they are copied, since the store reuses its buffer.
    unsafe {
        origin.copy_to_nonoverlapping(duplicate.as_mut_ptr(), memory.len);
        duplicate.set_len(memory.len);
    }
    Some(duplicate.into_boxed_slice())
}

struct NotIconMovie;

fn redrawn(
    initial: &[u8],
    style: Style,
    fonts: &OnceCell<Fonts>,
) -> Result<Option<&'static [u8]>, NotIconMovie> {
    let drawn_before = |retained: &Kept| {
        retained
            .drawn
            .iter()
            .find(|drawn| drawn.style == style && *drawn.original == *initial)
            .map(|drawn| drawn.redrawn)
    };
    let refused_before = |retained: &Kept| {
        retained
            .refused
            .iter()
            .any(|(rejected, movie)| *rejected == style && **movie == *initial)
    };
    {
        let retained = kept();
        if let Some(redrawn) = drawn_before(&retained) {
            return Ok(Some(redrawn));
        }
        if refused_before(&retained) {
            return Ok(None);
        }
        if retained.drawn.len() >= MOST_DRAWN {
            drop(retained);
            warn_once(Warning::TooManyMovies);
            return Ok(None);
        }
    }
    let glyph = |character| fonts.get_or_init(Fonts::open).glyph(character);
    let warning = match style.redraw(initial, &glyph) {
        Ok(drawn) => {
            let drawn = drawn.into_boxed_slice();
            let mut retained = kept();
            if let Some(redrawn) = drawn_before(&retained) {
                return Ok(Some(redrawn));
            }
            let redrawn: &'static [u8] = Box::leak(drawn);
            retained.drawn.push(Drawn {
                original: initial.into(),
                style,
                redrawn,
            });
            drop(retained);
            match style {
                Style::KeyCaps => tracing::info!(
                    bytes = redrawn.len(),
                    "prompts: key caps drawn into the icon movie"
                ),
                Style::Steam => tracing::info!(
                    bytes = redrawn.len(),
                    "prompts: Steam glyphs drawn into the icon movie"
                ),
                Style::PlayStation => tracing::info!(
                    bytes = redrawn.len(),
                    "prompts: PlayStation symbols drawn into the icon movie"
                ),
            }
            return Ok(Some(redrawn));
        }
        Err(Refusal::NotIconMovie) => return Err(NotIconMovie),
        Err(Refusal::Unreadable) => Warning::Unreadable,
        Err(Refusal::NothingDrawn) => Warning::NothingDrawn,
    };
    let mut retained = kept();
    if retained.refused.len() < MOST_DRAWN && !refused_before(&retained) {
        retained.refused.push((style, initial.into()));
    }
    drop(retained);
    warn_once(warning);
    Ok(None)
}

fn combined(
    initial: &[u8],
    style: Option<Style>,
    base_movie: &'static [u8],
    looks: &[(Option<Style>, &[u8])],
) -> &'static [u8] {
    let made_before = |retained: &Kept| {
        retained
            .combined
            .iter()
            .find(|created| created.base == style && *created.original == *initial)
            .map(|created| created.movie)
    };
    {
        let retained = kept();
        if let Some(movie) = made_before(&retained) {
            return movie;
        }
        if retained.combined.len() >= MOST_DRAWN * 3 {
            return base_movie;
        }
    }
    let (movie, exported) = match with_alternates(base_movie, looks) {
        Ok(created) => created,
        Err(_) => {
            warn_once(Warning::NoAlternates);
            return base_movie;
        }
    };
    let mut retained = kept();
    if let Some(movie) = made_before(&retained) {
        return movie;
    }
    let movie: &'static [u8] = Box::leak(movie.into_boxed_slice());
    retained.combined.push(Combined {
        original: initial.into(),
        base: style,
        movie,
    });
    drop(retained);
    note_exported(&exported);
    tracing::info!(
        bytes = movie.len(),
        "prompts: the icon movie carries every look, for the prompts to follow the last device used"
    );
    movie
}

/// Keeps a redrawn copy of the movie at `memory` when it is the icon movie,
/// and forgets what the store kept under its tag before.
///
/// # Safety
///
/// `memory` names bytes the title holds readable for this call.
unsafe fn keep(memory: &InMemory) {
    // SAFETY: forwarded from the caller.
    let initial = unsafe { copy_of(memory) };
    let served = initial
        .as_deref()
        .map(|initial| copies(initial, styles(), live()))
        .unwrap_or_default();
    let mut retained = kept();
    retained.stored.retain(|stored| stored.tag != memory.tag);
    if served.is_empty() {
        return;
    }
    if retained.stored.len() >= MOST_STORED {
        retained.stored.remove(0);
    }
    retained.stored.push(Stored {
        tag: memory.tag.to_owned(),
        address: memory.address,
        len: memory.len,
        served,
    });
}

fn copies(initial: &[u8], styles: &[Style], alive: bool) -> Vec<(Option<Style>, &'static [u8])> {
    let fonts = OnceCell::new();
    let mut redrawn: Vec<(Option<Style>, &'static [u8])> = Vec::new();
    for &style in styles {
        match self::redrawn(initial, style, &fonts) {
            Ok(Some(duplicate)) => redrawn.push((Some(style), duplicate)),
            Ok(None) => {}
            Err(NotIconMovie) => break,
        }
    }
    if !alive || redrawn.is_empty() {
        return redrawn;
    }
    let mut looks = vec![(None, own_movie(initial))];
    looks.extend(redrawn);
    looks
        .iter()
        .map(|&(base, base_movie)| (base, combined(initial, base, base_movie, &looks)))
        .collect()
}

fn own_movie(initial: &[u8]) -> &'static [u8] {
    static OWN: Mutex<Vec<&'static [u8]>> = Mutex::new(Vec::new());
    let mut owned = OWN.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(&movie) = owned.iter().find(|&&movie| movie == initial) {
        return movie;
    }
    let movie: &'static [u8] = Box::leak(initial.into());
    if owned.len() < MOST_DRAWN {
        owned.push(movie);
    }
    movie
}

fn served(memory: &InMemory) -> Option<Vec<(Option<Style>, &'static [u8])>> {
    kept()
        .stored
        .iter()
        .find(|stored| {
            stored.tag == memory.tag && stored.address == memory.address && stored.len == memory.len
        })
        .map(|stored| stored.served.clone())
}

/// Answers a movie that loads the icon movie by name with our copy.
fn serve(title: &Title, ui_string: *mut UiString, name: UiString, memory: &InMemory) {
    let Some(copies) = served(memory) else {
        return;
    };
    let picked = pick();
    let Some(&(style, movie)) = copies
        .iter()
        .find(|(base, _)| *base == picked)
        .or_else(|| copies.iter().find(|(base, _)| base.is_none()))
    else {
        return;
    };
    // SAFETY: the name in the caller's record, owned by the caller.
    let Some(contents) =
        unsafe { UiText::read(name) }.and_then(|name| address_text(movie, name.as_str()))
    else {
        return;
    };
    // SAFETY: the title's own string assignment on the answer string, the
    // way the title's function has just assigned it; the text is copied.
    unsafe { (title.assign_string)(ui_string, contents.as_ptr()) };
    log_choice(style);
}

/// The title's movie address function, with the icon movie's address
/// replaced by our copy's.
///
/// The UI runtime calls it from any thread that loads a movie. It takes the
/// [`KEPT`] lock to look up or change an entry, and redraws a movie the
/// store hands over outside it.
extern "system" fn movie_address(
    current: *mut c_void,
    ui_string: *mut UiString,
    location: *const Location,
) {
    let Some(title) = TITLE.get() else {
        return;
    };
    // SAFETY: the title's own function with the title's own arguments.
    unsafe { (title.build_address)(current, ui_string, location) };
    if ui_string.is_null() || location.is_null() {
        return;
    }
    // SAFETY: the caller's record and its answer string, which the caller
    // owns for this call.
    let (
        Location {
            kind: category,
            name,
        },
        answer,
    ) = unsafe { (location.read_unaligned(), ui_string.read_unaligned()) };
    let Ok(request) = Request::try_from(category) else {
        return;
    };
    // SAFETY: the answer the title has just assigned, owned by the caller.
    let Some(answer) = (unsafe { UiText::read(answer) }) else {
        return;
    };
    let Some(memory) = InMemory::parse(answer.as_str()) else {
        return;
    };
    match request {
        // SAFETY: the store has just read the movie into the bytes it names.
        Request::HandedOver => unsafe { keep(&memory) },
        Request::LoadedByAMovie => serve(title, ui_string, name, &memory),
    }
}

static EXPORTED: [AtomicU64; LOOK_MARKERS.len()] =
    [const { AtomicU64::new(0) }; LOOK_MARKERS.len()];

fn look_index(style: Option<Style>) -> usize {
    match style {
        None => 0,
        Some(Style::KeyCaps) => 1,
        Some(Style::PlayStation) => 2,
        Some(Style::Steam) => 3,
    }
}

fn note_exported(exported: &[Exported]) {
    for look in exported {
        EXPORTED[look_index(look.style)].fetch_or(look.numbers, Ordering::Relaxed);
    }
}

fn live_names() -> &'static [Box<[u8]>] {
    static NAMES: OnceLock<Vec<Box<[u8]>>> = OnceLock::new();
    NAMES.get_or_init(|| {
        (0..u64::BITS)
            .map(|number| icon_class(LIVE_PLATFORM, number).into_boxed_slice())
            .collect()
    })
}

fn redirected(name: &[u8]) -> Option<&'static [u8]> {
    if name == LOOK_PROBE {
        return Some(LOOK_MARKERS[look_index(pick())]);
    }
    name.strip_prefix(ICON_CLASS)?;
    let number = icon_number(name).filter(|&number| number < u64::BITS)?;
    let exported = EXPORTED.iter().fold(0, |everything, look| {
        everything | look.load(Ordering::Relaxed)
    });
    if exported & (1 << number) == 0 {
        return None;
    }
    live_names()
        .get(usize::try_from(number).ok()?)
        .map(|name| &**name)
}

static CLASS_LOOKUP: AtomicUsize = AtomicUsize::new(0);

type ClassLookup = unsafe extern "system" fn(usize, usize, *mut u32, *const u8, u32);

const VALUE_KIND_MASK: u32 = 0x1F;
const VALUE_OBJECT: u32 = 0xC;
const VALUE_OBJECT_OFFSET_WORDS: usize = 4;

unsafe fn holds_object(output: *const u32) -> bool {
    !output.is_null()
        && unsafe {
            *output & VALUE_KIND_MASK == VALUE_OBJECT
                && output
                    .add(VALUE_OBJECT_OFFSET_WORDS)
                    .cast::<usize>()
                    .read_unaligned()
                    != 0
        }
}

unsafe extern "system" fn class_lookup(
    vm: usize,
    domain: usize,
    output: *mut u32,
    name: *const u8,
    length: u32,
) {
    let initial: ClassLookup = unsafe { mem::transmute(CLASS_LOOKUP.load(Ordering::Acquire)) };
    let requested = (!output.is_null() && !name.is_null() && length > 0 && length <= 256)
        .then(|| unsafe { slice::from_raw_parts(name, length as usize) });
    if let Some(alternate) = requested.and_then(redirected) {
        unsafe {
            initial(
                vm,
                domain,
                output,
                alternate.as_ptr(),
                alternate.len() as u32,
            )
        };
        if unsafe { holds_object(output) } {
            return;
        }
    }
    unsafe { initial(vm, domain, output, name, length) }
}

#[cfg(test)]
mod tests {
    use std::ffi::{CStr, c_char, c_void};
    use std::mem;
    use std::ptr;
    use std::slice;
    use std::sync::Mutex;

    use std::sync::atomic::{AtomicU8, Ordering};

    use super::super::playstation::tests::title_like;
    use super::super::{ICON_CLASS, LIVE_PLATFORM, LOOK_MARKERS, LOOK_PROBE, Style, icon_class};
    use super::{
        CHOICE, CLASS_LOOKUP, Choice, EXPORTED, InMemory, LARGEST_MOVIE_BYTES, Location, Request,
        TEXT_BUFFER_BYTES, TITLE, Title, UiString, UiText, VALUE_OBJECT, VALUE_OBJECT_OFFSET_WORDS,
        address_text, class_lookup, copies, holds_object, movie_address, redirected,
    };

    /// A UI runtime string block: twelve bytes of header, then the text and
    /// its NUL, in words so that it is aligned like the title's.
    fn block(contents: &[u8]) -> Vec<u64> {
        let mut raw_bytes = vec![0u8; 12];
        raw_bytes.extend(contents);
        raw_bytes.push(0);
        raw_bytes.resize(raw_bytes.len().next_multiple_of(8), 0);
        let (data_words, _) = raw_bytes.as_chunks::<8>();
        data_words
            .iter()
            .map(|data_word| u64::from_le_bytes(*data_word))
            .collect()
    }

    fn string(block: &[u64]) -> UiString {
        UiString(block.as_ptr().addr())
    }

    #[test]
    fn an_address_in_memory_gives_its_address_length_and_tag() {
        assert_eq!(
            InMemory::parse("memory:$00000000DEADBEEF,300,0:tag-one"),
            Some(InMemory {
                address: 0xDEAD_BEEF,
                len: 300,
                tag: "tag-one",
            })
        );
    }

    #[test]
    fn other_addresses_are_not_in_memory() {
        for contents in [
            "disk:/our/movie",
            "memory:$0000000000000000,10,0:tag",
            "memory:$00000000DEADBEEF,0,0:tag",
            "memory:$00000000DEADBEEF,7,0:tag",
            "memory:$00000000DEADBEEF,ten,0:tag",
            "memory:$00000000DEADBEEF,10,0",
            "memory:$XYZ,10,0:tag",
        ] {
            assert_eq!(InMemory::parse(contents), None, "{contents}");
        }
        let too_large = format!("memory:$00000000DEADBEEF,{},0:tag", LARGEST_MOVIE_BYTES + 1);
        assert_eq!(InMemory::parse(&too_large), None);
        assert!(InMemory::parse("memory:$00000000DEADBEEF,8,0:tag").is_some());
    }

    #[test]
    fn our_address_text_parses_back_to_our_movie() {
        let movie = [1u8; 9];

        let contents = address_text(&movie, "our.movie").unwrap();

        assert_eq!(
            InMemory::parse(contents.to_str().unwrap()),
            Some(InMemory {
                address: movie.as_ptr().addr(),
                len: 9,
                tag: "velo:our.movie",
            })
        );
    }

    #[test]
    fn a_string_gives_its_text_whatever_its_flag_bits() {
        let block = block(b"memory:$1,2,0:tag");

        // SAFETY: the block is ours and ends in a NUL.
        let read = unsafe { UiText::read(UiString(block.as_ptr().addr() | 2)) };

        assert_eq!(read.as_ref().map(UiText::as_str), Some("memory:$1,2,0:tag"));
    }

    #[test]
    fn a_null_an_empty_an_overlong_or_a_wrapping_string_gives_nothing() {
        let empty = block(b"");
        let longest = block(&[b'a'; TEXT_BUFFER_BYTES - 1]);
        let overlong = block(&[b'a'; TEXT_BUFFER_BYTES]);

        // SAFETY: a null string and one whose text would start past the end
        // of the address space are not read; the blocks are ours, end in a
        // NUL and are read no further than it.
        let read = unsafe {
            [
                UiText::read(UiString(1)).is_some(),
                UiText::read(UiString(usize::MAX)).is_some(),
                UiText::read(string(&empty)).is_some(),
                UiText::read(string(&longest)).is_some(),
                UiText::read(string(&overlong)).is_some(),
            ]
        };

        assert_eq!(read, [false, false, false, true, false]);
    }

    #[test]
    fn only_two_kinds_of_request_are_acted_on() {
        assert_eq!(Request::try_from(0), Ok(Request::HandedOver));
        assert_eq!(Request::try_from(3), Ok(Request::LoadedByAMovie));
        for category in [1, 2, 4, u32::MAX] {
            assert_eq!(Request::try_from(category), Err(category));
        }
    }

    /// A stand-in for the title's function: the answer is the string its
    /// first argument names.
    unsafe extern "system" fn build_address(
        current: *mut c_void,
        ui_string: *mut UiString,
        _: *const Location,
    ) {
        // SAFETY: the test passes a live answer slot.
        unsafe { ui_string.write(UiString(current.addr())) };
    }

    static ASSIGNED: Mutex<Vec<String>> = Mutex::new(Vec::new());

    /// A stand-in for the title's string assignment: it records the text.
    unsafe extern "system" fn assign_string(_: *mut UiString, contents: *const c_char) {
        // SAFETY: the hook passes NUL-terminated text.
        let contents = unsafe { CStr::from_ptr(contents) }
            .to_str()
            .unwrap()
            .to_owned();
        ASSIGNED.lock().unwrap().push(contents);
    }

    /// Asks the hook as the UI runtime would: `kind` of request, the name
    /// `name` names, and the store's answer `answer` names. Returns the
    /// texts the hook assigned.
    fn ask(category: u32, name: &[u64], answer: &[u64]) -> Vec<String> {
        let location = Location {
            kind: category,
            name: string(name),
        };
        let mut output = UiString(0);
        movie_address(
            answer.as_ptr().cast_mut().cast(),
            &raw mut output,
            &raw const location,
        );
        assert_eq!(output.0, answer.as_ptr().addr());
        mem::take(&mut *ASSIGNED.lock().unwrap())
    }

    fn in_memory(movie: &[u8], marker: &str) -> Vec<u64> {
        block(
            format!(
                "memory:${:016X},{},0:{marker}",
                movie.as_ptr().addr(),
                movie.len()
            )
            .as_bytes(),
        )
    }

    static WANTED: AtomicU8 = AtomicU8::new(1);

    fn want(style: Option<Style>) {
        let code = match style {
            None => 0,
            Some(Style::KeyCaps) => 1,
            Some(Style::PlayStation) => 2,
            Some(Style::Steam) => 3,
        };
        WANTED.store(code, Ordering::Relaxed);
    }

    #[test]
    fn a_movie_loaded_by_name_is_answered_with_the_redrawn_copy_of_what_the_store_holds() {
        assert!(
            TITLE
                .set(Title {
                    build_address,
                    assign_string,
                })
                .is_ok()
        );
        assert!(
            CHOICE
                .set(Choice {
                    styles: vec![Style::KeyCaps, Style::PlayStation, Style::Steam],
                    pick: Box::new(|| match WANTED.load(Ordering::Relaxed) {
                        1 => Some(Style::KeyCaps),
                        2 => Some(Style::PlayStation),
                        3 => Some(Style::Steam),
                        _ => None,
                    }),
                    live: true,
                })
                .is_ok()
        );
        let name = block(b"our.movie");
        let icons = title_like();
        let again = icons.clone();
        let another = [&b"GFX\x0b"[..], &13u32.to_le_bytes(), &[0; 5]].concat();
        let (single, two) = (in_memory(&icons, "tag-one"), in_memory(&again, "tag-two"));

        // Nothing is kept yet: the title's answer stands.
        assert_eq!(ask(3, &name, &single), [""; 0]);

        assert_eq!(ask(0, &name, &single), [""; 0]);
        let served = ask(3, &name, &single);
        assert_eq!(served.len(), 1);
        let ours = InMemory::parse(&served[0]).unwrap();
        assert_eq!(ours.tag, "velo:our.movie");
        assert_ne!(ours.address, icons.as_ptr().addr());
        // Only a movie loaded by a movie is answered with the copy.
        assert_eq!(ask(2, &name, &single), [""; 0]);

        // The same movie under another tag shares the copy.
        assert_eq!(ask(0, &name, &two), [""; 0]);
        assert_eq!(ask(3, &name, &two), served);

        // The tag at another address is not the movie the copy was made of.
        let moved = in_memory(&again, "tag-one");
        assert_eq!(ask(3, &name, &moved), [""; 0]);

        // Another movie handed over under the tag ends the copy's use there.
        let replaced = in_memory(&another, "tag-one");
        assert_eq!(ask(0, &name, &replaced), [""; 0]);
        assert_eq!(ask(3, &name, &single), [""; 0]);
        assert_eq!(ask(3, &name, &two), served);

        want(Some(Style::PlayStation));
        let symbols = ask(3, &name, &two);
        assert_eq!(symbols.len(), 1);
        assert_ne!(symbols, served);
        assert_eq!(InMemory::parse(&symbols[0]).unwrap().tag, ours.tag);
        want(None);
        let xbox = ask(3, &name, &two);
        assert_eq!(xbox.len(), 1);
        assert_ne!(xbox, served);
        assert_ne!(xbox, symbols);
        want(Some(Style::KeyCaps));
        assert_eq!(ask(3, &name, &two), served);
        want(Some(Style::PlayStation));
        assert_eq!(ask(3, &name, &two), symbols, "each style is drawn once");

        let exported = EXPORTED.each_ref().map(|look| look.load(Ordering::Relaxed));
        assert!(
            exported.iter().all(|&numbers| numbers != 0),
            "{exported:x?}"
        );
        let number = exported[1].trailing_zeros();
        let class = [ICON_CLASS, number.to_string().as_bytes()].concat();
        let alive = icon_class(LIVE_PLATFORM, number);
        assert_eq!(redirected(&class).map(<[u8]>::to_vec), Some(alive));
        want(Some(Style::PlayStation));
        assert_eq!(redirected(LOOK_PROBE), Some(LOOK_MARKERS[2]));
        want(Some(Style::KeyCaps));
        assert_eq!(redirected(LOOK_PROBE), Some(LOOK_MARKERS[1]));
        want(None);
        assert_eq!(redirected(LOOK_PROBE), Some(LOOK_MARKERS[0]));
        assert_eq!(redirected(b"platform_xbsx.input_icons.Main"), None);
        let everything = exported
            .iter()
            .fold(0, |everything, &look| everything | look);
        let missing = (0..u64::BITS)
            .find(|&index| everything & (1 << index) == 0)
            .unwrap();
        assert_eq!(
            redirected(&[ICON_CLASS, missing.to_string().as_bytes()].concat()),
            None
        );
    }

    static ALTERNATE_ANSWER: AtomicU8 = AtomicU8::new(0);
    static ASKED: Mutex<Vec<Vec<u8>>> = Mutex::new(Vec::new());
    const TITLES_CLASS: usize = 0x7171;
    const OUR_CLASS: usize = 0x0042;

    fn value(category: u32, object: usize) -> [u32; 8] {
        let mut data_words = [0u32; 8];
        data_words[0] = category;
        let pointer = object.to_le_bytes();
        for (data_word, raw_bytes) in data_words[VALUE_OBJECT_OFFSET_WORDS..]
            .iter_mut()
            .zip(pointer.chunks(4))
        {
            *data_word = u32::from_le_bytes(raw_bytes.try_into().unwrap());
        }
        data_words
    }

    unsafe extern "system" fn stand_in(
        _vm: usize,
        _domain: usize,
        output: *mut u32,
        name: *const u8,
        length: u32,
    ) {
        let name = unsafe { slice::from_raw_parts(name, length as usize) }.to_vec();
        let ours = LOOK_MARKERS.contains(&&*name);
        ASKED.lock().unwrap().push(name);
        let answer = match (ours, ALTERNATE_ANSWER.load(Ordering::Relaxed)) {
            (false, _) => value(VALUE_OBJECT, TITLES_CLASS),
            (true, 0) => value(VALUE_OBJECT, OUR_CLASS),
            (true, 1) => value(VALUE_OBJECT, 0),
            (true, _) => value(0, 0),
        };
        unsafe { ptr::copy_nonoverlapping(answer.as_ptr(), output, answer.len()) };
    }

    #[test]
    fn a_lookup_of_ours_that_finds_no_class_falls_back_to_the_titles_name() {
        CLASS_LOOKUP.store(stand_in as *const () as usize, Ordering::Release);
        let requested = LOOK_PROBE;
        let object = |output: &[u32; 8]| {
            let mut pointer = [0u8; 8];
            for (raw_bytes, data_word) in pointer
                .chunks_mut(4)
                .zip(&output[VALUE_OBJECT_OFFSET_WORDS..])
            {
                raw_bytes.copy_from_slice(&data_word.to_le_bytes());
            }
            usize::from_le_bytes(pointer)
        };
        for (answer, expected, calls) in [
            (0, OUR_CLASS, 1),
            (1, TITLES_CLASS, 2),
            (2, TITLES_CLASS, 2),
        ] {
            ALTERNATE_ANSWER.store(answer, Ordering::Relaxed);
            ASKED.lock().unwrap().clear();
            let mut output = [0u32; 8];
            unsafe {
                class_lookup(
                    0,
                    0,
                    output.as_mut_ptr(),
                    requested.as_ptr(),
                    requested.len() as u32,
                )
            };
            let names = ASKED.lock().unwrap().clone();
            assert_eq!(names.len(), calls, "answer {answer}: {names:?}");
            assert!(LOOK_MARKERS.contains(&&*names[0]), "ours is asked first");
            if calls == 2 {
                assert_eq!(names[1], requested, "then the title's own name");
            }
            assert_eq!(object(&output), expected, "answer {answer}");
        }
    }

    #[test]
    fn only_an_object_with_a_pointer_counts_as_a_found_class() {
        unsafe {
            assert!(!holds_object(ptr::null()));
            assert!(holds_object(value(VALUE_OBJECT, OUR_CLASS).as_ptr()));
            assert!(!holds_object(value(VALUE_OBJECT, 0).as_ptr()));
            assert!(!holds_object(value(0, OUR_CLASS).as_ptr()));
            assert!(!holds_object(value(VALUE_OBJECT | 0x20, 0).as_ptr()));
        }
    }

    #[test]
    fn a_fixed_look_is_served_alone_and_a_live_one_carries_every_look() {
        let icons = title_like();
        let carries_live_icons = |movie: &[u8]| {
            movie
                .windows(LIVE_PLATFORM.len())
                .any(|raw_bytes| raw_bytes == LIVE_PLATFORM)
        };

        let fixed = copies(&icons, &[Style::PlayStation], false);
        let alive = copies(
            &icons,
            &[Style::KeyCaps, Style::PlayStation, Style::Steam],
            true,
        );

        assert_eq!(
            fixed.iter().map(|&(look, _)| look).collect::<Vec<_>>(),
            [Some(Style::PlayStation)]
        );
        assert!(!carries_live_icons(fixed[0].1));
        assert_eq!(
            alive.iter().map(|&(look, _)| look).collect::<Vec<_>>(),
            [
                None,
                Some(Style::KeyCaps),
                Some(Style::PlayStation),
                Some(Style::Steam)
            ]
        );
        assert!(alive.iter().all(|&(_, movie)| carries_live_icons(movie)));
    }
}

#[cfg(test)]
mod live_mode_tests {
    use super::*;
    #[test]
    fn selection_switches_among_all_loaded_looks_and_back_to_auto() {
        let styles = [
            Some(Style::Steam),
            None,
            Some(Style::PlayStation),
            Some(Style::KeyCaps),
            Some(Style::Steam),
        ];
        for (chosen_mode, expected) in styles.into_iter().enumerate() {
            assert_eq!(
                live_style(chosen_mode as u8, &|| Some(Style::Steam)),
                expected
            );
        }
    }
}
