//! The language of what the player reads. Protocol text and saved values stay English.
//!
//! `build.rs` turns `locales/*.json` into [`CATALOGS`]. A key without a text in the chosen language
//! shows the English one, and a key without that shows itself.

mod template;
mod width;

use std::env;
use std::fmt::Display;
use std::sync::atomic::{AtomicUsize, Ordering};

pub use width::{char_width, display_width};

/// The variable that names a language, if the caller of [`initialize`] does not.
pub const LANGUAGE: &str = "VELO_LANGUAGE";

struct Catalog {
    tag: &'static str,
    name: &'static str,
    /// Other tags for the same language.
    aliases: &'static [&'static str],
    /// Key and text, sorted by key.
    messages: &'static [(&'static str, &'static str)],
}

include!(concat!(env!("OUT_DIR"), "/locales.rs"));

impl Catalog {
    /// The catalog for a tag such as `pt-BR` or `zh_CN.UTF-8`: the one with that very tag, else
    /// with the tag less its last part, and so on.
    fn find(marker: &str) -> Option<usize> {
        let marker = marker.trim();
        let finish = marker.find(['.', '@']).unwrap_or(marker.len());
        let marker = marker[..finish].replace('_', "-");
        let mut desired = marker.as_str();
        loop {
            if let Some(index) = CATALOGS.iter().position(|catalog| catalog.is(desired)) {
                return Some(index);
            }
            desired = &desired[..desired.rfind('-')?];
        }
    }

    fn is(&self, marker: &str) -> bool {
        self.tag.eq_ignore_ascii_case(marker)
            || self
                .aliases
                .iter()
                .any(|alias| alias.eq_ignore_ascii_case(marker))
    }

    fn message(&self, lookup_key: &str) -> Option<&'static str> {
        self.messages
            .binary_search_by(|(another, _)| (*another).cmp(lookup_key))
            .ok()
            .map(|index| self.messages[index].1)
    }
}

/// An index into [`CATALOGS`].
static CURRENT: AtomicUsize = AtomicUsize::new(ENGLISH);

fn current() -> &'static Catalog {
    &CATALOGS[CURRENT.load(Ordering::Acquire)]
}

/// Chooses the language at the start: `explicit`, else `VELO_LANGUAGE`, else the system's.
pub fn initialize(explicit: Option<&str>) {
    let variable = || env::var(LANGUAGE).ok();
    let index = match given(explicit) {
        Some(marker) => choose(Some(marker), system_languages),
        None => choose(given(variable().as_deref()), system_languages),
    };
    CURRENT.store(index, Ordering::Release);
}

/// Changes the language of a running program, as the settings menu does. `None`, `auto` and
/// `system` go back to the system's.
pub fn set_language(marker: Option<&str>) {
    let index = choose(given(marker), system_languages);
    CURRENT.store(index, Ordering::Release);
}

/// A tag that says something.
fn given(marker: Option<&str>) -> Option<&str> {
    marker.map(str::trim).filter(|marker| !marker.is_empty())
}

/// The catalog for a tag that was asked for. An unknown one means English and not the system's
/// language, which the player may not expect. `system` lists that language and its fallbacks.
fn choose(requested: Option<&str>, system: impl FnOnce() -> Vec<String>) -> usize {
    let follows_system = |marker: &&str| {
        ["auto", "system"]
            .iter()
            .any(|item| item.eq_ignore_ascii_case(marker))
    };
    let located = match requested.filter(|marker| !follows_system(marker)) {
        Some(marker) => Catalog::find(marker),
        None => system().iter().find_map(|marker| Catalog::find(marker)),
    };
    located.unwrap_or(ENGLISH)
}

#[cfg(windows)]
fn system_languages() -> Vec<String> {
    use std::ptr::null_mut;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetUserPreferredUILanguages(
            flags: u32,
            count: *mut u32,
            names: *mut u16,
            len: *mut u32,
        ) -> i32;
    }
    const MUI_LANGUAGE_NAME: u32 = 8;

    let mut total = 0;
    let mut length = 0;
    // SAFETY: without a buffer it only stores the length it needs, in UTF-16 units.
    let requested = unsafe {
        GetUserPreferredUILanguages(MUI_LANGUAGE_NAME, &mut total, null_mut(), &mut length)
    };
    if requested == 0 {
        return Vec::new();
    }
    let mut names = vec![0u16; length as usize];
    // SAFETY: the buffer has the `len` units it is said to have.
    let filled = unsafe {
        GetUserPreferredUILanguages(
            MUI_LANGUAGE_NAME,
            &mut total,
            names.as_mut_ptr(),
            &mut length,
        )
    };
    if filled == 0 {
        return Vec::new();
    }
    // Each name ends with a null, and an empty one ends the list.
    names
        .split(|unit| *unit == 0)
        .take_while(|name| !name.is_empty())
        .map(String::from_utf16_lossy)
        .collect()
}

#[cfg(not(windows))]
fn system_languages() -> Vec<String> {
    ["LC_ALL", "LC_MESSAGES", "LANG"]
        .iter()
        .filter_map(|name| env::var(name).ok())
        .filter(|marker| !marker.is_empty())
        .take(1)
        .collect()
}

/// The tag and the name, in the language itself, of every language there is.
pub fn languages() -> impl Iterator<Item = (&'static str, &'static str)> {
    CATALOGS.iter().map(|catalog| (catalog.tag, catalog.name))
}

/// The tag of the language in use.
pub fn language() -> &'static str {
    current().tag
}

/// The tag of the language that `tag` would choose.
pub fn language_tag(marker: &str) -> Option<&'static str> {
    Some(CATALOGS[Catalog::find(marker)?].tag)
}

/// The name of the language that `tag` would choose.
pub fn language_name(marker: &str) -> Option<&'static str> {
    Some(CATALOGS[Catalog::find(marker)?].name)
}

/// The text for `key`, in English if need be.
pub fn lookup(lookup_key: &str) -> Option<&'static str> {
    current()
        .message(lookup_key)
        .or_else(|| CATALOGS[ENGLISH].message(lookup_key))
}

/// The text for `key`, or `key` itself.
pub fn text(lookup_key: &str) -> &str {
    lookup(lookup_key).unwrap_or(lookup_key)
}

/// The text for `key` with `{0}`, `{1}` and so on replaced by `args`.
pub fn format(lookup_key: &str, arguments: &[&dyn Display]) -> String {
    template::fill(text(lookup_key), arguments)
}

#[cfg(test)]
mod tests;
