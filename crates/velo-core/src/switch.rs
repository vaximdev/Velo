//! Settings read from environment variables: on/off switches, and words out of a fixed list.
//!
//! A switch is on for `1`, `on`, `true` and `yes`, and off for `0`, `off`, `false`, `no` and an
//! empty value. Anything else counts as on, with a warning. Words are compared without case and
//! without the spaces around them, because cmd keeps those: `set VELO_X=0 && ...` stores `"0 "`.
//!
//! Nothing is remembered here. Each call looks the variable up again, and warns again, so a caller
//! that wants one answer for the whole run stores it.

use std::env;
use std::ffi::OsStr;

const ON_WORDS: [&str; 4] = ["1", "on", "true", "yes"];
const OFF_WORDS: [&str; 5] = ["", "0", "off", "false", "no"];

/// Whether the switch `name` is on. Unset is off.
pub fn on(name: &str) -> bool {
    value_on(name, env::var_os(name).as_deref())
}

/// [`on`] for a value the caller has read; `name` is for the warning.
pub(crate) fn value_on(name: &str, value: Option<&OsStr>) -> bool {
    let Some(value) = value else {
        return false;
    };
    reading(value).unwrap_or_else(|| {
        tracing::warn!("{name}: {value:?} is not a switch word, read as on; use 1 or 0");
        true
    })
}

/// What a switch's value says, or `None` if it is no switch word.
fn reading(value: &OsStr) -> Option<bool> {
    let value = value.to_string_lossy();
    let is_in = |data_words: &[&str]| find_word(&value, data_words).is_some();
    if is_in(&ON_WORDS) {
        Some(true)
    } else if is_in(&OFF_WORDS) {
        Some(false)
    } else {
        None
    }
}

/// The one of `words` that the variable `name` is set to. `None` if it is unset or empty, and,
/// with a warning, if it is something else; what that means is up to the caller.
pub fn word<'a>(name: &str, data_words: &[&'a str]) -> Option<&'a str> {
    word_in(name, env::var_os(name).as_deref(), data_words)
}

/// [`word`] for a value the caller has read; `name` is for the warning.
pub fn word_in<'a>(name: &str, value: Option<&OsStr>, words: &[&'a str]) -> Option<&'a str> {
    let value = value?;
    let contents = value.to_string_lossy();
    if contents.trim().is_empty() {
        return None;
    }
    let located = find_word(&contents, words);
    if located.is_none() {
        tracing::warn!("{name}: {value:?} is none of {}; ignored", words.join(", "));
    }
    located
}

fn find_word<'a>(contents: &str, data_words: &[&'a str]) -> Option<&'a str> {
    let contents = contents.trim();
    data_words
        .iter()
        .find(|data_word| data_word.eq_ignore_ascii_case(contents))
        .copied()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn switch_words_ignore_case_and_surrounding_space() {
        let cases: [(Option<bool>, &[&str]); 3] = [
            (Some(true), &["1", "on", "yes", "TRUE", " 1 "]),
            (
                Some(false),
                &[
                    "0", "", "off", "OFF", "false", "No", " 0", "0 ", "0\r", " off ",
                ],
            ),
            (None, &["2", "00", "offline", "disabled", "\"0\""]),
        ];
        for (expected, values) in cases {
            for value in values {
                assert_eq!(reading(OsStr::new(value)), expected, "{value:?}");
            }
        }
    }

    #[test]
    fn a_switch_is_off_when_unset_and_on_for_an_unknown_word() {
        let enabled = |value: Option<&str>| value_on("VELO_TEST", value.map(OsStr::new));
        assert!(!enabled(None));
        assert!(!enabled(Some("0")));
        assert!(!enabled(Some("")));
        assert!(enabled(Some("1")));
        assert!(enabled(Some("garbage")));
    }

    #[test]
    fn a_word_comes_back_as_the_list_spells_it() {
        let choice =
            |value: Option<&str>| word_in("VELO_TEST", value.map(OsStr::new), &["auto", "Fast"]);
        assert_eq!(choice(Some(" FAST ")), Some("Fast"));
        assert_eq!(choice(Some("auto")), Some("auto"));
        for nothing in [None, Some(""), Some("  "), Some("slow")] {
            assert_eq!(choice(nothing), None, "{nothing:?}");
        }
    }
}
