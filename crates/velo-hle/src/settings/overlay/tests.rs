use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process;
use velo_ingame_ui::Settings;

use velo_game::settings::SETTINGS;
use velo_ingame_ui::settings::value;
use velo_ingame_ui::{HostError, SettingId, When as Takes};

use super::super::{Opt, State, file, store};
use super::{Link, apply, boot_from, fixed, kept_text, link, persist, upscaler_index};

fn scratch(name: &str) -> PathBuf {
    let folder = env::temp_dir().join(format!("velo-overlay-host-{}-{name}", process::id()));
    let _ = fs::remove_dir_all(&folder);
    fs::create_dir_all(&folder).expect("scratch dir");
    folder
}

fn fresh(file_path: PathBuf) -> State {
    let contents = fs::read_to_string(&file_path).unwrap_or_default();
    let file = file::File::parse(&contents);
    let opts = SETTINGS
        .iter()
        .map(|definition| {
            let desired = file
                .entries()
                .find(|item| item.key == definition.key)
                .and_then(|this_value| {
                    definition
                        .choices
                        .iter()
                        .position(|choice| choice.text == this_value.value)
                });
            Opt {
                def: definition,
                wanted: desired,
                running: desired,
                launch_value: None,
                queued: None,
                title: None,
                env: None,
            }
        })
        .collect();
    State {
        path: file_path,
        file,
        opts,
        store: store::Store::default(),
        manager: None,
        live: true,
        applied: false,
    }
}

fn change(
    current_state: &mut State,
    setting_id: SettingId,
    number: u16,
) -> Result<Takes, HostError> {
    let takes = apply(current_state, setting_id, number)?;
    persist(current_state, setting_id, number)?;
    Ok(takes)
}

fn kept(file_path: &Path, name: &str) -> String {
    fs::read_to_string(file_path.with_file_name(name)).unwrap_or_default()
}

fn wanted(current_state: &State, lookup_key: &str) -> Option<&'static str> {
    let this_opts = current_state
        .opts
        .iter()
        .find(|option| option.def.key == lookup_key)
        .expect("option");
    this_opts
        .wanted
        .map(|this_wanted| this_opts.def.choices[this_wanted].text)
}

#[test]
fn restored_advanced_rows_use_the_engine_options_and_full_ranges() {
    use velo_ingame_ui::settings::Rows;

    let mut total = 0;
    for identifier in SettingId::ALL
        .into_iter()
        .filter(|everything| everything.game_key().is_some())
    {
        let Link::Opt {
            key: lookup_key,
            picks,
        } = link(identifier)
        else {
            panic!("{identifier:?} must use the existing game option");
        };
        let definition = SETTINGS
            .iter()
            .find(|definition| definition.key == lookup_key)
            .unwrap();
        let specification = identifier.spec();
        assert!(specification.advanced, "{lookup_key}");
        assert_eq!(
            specification.when,
            super::takes(definition.when),
            "{lookup_key}"
        );
        assert_eq!(picks[0], "", "{lookup_key}");
        assert_eq!(specification.default, 0, "{lookup_key}");
        assert!(
            picks[1..]
                .iter()
                .copied()
                .eq(definition.choices.iter().map(|choice| choice.text)),
            "{lookup_key}"
        );
        assert!(
            Rows::for_tab(specification.home, true)
                .as_slice()
                .contains(&identifier),
            "{lookup_key}"
        );
        assert!(
            !Rows::for_tab(specification.home, false)
                .as_slice()
                .contains(&identifier),
            "{lookup_key}"
        );
        for query in ["hdr", "renodx", "lut", "grade"]
            .into_iter()
            .filter(|_| lookup_key.starts_with("hdr_"))
        {
            assert!(
                Rows::search(query, false).as_slice().contains(&identifier),
                "{lookup_key}: {query}"
            );
        }
        total += 1;
    }
    assert_eq!(total, 27);

    let file_path = scratch("full-hdr-range").join("settings.ini");
    let mut current_state = fresh(file_path.clone());
    let hdrexposure = SettingId::HdrExposure;
    let highest = (hdrexposure.spec().options.len() - 1) as u16;
    assert!(highest > u16::from(u8::MAX));
    assert_eq!(
        change(&mut current_state, hdrexposure, highest),
        Ok(Takes::Now)
    );
    assert_eq!(
        boot_from(&fresh(file_path)).known(hdrexposure),
        Some(highest)
    );
}

#[test]
fn a_change_is_applied_kept_in_the_files_and_read_back_at_the_next_start() {
    let file_path = scratch("round-trip").join("settings.ini");
    let mut fresh_result = fresh(file_path.clone());
    assert_eq!(
        change(&mut fresh_result, SettingId::Refresh, value::FPS_60),
        Ok(Takes::Now)
    );
    assert_eq!(wanted(&fresh_result, "frame_rate"), Some("60"));
    let frame_rate = fresh_result
        .opts
        .iter()
        .find(|option| option.def.key == "frame_rate")
        .expect("frame_rate");
    assert!(
        frame_rate.queued.is_some(),
        "a live block option waits for the manager's update"
    );
    assert_eq!(
        change(&mut fresh_result, SettingId::Hdr, value::ON),
        Ok(Takes::Start)
    );
    assert_eq!(
        change(&mut fresh_result, SettingId::RtQuality, 1),
        Ok(Takes::Start)
    );
    assert_eq!(
        change(&mut fresh_result, SettingId::BootHint, value::OFF),
        Ok(Takes::Now)
    );
    assert_eq!(
        change(&mut fresh_result, SettingId::PerfHud, value::HUD_EXPANDED),
        Ok(Takes::Now)
    );
    assert_eq!(
        velo_gpu::overlay::perf::size(),
        velo_gpu::overlay::perf::Size::Medium
    );

    let ini = kept(&file_path, "settings.ini");
    assert!(
        ini.lines()
            .any(|this_line| this_line.trim() == "frame_rate = 60"),
        "{ini}"
    );
    let menu_file = kept(&file_path, "menu_style.ini");
    for text_line in [
        "hdr = 1",
        "rt_ultra = crisp",
        "overlay_hint = 0",
        "overlay_hud = expanded",
    ] {
        assert!(
            menu_file
                .lines()
                .any(|this_line| this_line.trim() == text_line),
            "{text_line} missing from {menu_file}"
        );
    }

    let following = boot_from(&fresh(file_path));
    assert_eq!(following.get(SettingId::Refresh), value::FPS_60);
    assert_eq!(following.get(SettingId::Hdr), value::ON);
    assert_eq!(following.get(SettingId::RtQuality), 1);
    assert_eq!(following.get(SettingId::BootHint), value::OFF);
    assert_eq!(following.get(SettingId::PerfHud), value::HUD_EXPANDED);
    change(&mut fresh_result, SettingId::PerfHud, value::HUD_COMPACT).unwrap();
    assert_eq!(
        velo_gpu::overlay::perf::size(),
        velo_gpu::overlay::perf::Size::Small
    );
    change(&mut fresh_result, SettingId::PerfHud, value::HUD_OFF).unwrap();
    assert_eq!(
        velo_gpu::overlay::perf::size(),
        velo_gpu::overlay::perf::Size::Off
    );
    assert!(kept(&fresh_result.path, "menu_style.ini").contains("overlay_hud = off"));
    assert_eq!(
        boot_from(&fresh(fresh_result.path.clone())).known(SettingId::PerfHud),
        Some(value::HUD_OFF)
    );
}

#[test]
fn ds_ps5_feel_round_trips_registry_f10_and_startup_environment() {
    use super::super::velo_config::{
        StartupEnv, VeloDocument, build_startup_plan, read_menu_values,
    };
    use velo_settings_core::registry::{Backend, PresetScope, SettingId as CoreId, When, setting};

    let definition = setting(CoreId::DsPs5Feel);
    let dsps5feel = SettingId::DsPs5Feel;
    let canon = dsps5feel.canon().unwrap();
    assert_eq!(
        (definition.section, definition.key, definition.default),
        (canon.section, canon.key, "auto")
    );
    assert_eq!(definition.when, When::Restart);
    assert_eq!(definition.preset_scope, PresetScope::UserPersonal);
    assert_eq!(definition.backend, Backend::Engine("VELO_DS_PS5_FEEL"));
    let file_path = scratch("ds-ps5-feel").join("settings.ini");
    for (index, (token, environment)) in canon
        .tokens
        .iter()
        .zip([None, Some("1"), Some("0")])
        .enumerate()
    {
        let index = u16::try_from(index).unwrap();
        assert!(definition.accepts(token));
        let mut current_state = fresh(file_path.clone());
        let mut document = VeloDocument::from_file_text("");
        assert_eq!(
            apply(&mut current_state, dsps5feel, index),
            Ok(Takes::Start)
        );
        let edit = super::stage_velo_persist(&mut current_state, dsps5feel, index).unwrap();
        super::apply_pending_velo_edit(&mut document, edit, false);

        let reloaded = VeloDocument::from_file_text(&document.to_file_text());
        assert_eq!(
            reloaded.get_str(canon.section, canon.key).as_deref(),
            Some(*token)
        );
        let mut reboot = fresh(file_path.clone());
        for (lookup_key, value) in read_menu_values(&reloaded) {
            store::set_cached_value(&mut reboot, &lookup_key, Some(&value));
        }
        assert_eq!(boot_from(&reboot).known(dsps5feel), Some(index), "{token}");

        let chosen_plan = build_startup_plan(&reloaded, false);
        let variables = chosen_plan.resolve(|_| false);
        let exported = variables.iter().find_map(|variable| match variable {
            StartupEnv::Menu("VELO_DS_PS5_FEEL", value) => Some(value.as_str()),
            _ => None,
        });
        assert_eq!(exported, environment);
        if let Some(value) = environment {
            assert_eq!(
                kept_text(canon.key, Some(Some(value.to_owned())), None).as_deref(),
                Some(*token)
            );
        }
    }
}

#[test]
fn going_back_to_a_default_takes_the_key_out_of_the_menu_file() {
    let file_path = scratch("default").join("settings.ini");
    let mut fresh_result = fresh(file_path.clone());
    change(&mut fresh_result, SettingId::Hdr, value::ON).expect("hdr on");
    change(&mut fresh_result, SettingId::Hdr, value::OFF).expect("hdr off");
    assert!(
        !kept(&file_path, "menu_style.ini").contains("hdr"),
        "{}",
        kept(&file_path, "menu_style.ini")
    );
    assert_eq!(boot_from(&fresh(file_path)).get(SettingId::Hdr), value::OFF);
}

#[test]
fn ray_reconstruction_rides_on_dlss_and_is_refused_without_it() {
    let file_path = scratch("rr").join("settings.ini");
    let mut fresh_result = fresh(file_path.clone());
    change(&mut fresh_result, SettingId::Upscaler, 0).expect("dlss");
    change(&mut fresh_result, SettingId::RayReconstruction, value::ON).expect("rr on");
    assert_eq!(wanted(&fresh_result, "upscaler"), Some("dlss-rr"));
    change(
        &mut fresh_result,
        SettingId::Upscaler,
        value::UPSCALER_DLSS_RR,
    )
    .expect("dlss-rr directly");
    assert_eq!(wanted(&fresh_result, "upscaler"), Some("dlss-rr"));
    let displayed = boot_from(&fresh(file_path.clone()));
    assert_eq!(displayed.get(SettingId::RayReconstruction), value::ON);

    change(&mut fresh_result, SettingId::Upscaler, 1).expect("fsr");
    assert_eq!(wanted(&fresh_result, "upscaler"), Some("fsr"));
    assert_eq!(
        apply(&mut fresh_result, SettingId::RayReconstruction, value::ON),
        Err(HostError::Rejected)
    );
    assert_eq!(
        wanted(&fresh_result, "upscaler"),
        Some("fsr"),
        "a refused change leaves the option as it was"
    );
    let displayed = boot_from(&fresh(file_path));
    assert_eq!(displayed.get(SettingId::RayReconstruction), value::OFF);
}

