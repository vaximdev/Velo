use super::super::take_saved;
use std::collections::BTreeSet;
use std::env;
use std::fs;
use std::path::Path;
use std::process;
use std::process::Child;
use std::process::Command;
use std::time::Instant;

use velo_game::settings::SETTINGS;
use velo_ingame_ui::SettingId;
use velo_settings_core::registry::{REGISTRY, Surface};
use velo_settings_core::toml::VeloDoc;

use super::super::contract::{
    Observation, Row, changed, dense_defaults, law2_sweep, observe, pinned, pinned_for, row_of,
};
use super::super::velo_config::{self, VeloDocument};
use super::super::{Opt, State, file, store};

const SHARD: &str = "VELO_TEST_CONTRACT_SHARD";
const SHARDS: usize = 8;
use super::{Link, apply, apply_pending_velo_edit, boot_from, link, shown, stage_velo_persist};

const CHILD: &str = "VELO_TEST_CONTRACT_F10";
const OVERRIDES: &str =
    "\n[overrides]\nVELO_CONTRACT_SENTINEL = \"kept verbatim\"\nVELO_SKIP_INTRO = \"\"\n";

// All engine/F10 contract pins burned to zero!
const PINNED_LAW2: &[&str] = &[];
const PINNED_F10_DISPLAY: &[&str] = &[];
const PINNED_F10_SAVES: &[&str] = &[];
const PINNED_UNOFFERED: &[&str] = &[];

fn isolated(name: &str, shards: usize, content: impl FnOnce(&Path, &dyn Fn(usize) -> bool)) {
    if env::var_os(CHILD).is_none() {
        let children: Vec<(usize, Child)> = (0..shards)
            .map(|shard| {
                let mut child = Command::new(env::current_exe().unwrap());
                child.args([
                    "--exact",
                    &format!("settings::overlay::contract::{name}"),
                    "--include-ignored",
                    "--nocapture",
                ]);
                for (variable, _) in env::vars_os() {
                    if variable.to_string_lossy().starts_with("VELO_") {
                        child.env_remove(variable);
                    }
                }
                child.env(CHILD, name).env(SHARD, shard.to_string());
                (shard, child.spawn().unwrap())
            })
            .collect();
        for (shard, mut child) in children {
            assert!(
                child.wait().unwrap().success(),
                "{name} shard {shard} of {shards}"
            );
        }
        return;
    }
    let shard: usize = env::var(SHARD)
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(0);
    let folder = env::temp_dir().join(format!(
        "velo-contract-f10-{}-{name}-{shard}",
        process::id()
    ));
    let _ = fs::remove_dir_all(&folder);
    fs::create_dir_all(&folder).unwrap();
    velo_config::set_active_path(Some(folder.join("velo.toml")));
    content(&folder, &|index| index % shards == shard);
    let _ = fs::remove_dir_all(&folder);
}

fn f10_state(folder: &Path, contents: &str) -> State {
    fs::write(folder.join("velo.toml"), contents).unwrap();
    let document = VeloDocument::from_file_text(contents);
    let hud = velo_config::read_menu_values(&document).remove("overlay_hud");
    let mut current_state = State {
        path: folder.join("settings.ini"),
        file: file::File::parse(""),
        opts: SETTINGS
            .iter()
            .map(|definition| Opt {
                def: definition,
                wanted: None,
                running: None,
                launch_value: None,
                queued: None,
                title: None,
                env: None,
            })
            .collect(),
        store: store::Store::default(),
        manager: None,
        live: true,
        applied: false,
    };
    for (lookup_key, value) in velo_config::read_game_settings(&document) {
        if let Some(this_opts) = current_state
            .opts
            .iter_mut()
            .find(|option| option.def.key == lookup_key)
            && take_saved(this_opts, &value)
        {
            this_opts.running = this_opts.wanted;
        }
    }
    let _ = current_state.store.canon_doc.set(document.canonical_doc());
    store::set_cached_value(&mut current_state, "overlay_hud", hud.as_deref());
    current_state
}

