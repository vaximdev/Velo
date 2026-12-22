use std::collections::BTreeSet;

use super::*;

#[test]
fn a_tag_finds_its_language_in_any_spelling() {
    for (marker, language) in [
        ("en", "en"),
        ("en-GB", "en"),
        ("en_US.UTF-8", "en"),
        ("de-AT", "de"),
        ("fr-CA", "fr"),
        ("es-ES", "es"),
        ("es_MX.UTF-8", "es"),
        ("pl-PL", "pl"),
        ("pt", "pt-BR"),
        ("pt-BR", "pt-BR"),
        ("pt_BR.UTF-8", "pt-BR"),
        ("ru", "ru"),
        ("ru-RU", "ru"),
        ("ru_RU.UTF-8", "ru"),
        ("tr-TR", "tr"),
        ("ZH_cn.UTF-8@Hans", "zh-CN"),
        ("zh-Hant-TW", "zh-TW"),
        ("zh-HK", "zh-TW"),
        ("  zh-CN  ", "zh-CN"),
    ] {
        assert_eq!(language_tag(marker), Some(language), "{marker:?}");
    }
    assert_eq!(language_tag(""), None);
    assert_eq!(language_tag("xx-YY"), None);
}

#[test]
fn a_tag_that_was_asked_for_goes_before_the_system() {
    let chosen = |requested, system: &[&str]| {
        let system = system.iter().map(ToString::to_string).collect();
        CATALOGS[choose(given(requested), || system)].tag
    };
    assert_eq!(chosen(Some("en"), &["zh-CN"]), "en");
    assert_eq!(chosen(Some("xx-YY"), &["zh-CN"]), "en", "unknown");
    assert_eq!(
        chosen(Some("auto"), &["xx_YY.UTF-8", "zh_CN.UTF-8"]),
        "zh-CN"
    );
    assert_eq!(chosen(Some("SYSTEM"), &["de-DE"]), "de");
    assert_eq!(chosen(Some("   "), &["de-DE"]), "de");
    assert_eq!(chosen(None, &["de-DE"]), "de");
    assert_eq!(chosen(None, &[]), "en");
}

#[test]
fn no_two_languages_answer_to_one_tag() {
    assert_eq!(CATALOGS.len(), 10);
    let mut tags = BTreeSet::new();
    for catalog in CATALOGS {
        for marker in catalog.aliases.iter().chain([&catalog.tag]) {
            assert!(tags.insert(marker.to_ascii_lowercase()), "{marker:?} twice");
        }
    }
}

#[test]
fn every_language_has_every_text_with_the_same_places() {
    let english = &CATALOGS[ENGLISH];
    for catalog in CATALOGS {
        let marker = catalog.tag;
        assert!(
            catalog
                .messages
                .is_sorted_by(|first, second| first.0 < second.0),
            "{marker}"
        );
        let untranslated: Vec<_> = english
            .messages
            .iter()
            .filter(|(lookup_key, _)| catalog.message(lookup_key).is_none())
            .map(|(lookup_key, _)| *lookup_key)
            .collect();
        assert!(untranslated.is_empty(), "{marker} lacks {untranslated:?}");
        for (lookup_key, contents) in catalog.messages {
            let initial = english.message(lookup_key).expect("checked by build.rs");
            assert_eq!(places(contents), places(initial), "{marker}: {lookup_key}");
        }
    }
}
/// What stands between braces in `text`.
fn places(contents: &str) -> BTreeSet<&str> {
    contents
        .split('{')
        .skip(1)
        .filter_map(|piece| Some(piece.split_once('}')?.0))
        .collect()
}