#[test]
fn an_option_the_environment_fixes_is_refused_and_left_alone() {
    let file_path = scratch("env").join("settings.ini");
    let mut fresh_result = fresh(file_path.clone());
    fresh_result.store.lock_policy.benchmark = true;
    let position_result = fresh_result
        .opts
        .iter()
        .position(|option| option.def.key == "frame_rate")
        .expect("frame_rate");
    fresh_result.opts[position_result].env = Some(("120".to_owned(), 120.0));
    assert_eq!(
        apply(&mut fresh_result, SettingId::Refresh, 1),
        Err(HostError::Rejected)
    );
    assert_eq!(fresh_result.opts[position_result].wanted, None);
    assert!(
        !file_path.exists(),
        "nothing is written for a refused change"
    );
    assert_eq!(
        boot_from(&fresh_result).get(SettingId::Refresh),
        value::FPS_120,
        "the overlay shows what the environment set"
    );
}

#[test]
fn an_out_of_range_value_is_refused_and_a_failed_write_is_reported() {
    let file_path = scratch("errors").join("settings.ini");
    let mut fresh_result = fresh(file_path);
    assert_eq!(
        apply(&mut fresh_result, SettingId::DlssPreset, 5),
        Err(HostError::Rejected)
    );
    assert_eq!(
        apply(&mut fresh_result, SettingId::FrameGen, 9),
        Err(HostError::Rejected)
    );
    assert_eq!(
        apply(&mut fresh_result, SettingId::Hdr, 7),
        Err(HostError::Rejected)
    );

    let mut lost = fresh(scratch("errors-lost").join("gone").join("settings.ini"));
    assert_eq!(apply(&mut lost, SettingId::Refresh, 1), Ok(Takes::Now));
    assert_eq!(
        persist(&mut lost, SettingId::Refresh, 1),
        Err(HostError::Io)
    );
    assert_eq!(
        persist(&mut lost, SettingId::Hdr, value::ON),
        Err(HostError::Io)
    );
}

#[test]
fn the_streamline_row_keeps_fg_backend_and_leaves_the_frame_generator_alone() {
    const AUTO: u16 = 0;
    const STREAMLINE: u16 = 2;
    const NGX: u16 = 3;
    let file_path = scratch("streamline").join("settings.ini");
    let mut fresh_result = fresh(file_path.clone());
    assert_eq!(
        change(&mut fresh_result, SettingId::StreamlineFg, STREAMLINE),
        Ok(Takes::Start)
    );
    assert!(
        kept(&file_path, "menu_style.ini")
            .lines()
            .any(|text_line| text_line.trim() == "fg_backend = streamline")
    );
    assert_eq!(
        wanted(&fresh_result, "frame_generator"),
        None,
        "the frame generator is never written"
    );
    assert_eq!(
        boot_from(&fresh(file_path.clone())).known(SettingId::StreamlineFg),
        Some(STREAMLINE)
    );

    assert_eq!(
        change(&mut fresh_result, SettingId::StreamlineFg, AUTO),
        Ok(Takes::Start)
    );
    assert!(!kept(&file_path, "menu_style.ini").contains("fg_backend"));
    assert_eq!(wanted(&fresh_result, "frame_generator"), None);
    assert_eq!(
        boot_from(&fresh(file_path.clone())).known(SettingId::StreamlineFg),
        Some(AUTO)
    );

    store::write_value(&mut fresh_result, "fg_backend", Some("ngx")).expect("ngx");
    assert_eq!(
        boot_from(&fresh(file_path)).known(SettingId::StreamlineFg),
        Some(NGX),
        "explicit NGX maps to NVIDIA NGX"
    );
}

#[test]
fn values_the_sheet_cannot_show_stay_custom_and_layer_defaults_show_at_boot() {
    let file_path = scratch("boot").join("settings.ini");
    fs::write(
        &file_path,
        "frame_rate = 90\nupscaler_mode = ultra performance\n",
    )
    .expect("settings.ini");
    let boot = boot_from(&fresh(file_path));
    assert_eq!(
        boot.known(SettingId::Refresh),
        None,
        "90 FPS has no row and is kept as is"
    );
    assert_eq!(
        boot.known(SettingId::UpscaleQuality),
        Some(5),
        "ultra performance has its own row choice"
    );
    let uq_path = scratch("boot-uq").join("settings.ini");
    fs::write(&uq_path, "upscaler_mode = ultra quality\n").expect("settings.ini");
    let uq_boot = boot_from(&fresh(uq_path));
    assert_eq!(
        uq_boot.known(SettingId::UpscaleQuality),
        Some(3),
        "ultra quality maps to F10 Ultra Quality instead of downgrading"
    );
    assert_eq!(
        boot.label(SettingId::Refresh),
        velo_ingame_ui::settings::CUSTOM
    );

    let empty = boot_from(&fresh(scratch("boot-empty").join("settings.ini")));
    assert_eq!(
        empty.known(SettingId::FrameGen),
        Some(0),
        "frame generation starts off"
    );
    assert_eq!(
        empty.known(SettingId::UpscaleQuality),
        Some(0),
        "the upscaler starts at performance"
    );
    assert_eq!(empty.known(SettingId::RayReconstruction), Some(value::OFF));
}

#[test]
fn unset_hud_starts_compact_unless_a_counter_size_was_selected() {
    use super::inherited_hud;
    assert_eq!(inherited_hud(None), value::HUD_COMPACT);
    for (s, chosen_mode) in [
        ("0", value::HUD_OFF),
        ("off", value::HUD_OFF),
        ("mini", value::HUD_COMPACT),
        ("small", value::HUD_COMPACT),
        ("compact", value::HUD_COMPACT),
        ("1", value::HUD_EXPANDED),
        ("medium", value::HUD_EXPANDED),
        ("expanded", value::HUD_EXPANDED),
        ("detail", value::HUD_EXPANDED),
        ("detailed", value::HUD_EXPANDED),
        ("full", value::HUD_EXPANDED),
    ] {
        assert_eq!(inherited_hud(Some(s)), chosen_mode, "{s:?}");
    }
}

#[test]
fn every_frame_generation_multiplier_has_a_quick_row_and_is_kept() {
    for (table_row, contents) in ["off", "2x", "3x", "4x", "5x", "6x"]
        .into_iter()
        .enumerate()
    {
        let displayed = u16::try_from(table_row).expect("row");
        let file_path = scratch(&format!("fg-boot-{contents}")).join("settings.ini");
        fs::write(&file_path, format!("frame_generation = {contents}\n")).expect("settings.ini");
        assert_eq!(
            boot_from(&fresh(file_path)).known(SettingId::FrameGen),
            Some(displayed),
            "{contents}"
        );

        let file_path = scratch(&format!("fg-pick-{contents}")).join("settings.ini");
        let mut fresh_result = fresh(file_path.clone());
        change(&mut fresh_result, SettingId::FrameGen, displayed).expect("frame generation row");
        assert_eq!(
            wanted(&fresh_result, "frame_generation"),
            Some(contents),
            "{contents}"
        );
        assert_eq!(
            boot_from(&fresh(file_path)).known(SettingId::FrameGen),
            Some(displayed),
            "{contents}"
        );
    }
}

#[test]
fn thirty_and_240_fps_have_rows_and_unlisted_caps_stay_custom() {
    for (contents, displayed) in [
        ("frame_rate = 30", Some(value::FPS_30)),
        ("frame_rate = 40", Some(value::FPS_40)),
        ("frame_rate = 90", None),
        ("frame_rate = 240", Some(value::FPS_240)),
    ] {
        let file_path = scratch("caps").join("settings.ini");
        fs::write(&file_path, contents).expect("settings.ini");
        assert_eq!(
            boot_from(&fresh(file_path)).known(SettingId::Refresh),
            displayed,
            "{contents}"
        );
    }
    let file_path = scratch("caps-30").join("settings.ini");
    let mut fresh_result = fresh(file_path.clone());
    assert_eq!(
        change(&mut fresh_result, SettingId::Refresh, value::FPS_30),
        Ok(Takes::Now)
    );
    assert!(
        kept(&file_path, "settings.ini")
            .lines()
            .any(|text_line| text_line.trim() == "frame_rate = 30")
    );
}

#[test]
fn sl_in_the_environment_reads_as_streamline_and_a_saved_sl_stays_custom() {
    for environment in [" sl ", "SL", "streamline"] {
        let retained = kept_text(
            "fg_backend",
            Some(Some(environment.to_owned())),
            Some("ngx".to_owned()),
        );
        assert_eq!(
            retained.as_deref(),
            Some("streamline"),
            "VELO_FG_BACKEND={environment:?} starts Streamline"
        );
    }
    assert_eq!(
        kept_text("fg_backend", None, Some("sl".to_owned())).as_deref(),
        Some("sl")
    );
    assert_eq!(
        kept_text("controls", Some(Some("sl".to_owned())), None).as_deref(),
        Some("sl")
    );

    let file_path = scratch("sl").join("settings.ini");
    let mut fresh_result = fresh(file_path.clone());
    for (stored, displayed) in [
        ("sl", None),
        ("SL", None),
        ("streamline", Some(2)),
        ("ngx", Some(3)),
    ] {
        store::write_value(&mut fresh_result, "fg_backend", Some(stored)).expect("fg_backend");
        let boot = boot_from(&fresh(file_path.clone()));
        assert_eq!(
            boot.known(SettingId::StreamlineFg),
            displayed,
            "a saved {stored:?} shows what the launcher starts"
        );
    }
}

fn pad_chord_with_env(value: &str) -> (Settings, bool, Result<Takes, HostError>) {
    const VAR: &str = "VELO_OVERLAY_PAD_CHORD";
    let mut fresh_result = fresh(scratch("pad-chord-env").join("settings.ini"));
    unsafe { env::set_var(VAR, value) };
    fresh_result.store.lock_policy.launch = true;
    let visited = (
        boot_from(&fresh_result),
        fixed(&fresh_result, SettingId::PadChord),
        apply(&mut fresh_result, SettingId::PadChord, value::ON),
    );
    unsafe { env::remove_var(VAR) };
    visited
}

#[test]
fn the_pad_chord_starts_on_round_trips_live_and_the_environment_overrides_it() {
    let file_path = scratch("pad-chord").join("settings.ini");
    let mut fresh_result = fresh(file_path.clone());
    assert_eq!(
        boot_from(&fresh_result).known(SettingId::PadChord),
        Some(value::ON),
        "Start and Select open the quick panel by default"
    );
    assert!(!fixed(&fresh_result, SettingId::PadChord));

    assert_eq!(
        change(&mut fresh_result, SettingId::PadChord, value::ON),
        Ok(Takes::Now),
        "the chord turns on without a restart"
    );
    let menu_file = kept(&file_path, "menu_style.ini");
    assert!(
        menu_file
            .lines()
            .any(|text_line| text_line.trim() == "overlay_pad_chord = 1"),
        "{menu_file}"
    );
    assert_eq!(
        boot_from(&fresh(file_path.clone())).known(SettingId::PadChord),
        Some(value::ON)
    );

    assert_eq!(
        change(&mut fresh_result, SettingId::PadChord, value::OFF),
        Ok(Takes::Now)
    );
    assert!(kept(&file_path, "menu_style.ini").contains("overlay_pad_chord = 0"));
    assert_eq!(
        boot_from(&fresh(file_path)).known(SettingId::PadChord),
        Some(value::OFF)
    );

    for (environment, displayed) in [
        ("1", Some(value::ON)),
        (" 1 ", Some(value::ON)),
        ("0", Some(value::OFF)),
        (" 0 ", Some(value::OFF)),
    ] {
        let (boot, fixed, applied) = pad_chord_with_env(environment);
        assert_eq!(
            boot.known(SettingId::PadChord),
            displayed,
            "VELO_OVERLAY_PAD_CHORD={environment:?}"
        );
        assert!(
            fixed,
            "VELO_OVERLAY_PAD_CHORD={environment:?} fixes the row"
        );
        assert_eq!(
            applied,
            Err(HostError::Rejected),
            "the sheet cannot override VELO_OVERLAY_PAD_CHORD={environment:?}"
        );
    }
    let (boot, _, _) = pad_chord_with_env("yes");
    assert_eq!(
        boot.known(SettingId::PadChord),
        None,
        "an unknown value reads Custom"
    );
    assert!(!boot.is_on(SettingId::PadChord), "and leaves the chord off");
}