fn f10_seen(folder: &Path, contents: &str) -> Observation {
    let settings = boot_from(&f10_state(folder, contents));
    SettingId::ALL
        .into_iter()
        .map(|everything| {
            (
                format!("f10 {everything:?}"),
                format!("{:?}", settings.known(everything)),
            )
        })
        .collect()
}

fn observe_all(folder: &Path, contents: &str) -> Observation {
    let mut visited = observe(contents);
    visited.extend(f10_seen(folder, contents));
    visited
}

fn offered_by(table_row: Row) -> Vec<SettingId> {
    SettingId::ALL
        .into_iter()
        .filter(|everything| {
            everything.canon().is_some_and(|canon| {
                canon.section == table_row.section() && canon.key == table_row.key()
            })
        })
        .collect()
}

fn runtime_display(id: SettingId) -> bool {
    matches!(
        link(id),
        Link::KbmEnabled
            | Link::KeyboardDriving
            | Link::Achievements
            | Link::Session
            | Link::Template
    )
}

#[test]
fn law2_every_value_off_its_default_has_a_distinct_effect_through_boot_and_f10() {
    isolated(
        "law2_every_value_off_its_default_has_a_distinct_effect_through_boot_and_f10",
        SHARDS,
        |folder, keep| {
            let started = Instant::now();
            let sweep = law2_sweep(&|contents| observe_all(folder, contents), keep);
            println!(
                "law2: {} cases over {} rows in {:?}",
                sweep.cases,
                Row::all().count(),
                started.elapsed()
            );
            for (location, channels) in &sweep.channels {
                println!(
                    "law2 channels {location}: {}",
                    channels.iter().cloned().collect::<Vec<_>>().join(",")
                );
            }
            assert!(sweep.cases > 40, "{} cases", sweep.cases);
            assert_eq!(
                sweep.violations,
                pinned_for(PINNED_LAW2, keep),
                "{:#?}",
                sweep.violations
            );
        },
    );
}

#[test]
fn law2_f10_shows_exactly_the_saved_value_of_every_row_it_offers() {
    isolated(
        "law2_f10_shows_exactly_the_saved_value_of_every_row_it_offers",
        SHARDS,
        |folder, keep| {
            let mut problems = Vec::new();
            let mut checked = 0;
            let mut runtime = BTreeSet::new();
            for (_, table_row) in Row::all().enumerate().filter(|(index, _)| keep(*index)) {
                let ids = offered_by(table_row);
                if ids.is_empty() {
                    continue;
                }
                for contents in table_row.variants() {
                    let current_state = f10_state(folder, &table_row.with(&contents).to_toml());
                    let stored = table_row.typed(&contents);
                    for identifier in &ids {
                        if runtime_display(*identifier) {
                            runtime.insert(format!("{identifier:?}"));
                            continue;
                        }
                        let canon = identifier.canon().expect("canon");
                        let matching: Vec<usize> = canon
                            .tokens
                            .iter()
                            .enumerate()
                            .filter(|(_, token)| {
                                !token.is_empty() && table_row.typed(token) == stored
                            })
                            .map(|(index, _)| index)
                            .collect();
                        let actual = shown(&current_state, *identifier);
                        checked += 1;
                        let fits = match actual {
                            Some(this_actual) => matching.contains(&usize::from(this_actual)),
                            None => matching.is_empty(),
                        };
                        if !fits {
                            let token = actual
                                .and_then(|this_actual| canon.tokens.get(usize::from(this_actual)))
                                .copied();
                            problems.push(format!(
                                "{}={contents} {identifier:?}: F10 shows {token:?}",
                                table_row.location()
                            ));
                        }
                    }
                }
            }
            println!(
                "f10 display: {checked} checks; shown from the running game instead: {runtime:?}"
            );
            assert!(checked > 0, "{checked}");
            problems.sort();
            let mut pins = pinned_for(PINNED_F10_DISPLAY, keep);
            pins.sort();
            assert_eq!(problems, pins, "{problems:#?}");
        },
    );
}

#[test]
fn law2_every_row_both_surfaces_share_has_an_f10_row() {
    let unoffered: Vec<String> = REGISTRY
        .iter()
        .filter(|definition| {
            definition.surface == Surface::Both && offered_by(Row::Setting(*definition)).is_empty()
        })
        .map(|definition| format!("{}.{}", definition.section, definition.key))
        .collect();
    assert_eq!(unoffered, pinned(PINNED_UNOFFERED), "{unoffered:#?}");
}

#[derive(Clone, Copy, Debug)]
enum Route {
    Canon,
    Kept,
    Opt,
}

fn unrelated(table_row: Row, route: Route) -> (SettingId, u16) {
    match route {
        Route::Canon => SettingId::ALL
            .into_iter()
            .find(|id| {
                // Beer RR is a grouped edit of several graphics keys.
                *id != SettingId::RrRaw
                    && matches!(link(*id), Link::Canon)
                    && id.canon().is_some_and(|canon| {
                        canon.key != table_row.key()
                            && canon.tokens.get(1).is_some_and(|token| !token.is_empty())
                    })
            })
            .map(|everything| (everything, 1))
            .expect("an F10 row saved through the canonical model"),
        Route::Kept if table_row.key() == "perf_overlay" => (SettingId::ReduceMotion, 1),
        Route::Kept => (SettingId::PerfHud, 1),
        Route::Opt if table_row.key() == "upscaler_mode" => (SettingId::TextureDetail, 1),
        Route::Opt => (SettingId::UpscaleQuality, 0),
    }
}

fn overrides_of(document: &VeloDocument) -> Vec<(String, String)> {
    document
        .section_entries("overrides")
        .into_iter()
        .map(|(lookup_key, value)| (lookup_key.to_owned(), format!("{value:?}")))
        .collect()
}

fn save_check(
    folder: &Path,
    lossy: &dyn Fn(String) -> String,
    every_variant: bool,
    keep: &dyn Fn(usize) -> bool,
) -> (Vec<String>, usize) {
    let mut problems = Vec::new();
    let mut saves = 0;
    for (_, table_row) in Row::all().enumerate().filter(|(index, _)| keep(*index)) {
        let variants = table_row.variants();
        let total = if every_variant {
            variants.len()
        } else {
            variants.len().min(1)
        };
        for contents in &variants[..total] {
            let saved_text = format!("{}{OVERRIDES}", table_row.with(contents).to_toml());
            let earlier = VeloDocument::from_file_text(&saved_text);
            let value = earlier
                .canonical_doc()
                .get(table_row.section(), table_row.key())
                .cloned();
            let overrides = overrides_of(&earlier);
            let mut current_state = f10_state(folder, &saved_text);
            for route in [Route::Canon, Route::Kept, Route::Opt] {
                let (identifier, v) = unrelated(table_row, route);
                if matches!(route, Route::Opt) {
                    assert!(
                        apply(&mut current_state, identifier, v).is_ok(),
                        "{identifier:?}"
                    );
                }
                let edit = stage_velo_persist(&mut current_state, identifier, v).expect("staged");
                let mut document = earlier.clone();
                apply_pending_velo_edit(&mut document, edit, false);
                let later = VeloDocument::from_file_text(&lossy(document.to_file_text()));
                saves += 1;
                let retained = later
                    .canonical_doc()
                    .get(table_row.section(), table_row.key())
                    .cloned();
                if retained != value {
                    problems.push(format!(
                        "{}={contents} after an F10 {identifier:?} save: {retained:?}",
                        table_row.location()
                    ));
                }
                if overrides_of(&later) != overrides {
                    problems.push(format!(
                        "{}={contents} [overrides] after an F10 {identifier:?} save: {:?}",
                        table_row.location(),
                        overrides_of(&later)
                    ));
                }
            }
        }
    }
    (problems, saves)
}