#[test]
fn rows_the_environment_fixes_are_reported_fixed() {
    let mut fresh_result = fresh(scratch("fixed").join("settings.ini"));
    fresh_result.store.lock_policy.benchmark = true;
    for identifier in [
        SettingId::Refresh,
        SettingId::Upscaler,
        SettingId::RayReconstruction,
    ] {
        assert!(!fixed(&fresh_result, identifier), "{identifier:?}");
    }
    for lookup_key in ["frame_rate", "upscaler"] {
        let position_result = fresh_result
            .opts
            .iter()
            .position(|option| option.def.key == lookup_key)
            .expect("option");
        fresh_result.opts[position_result].env = Some(("1".to_owned(), 1.0));
    }
    for identifier in [
        SettingId::Refresh,
        SettingId::Upscaler,
        SettingId::RayReconstruction,
    ] {
        assert!(fixed(&fresh_result, identifier), "{identifier:?}");
    }
}

#[test]
fn dlss_auto_and_all_four_presets_round_trip_through_menu_style() {
    let file_path = scratch("dlss-preset").join("settings.ini");
    let mut fresh_result = fresh(file_path.clone());
    let dlsspreset = SettingId::DlssPreset;
    assert_eq!(boot_from(&fresh_result).label(dlsspreset), "Auto");

    for (index, preset) in ["j", "k", "l", "m"].into_iter().enumerate() {
        let v = index as u16 + 1;
        assert_eq!(change(&mut fresh_result, dlsspreset, v), Ok(Takes::Reset));
        let menu_file = kept(&file_path, "menu_style.ini");
        assert!(
            menu_file
                .lines()
                .any(|text_line| text_line.trim() == format!("dlss_preset = {preset}")),
            "{menu_file}"
        );
        assert_eq!(
            boot_from(&fresh(file_path.clone())).known(dlsspreset),
            Some(v)
        );
    }

    assert_eq!(change(&mut fresh_result, dlsspreset, 0), Ok(Takes::Reset));
    assert!(!kept(&file_path, "menu_style.ini").contains("dlss_preset"));
    assert_eq!(
        boot_from(&fresh(file_path.clone())).label(dlsspreset),
        "Auto"
    );

    for (raw_value, displayed) in [
        ("default", "Auto"),
        ("", "Auto"),
        (" K ", "Preset K"),
        ("11", "Preset K"),
        ("12", "Preset L"),
        ("10", "Preset J"),
        ("M", "Preset M"),
        ("13", "Preset M"),
    ] {
        fs::write(
            file_path.with_file_name("menu_style.ini"),
            format!("dlss_preset = {raw_value}\n"),
        )
        .unwrap();
        assert_eq!(
            boot_from(&fresh(file_path.clone())).label(dlsspreset),
            displayed,
            "{raw_value:?}"
        );
    }
}

#[test]
fn an_unset_upscaler_shows_the_effective_backend_and_a_configured_choice_stays_editable() {
    use velo_gpu::dlss;
    assert_eq!(upscaler_index(dlss::DLSS), Some(value::UPSCALER_DLSS));
    assert_eq!(upscaler_index(dlss::DLSS_RR), Some(value::UPSCALER_DLSS_RR));
    assert_eq!(upscaler_index(dlss::FSR), Some(1));
    assert_eq!(upscaler_index(dlss::XESS), Some(2));
    assert_eq!(upscaler_index(dlss::OWN), Some(3));
    assert_eq!(
        upscaler_index(dlss::DITTO),
        Some(5),
        "DittoSR has its own row"
    );

    let fresh_result = fresh(scratch("fallback").join("settings.ini"));
    let effective = upscaler_index(dlss::effective_upscaler());
    assert_eq!(
        boot_from(&fresh_result).known(SettingId::Upscaler),
        effective
    );
    assert_ne!(
        effective,
        Some(value::UPSCALER_DLSS),
        "with no DLSS runtime an unset upscaler is not shown as DLSS"
    );
    let file_path = scratch("fallback-dlss").join("settings.ini");
    fs::write(&file_path, "upscaler = dlss\n").expect("settings.ini");
    assert_eq!(
        boot_from(&fresh(file_path)).known(SettingId::Upscaler),
        Some(value::UPSCALER_DLSS),
        "the editable row retains the requested value"
    );
}

#[test]
fn a_pending_upscaler_choice_survives_reopening_until_it_is_taken_back() {
    assert!(
        !velo_gpu::dlss::live(),
        "with no frame reset hook the upscaler waits for the next start"
    );
    let mut fresh_result = fresh(scratch("pending-upscaler").join("settings.ini"));
    let running = boot_from(&fresh_result).known(SettingId::Upscaler);
    assert_eq!(
        running,
        upscaler_index(velo_gpu::dlss::effective_upscaler())
    );
    let fsr = upscaler_index(velo_gpu::dlss::FSR).expect("fsr row");
    assert_ne!(running, Some(fsr));
    assert_eq!(
        change(&mut fresh_result, SettingId::Upscaler, fsr),
        Ok(Takes::Start)
    );
    assert_eq!(
        boot_from(&fresh_result).known(SettingId::Upscaler),
        Some(fsr),
        "reopening shows the choice waiting for the restart"
    );
    assert_eq!(
        boot_from(&fresh_result).known(SettingId::Upscaler),
        Some(fsr),
        "and again on the next reopen"
    );
    change(
        &mut fresh_result,
        SettingId::Upscaler,
        running.expect("the running upscaler has a row"),
    )
    .expect("revert");
    assert_eq!(
        boot_from(&fresh_result).known(SettingId::Upscaler),
        running,
        "taking it back shows what runs"
    );
}

#[test]
fn texture_detail_motion_blur_and_the_rr_mode_round_trip_through_settings_ini() {
    let file_path = scratch("quick-new").join("settings.ini");
    let mut fresh_result = fresh(file_path.clone());
    let fresh_boot = boot_from(&fresh_result);
    assert_eq!(
        fresh_boot.get(SettingId::RrMode),
        0,
        "an unset rr_mode reads as Auto"
    );
    assert_eq!(
        fresh_boot.known(SettingId::RrMode),
        Some(0),
        "an unset rr_mode is a known Auto"
    );
    assert_eq!(fresh_boot.label(SettingId::RrMode), "Auto");
    assert_eq!(
        change(&mut fresh_result, SettingId::TextureDetail, 2),
        Ok(Takes::Now)
    );
    assert_eq!(
        change(&mut fresh_result, SettingId::MotionBlur, 6),
        Ok(Takes::Reset)
    );
    let rr_takes = if velo_gpu::dlss::live() {
        Takes::Reset
    } else {
        Takes::Start
    };
    assert_eq!(
        change(&mut fresh_result, SettingId::RrMode, 3),
        Ok(rr_takes),
        "a frame reset where DLSS is live, else the next start"
    );
    assert_eq!(
        wanted(&fresh_result, "texture_detail"),
        Some("2 levels down")
    );
    assert_eq!(wanted(&fresh_result, "motion_blur"), Some("on"));
    assert_eq!(wanted(&fresh_result, "rr_mode"), Some("balanced"));

    let ini = kept(&file_path, "settings.ini");
    for text_line in [
        "texture_detail = 2 levels down",
        "motion_blur = on",
        "motion_blur_scale = 2",
        "rr_mode = balanced",
    ] {
        assert!(
            ini.lines().any(|this_line| this_line.trim() == text_line),
            "{text_line} missing from {ini}"
        );
    }
    let following = boot_from(&fresh(file_path.clone()));
    assert_eq!(following.get(SettingId::TextureDetail), 2);
    assert_eq!(following.label(SettingId::MotionBlur), "200%");
    assert_eq!(following.get(SettingId::RrMode), 3);

    let mut fresh_result = fresh(file_path.clone());
    assert_eq!(
        change(&mut fresh_result, SettingId::RrMode, 0),
        Ok(rr_takes)
    );
    assert_eq!(
        wanted(&fresh_result, "rr_mode"),
        None,
        "Auto leaves rr_mode to follow the upscaler"
    );
    let ini = kept(&file_path, "settings.ini");
    assert!(
        ini.lines()
            .any(|this_line| this_line.trim() == "rr_mode = default"),
        "{ini}"
    );
    let reloaded = boot_from(&fresh(file_path));
    assert_eq!(
        reloaded.known(SettingId::RrMode),
        Some(0),
        "Auto stays known after a reload"
    );
    assert_eq!(reloaded.label(SettingId::RrMode), "Auto");
    assert_eq!(
        apply(&mut fresh_result, SettingId::TextureDetail, 3),
        Err(HostError::Rejected)
    );
    assert_eq!(
        apply(&mut fresh_result, SettingId::RrMode, 6),
        Err(HostError::Rejected)
    );
}

#[test]
fn texture_detail_and_the_rr_mode_fixed_by_the_environment_are_refused() {
    let file_path = scratch("quick-env").join("settings.ini");
    let mut fresh_result = fresh(file_path.clone());
    fresh_result.store.lock_policy.benchmark = true;
    for (lookup_key, identifier, environment, v) in [
        ("texture_detail", SettingId::TextureDetail, ("1", 1.0), 2),
        ("rr_mode", SettingId::RrMode, ("0.5", 0.5), 1),
    ] {
        let position_result = fresh_result
            .opts
            .iter()
            .position(|option| option.def.key == lookup_key)
            .expect("option");
        assert_eq!(
            fresh_result.opts[position_result].def.env,
            Some(if lookup_key == "rr_mode" {
                "VELO_DLSS_RR_SCALE"
            } else {
                "VELO_TEXTURE_DETAIL"
            })
        );
        fresh_result.opts[position_result].env = Some((environment.0.to_owned(), environment.1));
        assert!(
            fixed(&fresh_result, identifier),
            "{identifier:?} shows locked"
        );
        assert_eq!(
            apply(&mut fresh_result, identifier, v),
            Err(HostError::Rejected),
            "{identifier:?}"
        );
        assert_eq!(
            fresh_result.opts[position_result].wanted, None,
            "{identifier:?} left alone"
        );
    }
    assert!(
        !file_path.exists(),
        "nothing is written for a refused change"
    );
    let displayed = boot_from(&fresh_result);
    assert_eq!(
        displayed.get(SettingId::TextureDetail),
        1,
        "the overlay shows what VELO_TEXTURE_DETAIL set"
    );
    assert_eq!(
        displayed.get(SettingId::RrMode),
        4,
        "the overlay shows what VELO_DLSS_RR_SCALE set"
    );
}

#[test]
fn motion_blur_preserves_strength_when_off_and_replaces_a_seeded_scale() {
    let file_path = scratch("motion-blur-strength").join("settings.ini");
    fs::write(&file_path, "motion_blur = on\n").unwrap();
    let mut fresh_result = fresh(file_path.clone());
    let motionblur = SettingId::MotionBlur;
    assert_eq!(
        boot_from(&fresh_result).label(motionblur),
        "100%",
        "legacy On has the standard strength"
    );

    assert_eq!(change(&mut fresh_result, motionblur, 5), Ok(Takes::Reset));
    assert_eq!(
        change(&mut fresh_result, motionblur, value::OFF),
        Ok(Takes::Reset)
    );
    let mut fresh_result = fresh(file_path.clone());
    assert_eq!(boot_from(&fresh_result).label(motionblur), "Off");
    assert_eq!(wanted(&fresh_result, "motion_blur_scale"), Some("1.5"));

    let factor = fresh_result
        .opts
        .iter_mut()
        .find(|option| option.def.key == "motion_blur_scale")
        .unwrap();
    factor.env = Some(("0.50".to_owned(), 0.5));
    assert!(!fixed(&fresh_result, motionblur));
    assert_eq!(apply(&mut fresh_result, motionblur, 1), Ok(Takes::Reset));
    assert_eq!(wanted(&fresh_result, "motion_blur"), Some("on"));
    assert_eq!(wanted(&fresh_result, "motion_blur_scale"), Some("0.25"));
}

#[test]
fn hdr_peak_offers_100_nit_steps_and_keeps_a_custom_peak_until_the_row_is_moved() {
    let Link::Opt {
        key: lookup_key,
        picks,
    } = link(SettingId::HdrPeak)
    else {
        panic!("the HDR peak row is a settings option")
    };
    let stops: Vec<String> = (4..=100)
        .map(|hundreds| (hundreds * 100).to_string())
        .chain(["display".to_owned()])
        .collect();
    assert_eq!(picks.to_vec(), stops);
    let definition = SETTINGS
        .iter()
        .find(|setting| setting.key == lookup_key)
        .expect("hdr_peak_nits");
    let labels = SettingId::HdrPeak.spec().options;
    assert_eq!(labels.len(), picks.len());
    for (pick, label) in picks.iter().zip(labels) {
        assert!(
            definition
                .choices
                .iter()
                .any(|this_choice| this_choice.text == *pick),
            "{pick} is a settings choice"
        );
        let expected = if *pick == "display" {
            "Display".to_owned()
        } else {
            format!("{pick} nits")
        };
        assert_eq!(*label, expected);
    }
    assert_eq!(
        labels[usize::from(SettingId::HdrPeak.spec().default)],
        "Display"
    );

    let file_path = scratch("hdr-peak-1300").join("settings.ini");
    fs::write(&file_path, "hdr_peak_nits = 1300\n").expect("settings.ini");
    assert_eq!(
        boot_from(&fresh(file_path)).known(SettingId::HdrPeak),
        Some(9)
    );

    let file_path = scratch("hdr-peak-custom").join("settings.ini");
    fs::write(&file_path, "hdr_peak_nits = 1350\n").expect("settings.ini");
    let mut fresh_result = fresh(file_path.clone());
    assert_eq!(
        boot_from(&fresh_result).known(SettingId::HdrPeak),
        None,
        "1350 stays custom instead of snapping"
    );
    assert_eq!(
        super::custom_label(&fresh_result, SettingId::HdrPeak)
            .map(|item| item.as_str().to_owned())
            .as_deref(),
        Some("1350 nits")
    );
    assert_eq!(
        change(&mut fresh_result, SettingId::Refresh, value::FPS_60),
        Ok(Takes::Now)
    );
    assert!(
        kept(&file_path, "settings.ini")
            .lines()
            .any(|text_line| text_line.trim() == "hdr_peak_nits = 1350")
    );
    assert_eq!(
        change(&mut fresh_result, SettingId::HdrPeak, 8),
        Ok(Takes::Now)
    );
    let contents = kept(&file_path, "settings.ini");
    assert!(
        contents
            .lines()
            .any(|text_line| text_line.trim() == "hdr_peak_nits = 1200"),
        "{contents}"
    );
    assert!(!contents.contains("1350"));
}

#[test]
fn launcher_values_outside_the_old_lists_still_seed_their_rows() {
    use super::super::velo_config::{VeloDocument, set_game_setting, set_menu_value};
    use super::shown;
    let mut document = VeloDocument::new();
    set_menu_value(&mut document, "preset", Some("classic"));
    set_menu_value(&mut document, "dlss_preset", Some("j"));
    set_game_setting(&mut document, "hdr_peak_nits", "1500");
    let file_path = scratch("launcher-only-values").join("settings.ini");
    let current_state = reloaded(&file_path, &document.serialize());
    for (identifier, expected) in [
        (SettingId::ControlPreset, 2),
        (SettingId::DlssPreset, 1),
        (SettingId::HdrPeak, 11),
    ] {
        assert_eq!(
            shown(&current_state, identifier),
            Some(expected),
            "{identifier:?}"
        );
    }
    assert_eq!(
        boot_from(&current_state).known(SettingId::HdrPeak),
        Some(11)
    );
    for (peak, stop) in [
        ("1525", None),
        ("4100", Some(37)),
        ("10000", Some(96)),
        ("150", None),
    ] {
        let file_path = scratch("hdr-peak-off-grid").join("settings.ini");
        fs::write(&file_path, format!("hdr_peak_nits = {peak}\n")).expect("settings.ini");
        let fresh_result = fresh(file_path);
        assert_eq!(shown(&fresh_result, SettingId::HdrPeak), stop, "{peak}");
        if stop.is_none() {
            assert_eq!(
                super::custom_label(&fresh_result, SettingId::HdrPeak)
                    .map(|item| item.as_str().to_owned()),
                Some(format!("{peak} nits")),
                "{peak}"
            );
        }
    }
}

#[test]
fn experimental_frame_warp_and_dlss5_persist_in_menu_style_and_normalize_env_aliases() {
    let file_path = scratch("exp-warp-nr").join("settings.ini");
    let mut fresh_result = fresh(file_path.clone());
    assert_eq!(
        boot_from(&fresh_result).get(SettingId::FrameWarp),
        value::OFF
    );
    assert_eq!(boot_from(&fresh_result).get(SettingId::DlssNr), value::OFF);

    assert_eq!(
        change(&mut fresh_result, SettingId::FrameWarp, value::ON),
        Ok(Takes::Start)
    );
    assert_eq!(
        change(&mut fresh_result, SettingId::DlssNr, value::ON),
        Ok(Takes::Start)
    );
    let menu_file = kept(&file_path, "menu_style.ini");
    assert!(
        menu_file
            .lines()
            .any(|text_line| text_line.trim() == "frame_warp = on"),
        "{menu_file}"
    );
    assert!(
        menu_file
            .lines()
            .any(|text_line| text_line.trim() == "dlss_nr = 1"),
        "{menu_file}"
    );
    let reloaded = boot_from(&fresh(file_path.clone()));
    assert_eq!(reloaded.get(SettingId::FrameWarp), value::ON);
    assert_eq!(reloaded.get(SettingId::DlssNr), value::ON);

    assert_eq!(
        change(&mut fresh_result, SettingId::FrameWarp, value::OFF),
        Ok(Takes::Start)
    );
    assert_eq!(
        change(&mut fresh_result, SettingId::DlssNr, value::OFF),
        Ok(Takes::Start)
    );
    let cleared = kept(&file_path, "menu_style.ini");
    assert!(!cleared.contains("frame_warp"), "{cleared}");
    assert!(!cleared.contains("dlss_nr"), "{cleared}");

    for alias in ["1", "on", "true", "native", "ngx"] {
        assert_eq!(
            kept_text("frame_warp", Some(Some(alias.to_owned())), None).as_deref(),
            Some("on"),
            "{alias}"
        );
    }
    for alias in ["0", "off", "false"] {
        assert_eq!(
            kept_text("frame_warp", Some(Some(alias.to_owned())), None).as_deref(),
            Some(""),
            "{alias}"
        );
    }
    for alias in ["1", "on", "true"] {
        assert_eq!(
            kept_text("dlss_nr", Some(Some(alias.to_owned())), None).as_deref(),
            Some("1"),
            "{alias}"
        );
    }
    for alias in ["0", "off", "false"] {
        assert_eq!(
            kept_text("dlss_nr", Some(Some(alias.to_owned())), None).as_deref(),
            Some(""),
            "{alias}"
        );
    }
}

#[test]
fn dlss5_stays_off_the_quick_panel_while_its_kept_setting_still_round_trips() {
    use velo_ingame_ui::settings::{Rows, Tab};
    for tab in Tab::ALL {
        for advanced in [false, true] {
            assert!(
                !Rows::for_tab(tab, advanced)
                    .as_slice()
                    .contains(&SettingId::DlssNr),
                "{tab:?} {advanced}"
            );
        }
    }
    let file_path = scratch("dlss5-unlisted").join("settings.ini");
    let mut fresh_result = fresh(file_path.clone());
    assert_eq!(
        change(&mut fresh_result, SettingId::DlssNr, value::ON),
        Ok(Takes::Start)
    );
    assert!(
        kept(&file_path, "menu_style.ini")
            .lines()
            .any(|text_line| text_line.trim() == "dlss_nr = 1")
    );
    assert_eq!(
        boot_from(&fresh(file_path)).get(SettingId::DlssNr),
        value::ON
    );
}

#[test]
fn v070_2560x1080_preset_m_dlss_rr_paper_white_and_velo_unlock_semantics() {
    // 1. 2560x1080 is in the supported resolution whitelist.
    let resource = SETTINGS
        .iter()
        .find(|setting| setting.key == "resolution")
        .expect("resolution setting");
    assert!(
        resource
            .choices
            .iter()
            .any(|choice| choice.text == "2560x1080"),
        "2560x1080 missing from SETTINGS"
    );

    // 2. frame_generator = skodar requires a restart via when_for_choice.
    let fg = SETTINGS
        .iter()
        .find(|setting| setting.key == "frame_generator")
        .expect("frame_generator");
    assert!(matches!(
        fg.when_for_choice("skodar"),
        velo_game::settings::When::Start(_)
    ));

    // 3. DLSS Preset M stays explicit in both saved and override values.
    let file_path = scratch("v070-preset-m").join("settings.ini");
    let mut fresh_result = fresh(file_path.clone());
    assert_eq!(
        change(&mut fresh_result, SettingId::DlssPreset, 4),
        Ok(Takes::Reset)
    );
    assert_eq!(
        kept_text("dlss_preset", Some(Some("m".to_owned())), None).as_deref(),
        Some("m")
    );
    assert_eq!(
        kept_text("dlss_preset", None, Some("m".to_owned())).as_deref(),
        Some("m")
    );
    assert_eq!(
        boot_from(&fresh_result).label(SettingId::DlssPreset),
        "Preset M"
    );

    // 4. DLSS RR is selectable via Upscaler and reads back as UPSCALER_DLSS_RR.
    assert_eq!(
        change(
            &mut fresh_result,
            SettingId::Upscaler,
            value::UPSCALER_DLSS_RR
        ),
        Ok(Takes::Start)
    );
    assert_eq!(wanted(&fresh_result, "upscaler"), Some("dlss-rr"));
    assert_eq!(
        boot_from(&fresh_result).get(SettingId::Upscaler),
        value::UPSCALER_DLSS_RR
    );

    // 5. HDR Paper White (`hdr_game_nits`) persists and reads back cleanly.
    assert_eq!(
        change(&mut fresh_result, SettingId::HdrPaperWhite, 3),
        Ok(Takes::Now)
    );
    assert_eq!(wanted(&fresh_result, "hdr_game_nits"), Some("150"));
    assert_eq!(boot_from(&fresh_result).get(SettingId::HdrPaperWhite), 3);
    assert!(
        fs::read_to_string(&file_path)
            .unwrap_or_default()
            .contains("hdr_game_nits = 150"),
        "hdr_game_nits persisted to settings file"
    );

    // 6. Normal velo.toml startup env marked via set_by_menu leaves F10 UNLOCKED;
    //    only un-marked shell / [overrides] env locks F10.
    let variable_name = "VELO_DLSS_PRESET";
    unsafe { env::set_var(variable_name, "m") };
    crate::settings::set_by_menu(variable_name);
    assert!(
        !fixed(&fresh_result, SettingId::DlssPreset),
        "set_by_menu var must remain unlocked in F10"
    );
    unsafe { env::remove_var(variable_name) };
}