#[test]
fn law2_an_unrelated_f10_save_keeps_every_saved_value_and_the_overrides_verbatim() {
    isolated(
        "law2_an_unrelated_f10_save_keeps_every_saved_value_and_the_overrides_verbatim",
        SHARDS,
        |folder, keep| {
            let started = Instant::now();
            let (problems, saves) = save_check(folder, &|contents| contents, true, keep);
            println!(
                "f10 saves: {saves} unrelated saves in {:?}",
                started.elapsed()
            );
            assert!(saves > 1500 / SHARDS, "{saves}");
            assert_eq!(
                problems,
                pinned_for(PINNED_F10_SAVES, keep),
                "{problems:#?}"
            );
        },
    );
}

fn without(contents: &str, section: &str, lookup_key: Option<&str>) -> String {
    let mut document = VeloDoc::parse(contents);
    let keys: Vec<String> = match lookup_key {
        Some(lookup_key) => vec![lookup_key.to_owned()],
        None => document
            .section(section)
            .map(|(lookup_key, _)| lookup_key.to_string())
            .collect(),
    };
    for lookup_key in keys {
        document.remove(section, &lookup_key);
    }
    document.to_toml()
}

#[test]
fn law2_lossy_saves_are_each_caught_as_exactly_their_one_loss() {
    isolated(
        "law2_lossy_saves_are_each_caught_as_exactly_their_one_loss",
        1,
        |folder, _| {
            let frame_rate = row_of("display.frame_rate=");
            let keep = &|index: usize| index % 16 == 0 || index == frame_rate;
            let honest: BTreeSet<String> = save_check(folder, &|contents| contents, false, keep)
                .0
                .into_iter()
                .collect();
            let (eaten, saves) = save_check(
                folder,
                &|contents| without(&contents, "overrides", None),
                false,
                keep,
            );
            let eaten: Vec<String> = eaten
                .into_iter()
                .filter(|text_line| !honest.contains(text_line))
                .collect();
            assert_eq!(
                eaten.len(),
                saves,
                "every save that eats [overrides] is caught once: {eaten:#?}"
            );
            assert!(
                eaten
                    .iter()
                    .all(|text_line| text_line.contains(" [overrides] after ")),
                "{eaten:#?}"
            );
            let (reverted, _) = save_check(
                folder,
                &|contents| without(&contents, "display", Some("frame_rate")),
                false,
                keep,
            );
            let table_rows: BTreeSet<String> = reverted
                .into_iter()
                .filter(|text_line| !honest.contains(text_line))
                .filter_map(|text_line| text_line.split('=').next().map(str::to_owned))
                .collect();
            assert_eq!(
                table_rows,
                BTreeSet::from(["display.frame_rate".to_owned()])
            );
        },
    );
}

#[test]
fn law1_a_sparse_file_behaves_exactly_like_its_dense_defaults() {
    isolated(
        "law1_a_sparse_file_behaves_exactly_like_its_dense_defaults",
        1,
        |folder, _| {
            let dense = observe_all(folder, &dense_defaults().to_toml());
            let mut drift: Vec<String> = changed(&observe_all(folder, ""), &dense)
                .into_iter()
                .map(|lookup_key| format!("sparse file: {lookup_key}"))
                .collect();
            for table_row in Row::all().filter(|row| matches!(row, Row::Setting(_))) {
                let mut left_out = dense_defaults();
                left_out.remove(table_row.section(), table_row.key());
                drift.extend(
                    changed(&observe_all(folder, &left_out.to_toml()), &dense)
                        .into_iter()
                        .map(|lookup_key| {
                            format!("{} left out: {lookup_key}", table_row.location())
                        }),
                );
            }
            assert!(drift.is_empty(), "{drift:#?}");
        },
    );
}