fn reloaded(file_path: &Path, contents: &str) -> State {
    use super::super::velo_config::{VeloDocument, read_game_settings, read_menu_values};
    use super::pick_of;
    let reloaded = VeloDocument::parse(contents);
    let values = read_menu_values(&reloaded);
    let ini: String = values
        .iter()
        .filter(|(_, value)| !value.is_empty())
        .map(|(lookup_key, value)| format!("{lookup_key} = {value}\n"))
        .collect();
    fs::write(file_path.with_file_name("menu_style.ini"), ini).unwrap();
    let mut current_state = fresh(file_path.to_path_buf());
    for (lookup_key, contents) in read_game_settings(&reloaded) {
        let index = current_state
            .opts
            .iter()
            .position(|option| option.def.key == lookup_key)
            .unwrap();
        current_state.opts[index].wanted = pick_of(&current_state, index, Some(&contents))
            .unwrap_or_else(|_| {
                panic!("{lookup_key} holds an invalid choice: {contents}");
            });
    }
    current_state
}

#[test]
fn a_sparse_unified_file_shows_quality_and_saved_modes_show_their_rows() {
    for (lmb, table_row) in [
        ("", 2),
        ("[graphics]\nupscaler = \"dlss\"\n", 2),
        ("[graphics]\nupscaler_mode = \"perf\"\n", 0),
        ("[graphics]\nupscaler_mode = \"ultra-quality\"\n", 3),
    ] {
        let current_state = reloaded(&scratch("sparse-upscale-quality").join("settings.ini"), lmb);
        assert_eq!(
            boot_from(&current_state).known(SettingId::UpscaleQuality),
            Some(table_row),
            "{lmb:?}"
        );
    }
}

#[test]
fn an_unlisted_launcher_fps_cap_shows_custom_and_survives_an_unrelated_f10_edit() {
    use super::super::velo_config::{VeloDocument, read_game_settings};
    use super::{apply_pending_velo_edit, shown, stage_velo_persist};
    const LMB: &str = "[display]\nframe_rate = 90\n\n[graphics]\nupscaler = \"dlss\"\nupscaler_mode = \"quality\"\n";
    let mut current_state = fresh(scratch("fps-cap-90").join("settings.ini"));
    for (lookup_key, contents) in read_game_settings(&VeloDocument::parse(LMB)) {
        let this_opts = current_state
            .opts
            .iter_mut()
            .find(|this_opt| this_opt.def.key == lookup_key)
            .expect("option");
        assert!(
            super::super::take_saved(this_opts, &contents),
            "{lookup_key} = {contents}"
        );
    }
    for option in &mut current_state.opts {
        option.running = option.wanted;
    }
    let frame_rate = current_state
        .opts
        .iter()
        .position(|this_opt| this_opt.def.key == "frame_rate")
        .expect("frame_rate");
    current_state.opts[frame_rate].title = Some(60.0);
    assert_eq!(
        shown(&current_state, SettingId::Refresh),
        None,
        "90 FPS has no row and shows as custom, not the title's cap"
    );
    assert_eq!(
        super::super::startup_frame_rate(&current_state.opts),
        Some(90)
    );

    assert!(apply(&mut current_state, SettingId::UpscaleQuality, 0).is_ok());
    let edit =
        stage_velo_persist(&mut current_state, SettingId::UpscaleQuality, 0).expect("staged");
    let mut document = VeloDocument::parse(LMB);
    apply_pending_velo_edit(&mut document, edit, false);
    let stored = VeloDocument::parse(&document.serialize());
    assert_eq!(stored.get_i64("display", "frame_rate"), Some(90));
    assert_eq!(
        stored.get_str("graphics", "upscaler_mode").as_deref(),
        Some("perf")
    );
    assert_eq!(
        current_state.opts[frame_rate].written(),
        Some(90.0),
        "the cap still applies after the edit"
    );

    assert!(apply(&mut current_state, SettingId::Refresh, value::FPS_60).is_ok());
    assert_eq!(
        shown(&current_state, SettingId::Refresh),
        Some(value::FPS_60)
    );
    let sixty = current_state.opts[frame_rate]
        .def
        .choices
        .iter()
        .position(|choice| choice.value == 60.0);
    assert_eq!(
        current_state.opts[frame_rate].queued,
        Some(sixty),
        "the 60 FPS pick waits for the live apply"
    );
}

#[test]
fn steam_prompt_aliases_save_the_same_launcher_value_and_startup_flag() {
    use super::super::velo_config::{
        VeloDocument, build_startup_plan, read_menu_values, set_menu_value,
    };
    for contents in ["steam", "steamdeck", "sc"] {
        let mut document = VeloDocument::new();
        set_menu_value(&mut document, "prompts", Some(contents));
        let loaded = VeloDocument::parse(&document.serialize());
        assert_eq!(
            loaded.get_str("controls", "prompts").as_deref(),
            Some("steam")
        );
        assert_eq!(read_menu_values(&loaded)["prompts"], "steam");
        assert!(
            build_startup_plan(&loaded, false)
                .menu_vars
                .contains(&("VELO_PROMPTS", "steam".to_owned()))
        );
    }
}

#[test]
fn launch_seeds_allow_live_edits_and_only_configured_locks_refuse_them() {
    const CHILD: &str = "VELO_TEST_R4_LOCKS";
    let variables = [
        ("VELO_RESOLUTION", "3840x2160", SettingId::Resolution, 6),
        ("VELO_DISPLAY_MODE", "borderless", SettingId::WindowMode, 2),
        ("VELO_UPSCALER", "dlss", SettingId::Upscaler, 1),
        ("VELO_FRAME_GENERATION", "2x", SettingId::FrameGen, 0),
        ("VELO_REFLEX", "on", SettingId::Reflex, 0),
        ("VELO_FRAME_RATE", "240", SettingId::Refresh, value::FPS_60),
    ];
    let Ok(chosen_mode) = env::var(CHILD) else {
        for chosen_mode in ["seeds", "benchmark", "launch", "overrides"] {
            let mut command = std::process::Command::new(env::current_exe().unwrap());
            command.arg("--exact").arg("settings::overlay::tests::launch_seeds_allow_live_edits_and_only_configured_locks_refuse_them")
                .env(CHILD, chosen_mode).env_remove("VELO_BENCH_PROFILE").env_remove("VELO_LOCK_ENV");
            if chosen_mode == "benchmark" {
                command.env("VELO_BENCH_PROFILE", "og_4k_pin");
            }
            if chosen_mode == "launch" {
                command.env("VELO_LOCK_ENV", "1");
            }
            for (variable, val, _, _) in variables {
                command.env(variable, val);
            }
            assert!(command.status().unwrap().success(), "{chosen_mode}");
        }
        return;
    };
    let mut current_state = fresh(scratch("launch-seeds").join("settings.ini"));
    current_state.store.lock_policy = super::extra::LockPolicy::startup();
    for option in &mut current_state.opts {
        option.env = super::super::env(option.def);
    }
    for (variable, _, identifier, value) in variables {
        if chosen_mode == "overrides" {
            super::extra::record_override(variable);
        }
        let expected = match chosen_mode.as_str() {
            "seeds" => None,
            "benchmark" => Some("Locked by benchmark"),
            "launch" => Some("Locked by launch flag"),
            _ => Some("Overridden by [overrides]"),
        };
        assert_eq!(
            super::lock_reason(&current_state, identifier).map(|reason| reason.label()),
            expected,
            "{identifier:?}"
        );
        if chosen_mode == "seeds" {
            if identifier == SettingId::Refresh {
                assert_eq!(
                    super::shown(&current_state, identifier),
                    Some(value::FPS_240)
                );
            }
            let earlier = super::opt(&current_state, "resolution").unwrap();
            let running = current_state.opts[earlier].written();
            change(&mut current_state, identifier, value).unwrap();
            assert_eq!(
                super::shown(&current_state, identifier),
                Some(value),
                "{identifier:?}"
            );
            if identifier == SettingId::Resolution {
                assert_eq!(current_state.opts[earlier].written(), running);
                let mut reboot = fresh(current_state.path.clone());
                let output = &mut reboot.opts[earlier];
                output.env = super::super::env(output.def);
                super::super::use_saved_output(output, false);
                assert!(output.env.is_none());
                assert_eq!(super::shown(&reboot, identifier), Some(value));
            }
        } else {
            assert_eq!(
                apply(&mut current_state, identifier, value),
                Err(HostError::Rejected)
            );
        }
    }
}

#[test]
fn beer_rr_enables_and_saves_dlss_prerequisites_together() {
    use super::super::velo_config::{self, VeloDocument};
    use velo_ingame_ui::OverlayHost;

    const CHILD: &str = "VELO_TEST_BEER_RR";
    if env::var_os(CHILD).is_none() {
        let mut command = std::process::Command::new(env::current_exe().unwrap());
        command
            .args([
                "--exact",
                "settings::overlay::tests::beer_rr_enables_and_saves_dlss_prerequisites_together",
            ])
            .env(CHILD, "1");
        for variable in [
            "VELO_LOCK_ENV",
            "VELO_UPSCALER",
            "VELO_DLSS_RR",
            "VELO_RR_RAW",
            "VELO_RT_ULTRA",
        ] {
            command.env_remove(variable);
        }
        assert!(command.status().unwrap().success());
        return;
    }

    let folder = scratch("beer-rr");
    let file_path = folder.join("velo.toml");
    fs::write(
        &file_path,
        "[graphics]\nupscaler = 'fsr'\nrr_raw = false\nrt_ultra = 'off'\nrr_rt_blend = 'on'\n",
    )
    .unwrap();
    velo_config::set_active_path(Some(file_path.clone()));
    super::super::load(folder.join("settings.ini"));
    let mut host = super::OverlaySettings;
    assert_eq!(host.current(SettingId::RayReconstruction), Some(value::OFF));

    assert_eq!(host.current(SettingId::RtQuality), Some(value::RT_STOCK));
    let check_combo = |host: &mut super::OverlaySettings, quality, chosen_mode| {
        for item in [value::ON, value::OFF] {
            assert_eq!(
                host.apply_live_setting(SettingId::RrRaw, item, Takes::Start),
                Ok(Takes::Start)
            );
            assert_eq!(
                host.current(SettingId::Upscaler),
                Some(value::UPSCALER_DLSS_RR)
            );
            assert_eq!(host.current(SettingId::RayReconstruction), Some(value::ON));
            assert_eq!(host.current(SettingId::RtQuality), Some(quality));
            assert_eq!(host.current(SettingId::RrRtBlend), Some(value::OFF));
            host.persist_setting(SettingId::RrRaw, item).unwrap();
            velo_config::flush_velo_writes_sync().unwrap();
            let document = VeloDocument::load_file(&file_path).unwrap().canonical_doc();
            assert_eq!(
                document
                    .get("graphics", "upscaler")
                    .and_then(|this_value| this_value.as_str()),
                Some("dlss")
            );
            assert_eq!(
                document.get("graphics", "ray_reconstruction"),
                Some(&velo_settings_core::toml::VeloValue::Bool(true))
            );
            assert_eq!(
                document
                    .get("graphics", "rt_ultra")
                    .and_then(|this_value| this_value.as_str()),
                Some(chosen_mode)
            );
            assert_eq!(
                document
                    .get("graphics", "rr_rt_blend")
                    .and_then(|this_value| this_value.as_str()),
                Some("off")
            );
            assert_eq!(
                document.get("graphics", "rr_raw"),
                Some(&velo_settings_core::toml::VeloValue::Bool(
                    item == value::ON
                ))
            );
        }
    };
    check_combo(&mut host, value::RT_CRISP, "crisp");
    assert_eq!(
        host.apply_live_setting(SettingId::RtQuality, value::RT_MAX, Takes::Start),
        Ok(Takes::Start)
    );
    host.persist_setting(SettingId::RtQuality, value::RT_MAX)
        .unwrap();
    assert_eq!(
        host.apply_live_setting(SettingId::RrRtBlend, 1, Takes::Start),
        Err(HostError::Rejected)
    );
    check_combo(&mut host, value::RT_MAX, "max");
    fs::remove_dir_all(folder).unwrap();
}

#[test]
fn clean_boot_has_no_pending_restarts_or_experimental_features() {
    use velo_ingame_ui::OverlayHost;

    const CHILD: &str = "VELO_TEST_R4_CLEAN_BOOT";
    if env::var_os(CHILD).is_none() {
        let mut command = std::process::Command::new(env::current_exe().unwrap());
        command.arg("--exact").arg("settings::overlay::tests::clean_boot_has_no_pending_restarts_or_experimental_features")
            .env(CHILD, "1");
        for variable in [
            "VELO_CONFIG",
            "VELO_HDR",
            "VELO_FRAME_WARP",
            "VELO_DLSS_NR",
            "VELO_RT_GI_ULTRA",
        ] {
            command.env_remove(variable);
        }
        assert!(command.status().unwrap().success());
        return;
    }
    let file_path = scratch("clean-start").join("settings.ini");
    super::super::load(file_path);
    let boot = super::overlay_boot();
    for identifier in [
        SettingId::Hdr,
        SettingId::FrameWarp,
        SettingId::DlssNr,
        SettingId::RtGiUltra,
    ] {
        assert_eq!(boot.known(identifier), Some(value::OFF), "{identifier:?}");
    }
    for contents in ["off", "0", "false"] {
        let mut current_state = fresh(scratch("explicit-off").join("settings.ini"));
        for (identifier, lookup_key) in [
            (SettingId::Hdr, "hdr"),
            (SettingId::FrameWarp, "frame_warp"),
            (SettingId::DlssNr, "dlss_nr"),
            (SettingId::RtGiUltra, "rt_gi_ultra"),
        ] {
            store::write_value(&mut current_state, lookup_key, Some(contents)).unwrap();
            assert_eq!(super::shown(&current_state, identifier), Some(value::OFF));
        }
    }
    let restart = velo_ingame_ui::restart::RestartTracker::new(boot);
    assert!(restart.pending(&super::overlay_boot()).is_empty());
    {
        let mut lock_guard = super::state();
        let current_state = lock_guard.as_mut().unwrap();
        // A stale next-launch menu entry cannot turn an inactive renderer feature on.
        for lookup_key in ["hdr", "frame_warp", "dlss_nr", "rt_gi_ultra"] {
            store::write_value(current_state, lookup_key, Some("1")).unwrap();
        }
    }
    assert!(restart.pending(&super::overlay_boot()).is_empty());
    let mut host = super::OverlaySettings;
    host.apply_live_setting(SettingId::Hdr, value::ON, Takes::Now)
        .unwrap();
    host.persist_setting(SettingId::Hdr, value::ON).unwrap();
    assert_eq!(restart.pending(&super::overlay_boot()).count(), 1);
}

#[test]
fn f10_edits_of_preset_settings_make_a_named_preset_custom_and_other_edits_keep_it() {
    use super::super::velo_config::VeloDocument;
    use super::{
        PRESET_SETTINGS, Preset, apply_pending_velo_edit, should_leave_preset, shown,
        stage_velo_persist,
    };
    use velo_settings_core::presets::{BUILTIN_PRESETS, apply_preset, detect_active_preset};
    use velo_settings_core::toml::VeloDoc;

    const CUSTOM_LMB: &str = "[meta]\nprofile = \"custom\"\nconsole = \"series-x\"\n\n[display]\nresolution = \"2560x1440\"\nframe_rate = 60\nhdr_peak_nits = 1500\n\n[graphics]\nupscaler = \"dlss\"\nupscaler_mode = \"quality\"\nfg_backend = \"auto\"\nfg_multiplier = \"off\"\nlatency_mode = \"reflex\"\nrt_ultra = \"max\"\nrt_gi_ultra = true\ndlss_preset = \"k\"\nvignette = false\n\n[controls]\npreset = \"vodka\"\n";
    const SERIES_X: u16 = 2;

    fn launched(name: &str, lmb: &str) -> State {
        let folder = scratch(name);
        let config = folder.join("velo.toml");
        fs::write(&config, lmb).expect("velo.toml");
        let document = VeloDocument::from_file_text(lmb);
        let mut current_state = fresh(folder.join("settings.ini"));
        for (k, v) in super::super::velo_config::read_game_settings(&document) {
            if let Some(this_opts) = current_state
                .opts
                .iter_mut()
                .find(|option| option.def.key == k)
                && super::super::take_saved(this_opts, &v)
            {
                this_opts.running = this_opts.wanted;
            }
        }
        for (k, v) in super::super::velo_config::read_menu_values(&document) {
            store::set_cached_value(&mut current_state, &k, Some(&v));
        }
        let _ = current_state.store.canon_doc.set(document.canonical_doc());
        current_state.store.preset = Some(Preset::read(&document));
        current_state
    }

    fn f10_edit(
        current_state: &mut State,
        lmb: &str,
        setting_id: SettingId,
        choice: u16,
    ) -> String {
        assert!(
            apply(current_state, setting_id, choice).is_ok(),
            "{setting_id:?}"
        );
        let edit = stage_velo_persist(current_state, setting_id, choice).expect("staged");
        let leave = should_leave_preset(current_state, setting_id);
        if leave {
            current_state
                .store
                .preset
                .iter_mut()
                .for_each(|preset| preset.choice = 0);
        }
        let mut document = VeloDocument::from_file_text(lmb);
        apply_pending_velo_edit(&mut document, edit, leave);
        document.to_file_text()
    }

    let mut canon = VeloDoc::parse(CUSTOM_LMB);
    let series_x_preset = BUILTIN_PRESETS
        .iter()
        .find(|builtin_preset| builtin_preset.name == "series_x")
        .expect("series_x");
    apply_preset(&mut canon, series_x_preset);
    canon.set("meta", "profile", "series_x");
    let series_x = canon.to_toml();
    assert_eq!(
        detect_active_preset(&VeloDoc::parse(&series_x), &*BUILTIN_PRESETS),
        "series_x"
    );

    let edits = [
        (SettingId::Upscaler, 1),
        (SettingId::UpscaleQuality, 0),
        (SettingId::FrameGen, value::FG_OFF),
        (SettingId::Reflex, 0),
        (SettingId::RayReconstruction, value::ON),
        (SettingId::DlssPreset, 1),
        (SettingId::RtQuality, value::RT_MAX),
        (SettingId::RtGiUltra, value::ON),
    ];
    assert_eq!(edits.map(|(identifier, _)| identifier), PRESET_SETTINGS);
    for (identifier, choice) in edits.into_iter().chain([(SettingId::RrMode, 2)]) {
        let mut current_state = launched("f10-preset-owned", &series_x);
        assert_ne!(
            shown(&current_state, identifier),
            Some(choice),
            "{identifier:?}"
        );
        let stored = f10_edit(&mut current_state, &series_x, identifier, choice);
        assert_eq!(
            current_state
                .store
                .preset
                .as_ref()
                .map(|preset| preset.choice),
            Some(0),
            "{identifier:?}"
        );
        assert_eq!(
            detect_active_preset(&VeloDoc::parse(&stored), &*BUILTIN_PRESETS),
            "Custom",
            "{identifier:?}"
        );
    }
    let mut current_state = launched("f10-preset-kept", &series_x);
    for identifier in SettingId::ALL.into_iter().filter(|everything| {
        !PRESET_SETTINGS.contains(everything) && *everything != SettingId::RrMode
    }) {
        assert!(
            !should_leave_preset(&current_state, identifier),
            "{identifier:?}"
        );
    }
    for (identifier, choice) in [
        (SettingId::Refresh, value::FPS_120),
        (SettingId::Gamma, 20),
        (SettingId::ReduceMotion, value::ON),
        (SettingId::Prompts, value::PROMPTS_XBOX),
    ] {
        assert_ne!(
            shown(&current_state, identifier),
            Some(choice),
            "{identifier:?}"
        );
        let stored = f10_edit(&mut current_state, &series_x, identifier, choice);
        assert_eq!(
            current_state
                .store
                .preset
                .as_ref()
                .map(|preset| preset.choice),
            Some(SERIES_X),
            "{identifier:?}"
        );
        assert_eq!(
            detect_active_preset(&VeloDoc::parse(&stored), &*BUILTIN_PRESETS),
            "series_x",
            "{identifier:?}"
        );
    }
    let mut custom = launched("f10-preset-already-custom", CUSTOM_LMB);
    let stored = f10_edit(&mut custom, CUSTOM_LMB, SettingId::Reflex, 0);
    assert_eq!(
        custom.store.preset.as_ref().map(|preset| preset.choice),
        Some(0)
    );
    assert_eq!(
        detect_active_preset(&VeloDoc::parse(&stored), &*BUILTIN_PRESETS),
        "Custom"
    );
}

#[test]
fn a_generator_edit_across_the_streamline_proxy_waits_for_the_restart_with_its_multiplier() {
    use super::super::velo_config::{self, StartupEnv, VeloDocument};
    use velo_ingame_ui::OverlayHost;

    const CHILD: &str = "VELO_TEST_PROXIED_GENERATOR";
    if env::var_os(CHILD).is_none() {
        let status = std::process::Command::new(env::current_exe().unwrap())
            .args(["--exact", "settings::overlay::tests::a_generator_edit_across_the_streamline_proxy_waits_for_the_restart_with_its_multiplier"])
            .env(CHILD, "1").env_remove("VELO_LOCK_ENV").env_remove("VELO_BENCH_PROFILE").env_remove("VELO_FG_BACKEND")
            .status().unwrap();
        assert!(status.success());
        return;
    }
    let folder = scratch("proxied-generator");
    let config = folder.join("velo.toml");
    let document = VeloDocument::parse(
        "[graphics]\nframe_generation = \"2x\"\nframe_generator = \"dlss\"\nupscaler = \"dlss\"\nstreamline = \"on\"\n",
    );
    fs::write(&config, document.serialize()).unwrap();
    velo_config::set_active_path(Some(config.clone()));
    for change in velo_config::build_startup_plan(&document, false).resolve(|_| false) {
        if let StartupEnv::Menu(lookup_key, value) = change {
            unsafe { env::set_var(lookup_key, value) };
            super::extra::set_by_menu(lookup_key);
        }
    }
    assert_eq!(env::var("VELO_FRAME_GENERATOR").as_deref(), Ok("dlss"));
    assert_eq!(env::var("VELO_FG_BACKEND").as_deref(), Ok("streamline"));
    super::super::prime_frame_generation();
    super::super::load(folder.join("settings.ini"));
    super::super::STREAMLINE_ARMED.set(Some(true));
    let mut host = super::OverlaySettings;

    let select_generator = |contents: &str| {
        let mut lock_guard = super::super::state();
        let this_lock_guard = lock_guard.as_mut().unwrap();
        let opt_result = super::opt(this_lock_guard, "frame_generator").unwrap();
        let pick = this_lock_guard.opts[opt_result]
            .def
            .choices
            .iter()
            .position(|choice| choice.text == contents);
        assert!(pick.is_some(), "{contents}");
        let takes = super::takes(store::apply_pick(this_lock_guard, opt_result, pick));
        store::persist_pick(this_lock_guard, opt_result).unwrap();
        let option = &this_lock_guard.opts[opt_result];
        assert_eq!(option.wanted, pick, "{contents}");
        (
            takes,
            option
                .running
                .map(|this_running| option.def.choices[this_running].text),
        )
    };
    let multiplier_running = || {
        let lock_guard = super::super::state();
        let this_lock_guard = lock_guard.as_ref().unwrap();
        let option =
            &this_lock_guard.opts[super::opt(this_lock_guard, "frame_generation").unwrap()];
        option
            .running
            .map(|this_running| option.def.choices[this_running].text)
    };
    let stored = |lookup_key: &str| {
        VeloDocument::load_file(&config)
            .unwrap()
            .get_str("graphics", lookup_key)
    };

    assert_eq!(host.timing(SettingId::FrameGen), Takes::Now);
    assert_eq!(velo_gpu::dlssfg::asked_count(), 1);
    assert_eq!(
        host.apply_live_setting(SettingId::FrameGen, 0, Takes::Now),
        Ok(Takes::Now)
    );
    assert_eq!(multiplier_running(), Some("off"));
    assert_eq!(velo_gpu::dlssfg::asked_count(), 0);

    assert_eq!(select_generator("fsr"), (Takes::Start, Some("dlss")));
    assert!(
        velo_gpu::dlssfg::dlss_generator_selected(),
        "the running generator is kept until the restart"
    );
    assert_eq!(stored("frame_generator").as_deref(), Some("fsr"));

    assert_eq!(host.timing(SettingId::FrameGen), Takes::Start);
    assert_eq!(
        host.apply_live_setting(SettingId::FrameGen, value::FG_2X, Takes::Now),
        Ok(Takes::Start)
    );
    host.persist_setting(SettingId::FrameGen, value::FG_2X)
        .unwrap();
    assert_eq!(stored("frame_generation").as_deref(), Some("2x"));
    assert_eq!(multiplier_running(), Some("off"));
    assert_eq!(
        velo_gpu::dlssfg::asked_count(),
        0,
        "DLSS-G is not started for the FSR selection"
    );
    assert!(velo_gpu::dlssfg::dlss_generator_selected());

    assert_eq!(
        host.apply_live_setting(SettingId::FrameGen, 0, Takes::Now),
        Ok(Takes::Now)
    );
    assert_eq!(select_generator("mvfg"), (Takes::Start, Some("dlss")));
    assert_eq!(host.timing(SettingId::FrameGen), Takes::Start);

    assert_eq!(select_generator("dlss"), (Takes::Now, Some("dlss")));
    assert_eq!(host.timing(SettingId::FrameGen), Takes::Now);
    assert_eq!(
        host.apply_live_setting(SettingId::FrameGen, value::FG_2X, Takes::Now),
        Ok(Takes::Now)
    );
    assert_eq!(multiplier_running(), Some("2x"));
    assert_eq!(velo_gpu::dlssfg::asked_count(), 1);
}

#[test]
fn unified_boot_and_sheet_use_the_same_choices_despite_legacy_files() {
    use super::super::velo_config::{self, StartupEnv, VeloDocument};
    use velo_gpu::overlay::perf::{self, Size};
    use velo_ingame_ui::OverlayHost;

    const CHILD: &str = "VELO_TEST_UNIFIED_BOOT";
    if env::var_os(CHILD).is_none() {
        for backend in ["auto", "cold", "cold-streamline-on", "armed", "ngx"] {
            let status = std::process::Command::new(env::current_exe().unwrap())
                .args(["--exact", "settings::overlay::tests::unified_boot_and_sheet_use_the_same_choices_despite_legacy_files"])
                .env(CHILD, backend).env_remove("VELO_LOCK_ENV").env_remove("VELO_BENCH_PROFILE")
                .status().unwrap();
            assert!(status.success(), "{backend}");
        }
        return;
    }
    let folder = scratch("unified-boot");
    let config = folder.join("velo.toml");
    let ini = folder.join("settings.ini");
    fs::write(
        &ini,
        "frame_generation = off\nupscaler = fsr\nreflex = off\n",
    )
    .unwrap();
    fs::write(
        folder.join("menu_style.ini"),
        "perf_overlay = 0\noverlay_hud = off\n",
    )
    .unwrap();
    let scenario = env::var(CHILD).unwrap();
    let ngx = scenario == "ngx";
    let armed = scenario == "armed";
    let forced = scenario == "cold-streamline-on";
    let cold = scenario == "cold" || forced;
    let explicit_sl = armed || forced;
    let alive = ngx || armed;
    let mut document = VeloDocument::parse(
        r#"[graphics]
frame_generation = "2x"
frame_generator = "dlss"
upscaler = "dlss"
reflex = "boost"
streamline = "auto"
[ui]
perf_overlay = "mini"
pad_chord = false
"#,
    );
    if cold {
        document.set(
            "graphics",
            "frame_generation",
            velo_config::VeloValue::Str("off".into()),
        );
    }
    if explicit_sl {
        document.set(
            "graphics",
            "streamline",
            velo_config::VeloValue::Str("on".into()),
        );
    }
    if ngx {
        document.set(
            "graphics",
            "streamline",
            velo_config::VeloValue::Str("off".into()),
        );
    }
    fs::write(&config, document.serialize()).unwrap();
    velo_config::set_active_path(Some(config.clone()));
    let chosen_plan = velo_config::build_startup_plan(&document, false);
    for change in chosen_plan.resolve(|_| false) {
        if let StartupEnv::Menu(lookup_key, value) = change {
            unsafe { env::set_var(lookup_key, value) };
            super::extra::set_by_menu(lookup_key);
        }
    }
    for (lookup_key, expected) in [
        ("VELO_FRAME_GENERATION", if cold { "off" } else { "2x" }),
        ("VELO_FRAME_GENERATOR", "dlss"),
        ("VELO_UPSCALER", "dlss"),
        ("VELO_REFLEX", "boost"),
        ("VELO_PERF_OVERLAY", "mini"),
    ] {
        assert_eq!(env::var(lookup_key).as_deref(), Ok(expected));
    }
    if ngx {
        assert_eq!(env::var("VELO_FG_BACKEND").as_deref(), Ok("ngx"));
    } else if explicit_sl {
        assert_eq!(env::var("VELO_FG_BACKEND").as_deref(), Ok("streamline"));
    } else {
        assert!(
            env::var("VELO_FG_BACKEND").is_err(),
            "streamline=auto leaves VELO_FG_BACKEND unset ({scenario})"
        );
    }
    super::super::prime_frame_generation();
    assert_eq!(velo_gpu::dlssfg::asked_count(), u32::from(!cold));
    assert_eq!(velo_gpu::slfg::backend_streamline(), armed, "{scenario}");
    super::super::load(ini.clone());
    assert_eq!(perf::size(), Size::Small);
    let mut host = super::OverlaySettings;
    let snapshot = host.snapshot().unwrap();
    for (identifier, v) in [
        (SettingId::FrameGen, if cold { 0 } else { value::FG_2X }),
        (SettingId::PerfHud, value::HUD_COMPACT),
        (SettingId::Upscaler, value::UPSCALER_DLSS),
        (SettingId::Reflex, 2),
        (SettingId::PadChord, value::OFF),
    ] {
        assert_eq!(snapshot.known(identifier), Some(v), "{identifier:?}");
        assert!(!host.fixed(identifier), "{identifier:?}");
    }
    if armed {
        super::super::STREAMLINE_ARMED.set(Some(true));
        assert_eq!(host.timing(SettingId::FrameGen), Takes::Now);
    } else if cold {
        assert_eq!(host.timing(SettingId::FrameGen), Takes::Start);
    }
    for (v, expected) in [
        (0, Takes::Now),
        (1, if alive { Takes::Now } else { Takes::Start }),
    ] {
        assert_eq!(
            host.apply_live_setting(SettingId::FrameGen, v, Takes::Now),
            Ok(expected)
        );
        host.persist_setting(SettingId::FrameGen, v).unwrap();
        let stored = VeloDocument::load_file(&config).unwrap();
        assert_eq!(
            stored.get_str("graphics", "frame_generation").as_deref(),
            Some(if v == 0 { "off" } else { "2x" })
        );
        let lock_guard = super::super::state();
        let this_lock_guard = lock_guard.as_ref().unwrap();
        let this_opt =
            &this_lock_guard.opts[super::opt(this_lock_guard, "frame_generation").unwrap()];
        assert_eq!(
            this_opt.running.unwrap(),
            if alive { v as usize } else { 0 }
        );
        assert_eq!(
            velo_gpu::dlssfg::asked_count(),
            if alive { u32::from(v) } else { 0 }
        );
    }
    if armed {
        for (v, generated) in [(value::FG_3X, 2), (value::FG_4X, 3), (value::FG_2X, 1)] {
            assert_eq!(
                host.apply_live_setting(SettingId::FrameGen, v, Takes::Now),
                Ok(Takes::Now)
            );
            assert_eq!(velo_gpu::dlssfg::asked_count(), generated);
        }
    }
    assert!(
        fs::read_to_string(ini)
            .unwrap()
            .contains("frame_generation = off")
    );
}

#[test]
fn aim_vignette_waits_for_restart_in_overlay() {
    let folder = scratch("aim-vignette");
    let mut fresh_result = fresh(folder.join("settings.ini"));
    assert_eq!(
        super::shown(&fresh_result, SettingId::AimVignette),
        Some(value::ON)
    );
    assert_eq!(
        super::timing(&fresh_result, SettingId::AimVignette),
        Takes::Start
    );
    assert_eq!(
        change(&mut fresh_result, SettingId::AimVignette, value::OFF),
        Ok(Takes::Start)
    );
    assert_eq!(
        super::shown(&fresh_result, SettingId::AimVignette),
        Some(value::OFF)
    );
    assert_eq!(
        super::shown(&fresh_result, SettingId::Vignette),
        Some(value::ON)
    );
    assert_eq!(
        change(&mut fresh_result, SettingId::AimVignette, value::ON),
        Ok(Takes::Start)
    );
    assert_eq!(
        super::shown(&fresh_result, SettingId::AimVignette),
        Some(value::ON)
    );
    let _ = fs::remove_dir_all(&folder);
}

#[test]
fn rain_fix_applies_live_and_weather_fix_waits_for_restart_in_overlay() {
    use super::{shown, timing};
    let previous_rain = super::super::rain_fix_enabled();
    let folder = scratch("weather-rain-overlay");
    let mut fresh_result = fresh(folder.join("settings.ini"));

    // Both default to ON when unset.
    assert_eq!(shown(&fresh_result, SettingId::WeatherFix), Some(value::ON));
    assert_eq!(shown(&fresh_result, SettingId::RainFix), Some(value::ON));
    assert_eq!(timing(&fresh_result, SettingId::WeatherFix), Takes::Start);
    assert_eq!(timing(&fresh_result, SettingId::RainFix), Takes::Now);

    // RainFix toggles live and publishes atomically for apps/velo/src/rain.rs.
    assert_eq!(
        change(&mut fresh_result, SettingId::RainFix, value::OFF),
        Ok(Takes::Now)
    );
    assert!(!super::super::rain_fix_enabled());
    assert_eq!(super::super::rain_fix(), Some(false));
    assert_eq!(shown(&fresh_result, SettingId::RainFix), Some(value::OFF));
    assert_eq!(
        change(&mut fresh_result, SettingId::RainFix, value::ON),
        Ok(Takes::Now)
    );
    assert!(super::super::rain_fix_enabled());
    assert_eq!(super::super::rain_fix(), Some(true));
    assert_eq!(shown(&fresh_result, SettingId::RainFix), Some(value::ON));

    // WeatherFix persists cleanly and reports restart timing.
    assert_eq!(
        change(&mut fresh_result, SettingId::WeatherFix, value::OFF),
        Ok(Takes::Start)
    );
    assert_eq!(
        shown(&fresh_result, SettingId::WeatherFix),
        Some(value::OFF)
    );
    assert_eq!(
        change(&mut fresh_result, SettingId::WeatherFix, value::ON),
        Ok(Takes::Start)
    );
    assert_eq!(shown(&fresh_result, SettingId::WeatherFix), Some(value::ON));

    super::super::set_rain_fix_enabled(previous_rain);
    let _ = fs::remove_dir_all(&folder);
}

#[test]
fn first_person_fov_applies_live_persists_and_is_never_locked_by_the_launcher() {
    let folder = scratch("first-person-fov");
    let file_path = folder.join("settings.ini");
    let mut fresh_result = fresh(file_path.clone());
    assert_eq!(boot_from(&fresh_result).get(SettingId::FirstPersonFov), 0);
    assert!(!fixed(&fresh_result, SettingId::FirstPersonFov));

    assert_eq!(
        change(&mut fresh_result, SettingId::FirstPersonFov, 31),
        Ok(Takes::Now)
    );
    assert_eq!(wanted(&fresh_result, "first_person_fov"), Some("90"));
    assert_eq!(super::super::first_person_fov(), Some(90.0));
    assert_eq!(boot_from(&fresh_result).get(SettingId::FirstPersonFov), 31);
    assert_eq!(
        boot_from(&fresh(file_path.clone())).get(SettingId::FirstPersonFov),
        31
    );
    assert!(!fixed(&fresh_result, SettingId::FirstPersonFov));
    assert!(!super::should_leave_preset(
        &fresh_result,
        SettingId::FirstPersonFov
    ));
    let lmb = |current_state: &mut State, number: u16| {
        let mut document =
            super::super::velo_config::VeloDocument::parse("[controls]\nfirst_person = true\n");
        let edit = super::stage_velo_persist(current_state, SettingId::FirstPersonFov, number)
            .expect("staged");
        super::apply_pending_velo_edit(&mut document, edit, false);
        super::super::velo_config::VeloDocument::parse(&document.serialize())
    };
    let document = lmb(&mut fresh_result, 31);
    assert_eq!(
        document.get("controls", "first_person_fov"),
        Some(&super::super::velo_config::VeloValue::Int(90))
    );
    assert_eq!(document.get_bool("controls", "first_person"), Some(true));
    assert_eq!(document.get("graphics.game", "first_person_fov"), None);

    assert_eq!(
        change(&mut fresh_result, SettingId::FirstPersonFov, 0),
        Ok(Takes::Now)
    );
    assert_eq!(wanted(&fresh_result, "first_person_fov"), None);
    assert_eq!(super::super::first_person_fov(), None);
    assert_eq!(boot_from(&fresh_result).get(SettingId::FirstPersonFov), 0);
    assert_eq!(
        lmb(&mut fresh_result, 0).get("controls", "first_person_fov"),
        Some(&super::super::velo_config::VeloValue::Int(0))
    );
    assert_eq!(
        change(&mut fresh_result, SettingId::FirstPersonFov, 62),
        Err(HostError::Rejected)
    );
    let _ = fs::remove_dir_all(&folder);
}

#[test]
fn controls_rows_map_every_choice_onto_a_kept_start_value_and_refuse_the_rest() {
    let table_rows = [
        SettingId::LookSensitivity,
        SettingId::InvertY,
        SettingId::WheelInvert,
        SettingId::VehicleAutoCenter,
        SettingId::MixedInput,
    ];
    for identifier in table_rows {
        let Link::Start {
            key: lookup_key,
            picks,
        } = link(identifier)
        else {
            panic!("{identifier:?} is not a start row");
        };
        let table_row =
            &super::super::extra::STARTS[super::super::extra::start(lookup_key).expect(lookup_key)];
        assert_eq!(
            picks.len(),
            identifier.spec().options.len(),
            "{identifier:?}"
        );
        for choice in picks {
            assert!(
                table_row.values.iter().any(|(value, _)| value == choice),
                "{identifier:?} {choice}"
            );
        }
        let mut fresh_result = fresh(scratch(lookup_key).join("settings.ini"));
        let past = u16::try_from(picks.len()).unwrap();
        assert_eq!(
            apply(&mut fresh_result, identifier, past),
            Err(HostError::Rejected),
            "{identifier:?}"
        );
    }
    let Link::Kept { values, .. } = link(SettingId::ControlPreset) else {
        panic!("ControlPreset is not a kept row");
    };
    assert_eq!(values, &["default", "vodka", "classic", "custom"]);
    assert_eq!(values.len(), SettingId::ControlPreset.spec().options.len());
}

#[test]
fn raw_rows_templates_and_exports_round_trip_through_velo_toml() {
    use super::super::velo_config;
    use velo_ingame_ui::OverlayHost;
    use velo_settings_core::presets::{
        BUILTIN_PRESETS, Preset, apply_preset, detect_active_preset, export_preset, import_preset,
    };
    use velo_settings_core::toml::VeloDoc;

    const CHILD: &str = "VELO_TEST_RAW_TEMPLATES";
    const NAME: &str =
        "settings::overlay::tests::raw_rows_templates_and_exports_round_trip_through_velo_toml";
    if env::var_os(CHILD).is_none() {
        let status = std::process::Command::new(env::current_exe().unwrap())
            .args(["--exact", NAME])
            .env(CHILD, "1")
            .env_remove("VELO_LOCK_ENV")
            .env_remove("VELO_BENCH_PROFILE")
            .status()
            .unwrap();
        assert!(status.success());
        return;
    }
    const SERIES_X: u16 = 2;
    const FIRST_SAVED: u16 = 6;
    let folder = scratch("raw-templates");
    let config = folder.join("velo.toml");
    let initial = "[meta]\nprofile = \"custom\"\n\n[graphics]\nupscaler = \"dlss\"\n";
    fs::write(&config, initial).unwrap();
    let mut mine = VeloDoc::default();
    apply_preset(&mut mine, &BUILTIN_PRESETS[2]);
    mine.set("graphics", "lod_scale", "1.5");
    fs::create_dir_all(folder.join("presets")).unwrap();
    fs::write(
        folder.join("presets").join("mine.toml"),
        export_preset(&mine, "Mine"),
    )
    .unwrap();
    velo_config::set_active_path(Some(config.clone()));
    super::super::load(folder.join("settings.ini"));
    let mut host = super::OverlaySettings;
    let stored = || velo_config::canonical_snapshot(&config).unwrap();
    let contents = |document: &VeloDoc, section: &str, lookup_key: &str| {
        document
            .get(section, lookup_key)
            .and_then(|value| value.scalar_text())
    };
    let everything: Vec<Preset> = BUILTIN_PRESETS
        .iter()
        .cloned()
        .chain([
            import_preset(&fs::read_to_string(folder.join("presets/mine.toml")).unwrap())
                .unwrap()
                .preset,
        ])
        .collect();

    let names = host.saved_preset_names();
    assert_eq!(
        names[0].map(|name| name.as_str().to_owned()).as_deref(),
        Some("Mine")
    );
    assert!(names[1..].iter().all(Option::is_none));
    assert_eq!(host.current(SettingId::GraphicsPreset), Some(0));

    assert_eq!(host.timing(SettingId::RawTweaks), Takes::Now);
    assert_eq!(
        host.apply_live_setting(SettingId::RawTweaks, value::ON, Takes::Now),
        Ok(Takes::Now)
    );
    host.persist_setting(SettingId::RawTweaks, value::ON)
        .unwrap();
    assert_eq!(host.current(SettingId::RawTweaks), Some(value::ON));
    assert_eq!(
        fs::read_to_string(&config).unwrap(),
        initial,
        "Raw Engine Tweaks is never saved"
    );

    assert_eq!(host.timing(SettingId::GraphicsPreset), Takes::Start);
    assert_eq!(
        host.apply_live_setting(SettingId::GraphicsPreset, SERIES_X, Takes::Now),
        Ok(Takes::Start)
    );
    host.persist_setting(SettingId::GraphicsPreset, SERIES_X)
        .unwrap();
    let document = stored();
    assert_eq!(
        contents(&document, "meta", "profile").as_deref(),
        Some("series_x")
    );
    assert_eq!(detect_active_preset(&document, &everything), "series_x");
    assert_eq!(host.current(SettingId::GraphicsPreset), Some(SERIES_X));

    let (raw_value, v) = SettingId::ALL
        .into_iter()
        .filter(|identifier| identifier.is_raw() && identifier.canon().unwrap().tokens.len() > 3)
        .find_map(|identifier| {
            let canon = identifier.canon().unwrap();
            let v = (1..canon.tokens.len()).find(|&index| {
                let mut edited = document.clone();
                edited.set(
                    "raw_block",
                    canon.key,
                    velo_settings_core::toml::VeloValue::from(canon.tokens[index]),
                );
                detect_active_preset(&edited, &everything) == "Custom"
            })?;
            Some((identifier, u16::try_from(v).unwrap()))
        })
        .expect("a raw field series_x owns");
    let canon = raw_value.canon().unwrap();
    assert_eq!(host.timing(raw_value), Takes::Start);
    assert_eq!(
        host.apply_live_setting(raw_value, v, Takes::Now),
        Ok(Takes::Start)
    );
    host.persist_setting(raw_value, v).unwrap();
    let document = stored();
    assert_eq!(
        contents(&document, "raw_block", canon.key).as_deref(),
        Some(canon.tokens[usize::from(v)]),
        "{raw_value:?}"
    );
    assert_eq!(
        contents(&document, "meta", "profile").as_deref(),
        Some("custom")
    );
    assert_eq!(host.current(SettingId::GraphicsPreset), Some(0));
    assert_eq!(host.current(raw_value), Some(v));
    assert_eq!(
        host.apply_live_setting(raw_value, 0, Takes::Now),
        Ok(Takes::Start)
    );
    host.persist_setting(raw_value, 0).unwrap();
    assert_eq!(
        stored().get("raw_block", canon.key),
        None,
        "Game default takes {} out",
        canon.key
    );
    assert_eq!(host.current(raw_value), Some(0));

    assert_eq!(
        host.apply_live_setting(SettingId::GraphicsPreset, FIRST_SAVED, Takes::Now),
        Ok(Takes::Start)
    );
    host.persist_setting(SettingId::GraphicsPreset, FIRST_SAVED)
        .unwrap();
    let document = stored();
    assert_eq!(detect_active_preset(&document, &everything), "Mine");
    assert_eq!(
        contents(&document, "meta", "profile").as_deref(),
        Some("custom")
    );
    assert_eq!(host.current(SettingId::GraphicsPreset), Some(FIRST_SAVED));
    assert_eq!(
        host.apply_live_setting(SettingId::GraphicsPreset, FIRST_SAVED + 1, Takes::Now),
        Err(HostError::Rejected)
    );

    let exported = host.export_preset().unwrap();
    let stem = exported.as_str().strip_suffix(".toml").expect("toml name");
    assert!(stem.starts_with("exported-"), "{stem}");
    let file = fs::read_to_string(folder.join("presets").join(exported.as_str())).unwrap();
    let imported = import_preset(&file).unwrap().preset;
    assert_eq!(imported.name, stem);
    assert_eq!(
        detect_active_preset(&document, std::slice::from_ref(&imported)),
        stem
    );

    velo_config::flush_velo_writes_sync().unwrap();
    let earlier = host.current(raw_value).expect("raw row shown");
    let another = (1..canon.tokens.len())
        .map(|index| u16::try_from(index).unwrap())
        .find(|&item| item != earlier && !canon.tokens[usize::from(item)].is_empty())
        .expect("another raw value");
    let mut outside = stored();
    outside.set(
        "raw_block",
        canon.key,
        velo_settings_core::toml::VeloValue::from(canon.tokens[usize::from(another)]),
    );
    fs::write(&config, outside.to_toml()).unwrap();
    assert!(host.snapshot().is_some());
    assert_eq!(
        host.current(raw_value),
        Some(another),
        "reopening F10 reads what another writer saved"
    );
}

#[test]
fn f10_sync_interval_reaches_the_live_present_interval() {
    let _gpu = store::GPU_SYNC_LOCK
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let earlier = velo_gpu::explicit_sync_interval();
    let folder = scratch("sync-interval-live");
    let mut fresh_result = fresh(folder.join("settings.ini"));

    assert_eq!(
        change(&mut fresh_result, SettingId::SyncInterval, 2),
        Ok(Takes::Reset)
    );
    assert_eq!(wanted(&fresh_result, "sync_interval"), Some("2"));
    assert_eq!(velo_gpu::explicit_sync_interval(), Some(2));

    assert_eq!(
        change(&mut fresh_result, SettingId::SyncInterval, 4),
        Ok(Takes::Reset)
    );
    assert_eq!(velo_gpu::explicit_sync_interval(), Some(4));

    assert_eq!(
        change(&mut fresh_result, SettingId::SyncInterval, 0),
        Ok(Takes::Reset)
    );
    assert_eq!(wanted(&fresh_result, "sync_interval"), None);
    assert_eq!(velo_gpu::explicit_sync_interval(), None);

    velo_gpu::set_sync_interval(earlier);
    let _ = fs::remove_dir_all(&folder);
}
