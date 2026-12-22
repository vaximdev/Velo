use std::env;
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::process;

use velo_game::settings::{BLOCK_SIZE, Kind, SETTINGS, Target};
use velo_gpu::frame::settings_facts::{FrameRateFacts, PresentFacts};
use velo_settings_core::pipeline::{GpuVendor, PipelineIntent, SystemCaps, resolve_pipeline};
use velo_settings_core::toml::VeloDoc;

use super::{
    Audit, FgActual, Guarded, MAX_BYTES, Pipeline, RawBlockCounts, Runtime, Truth, audit_path,
    bias_curve, guarded_from, mode_label, pipeline_of, raw_block_counts, render, sparse_keys,
    write,
};
use crate::settings::contract::ALL_CAPS;

const GOLDEN: &str = include_str!("golden.json");

fn truth(requested: &str, effective: &str, blocked: Option<&str>) -> Truth {
    Truth {
        requested: requested.to_owned(),
        effective: effective.to_owned(),
        blocked: blocked.map(str::to_owned),
    }
}

fn custom_90fps() -> Audit {
    Audit {
        velo_toml_path: Some(PathBuf::from("D:\\velo\\velo.toml")),
        sparse_keys_present: [
            "display.frame_rate",
            "graphics.upscaler",
            "graphics.upscaler_mode",
            "graphics.fg_backend",
        ]
        .map(str::to_owned)
        .to_vec(),
        pipeline: Some(Pipeline {
            upscaler: truth("dlss", "dlss", None),
            upscaler_mode: "quality".to_owned(),
            fg_backend: "dlss_streamline".to_owned(),
            fg_multiplier: "x2".to_owned(),
            latency: truth("reflex", "reflex", None),
            frame_warp: truth("off", "off", None),
            ray_reconstruction: truth("off", "off", None),
            dlss5_nr: truth("off", "off", None),
            hdr: truth("on", "off", Some("the display does not report HDR")),
        }),
        runtime: Runtime {
            skip_intro: true,
            vignette_hooked: true,
            weather_mode: "default".to_owned(),
            mip_bias_curve: "nvidia".to_owned(),
            mip_bias: None,
            dlss_scale: 2.0 / 3.0,
            rr_preset: "default".to_owned(),
            lod_scale: Some(1.0),
            view_distance: Some(1.0),
            sync_interval: None,
            hdr_peak_nits: Some(1000.0),
            hdr_paper_white: 203.0,
            rr_raw: false,
            raw_block: RawBlockCounts {
                total: 3,
                refused: 0,
            },
            frame_rate: FrameRateFacts {
                effective_us: 11111,
                title_asked_us: 11111,
            },
            swapchain: PresentFacts {
                size: Some([3840, 2160]),
                refresh_hz: Some(240),
                vsync_on: false,
                tearing_allowed: true,
                explicit_sync_interval: None,
                sync_interval: 0,
                flags: 0x200,
            },
            fg_actual: FgActual {
                active: true,
                backend: "dlss_streamline".to_owned(),
                effective_multiplier: 2,
            },
            guarded_title_block: Some(Guarded {
                values: vec![
                    ("gi", Some(2)),
                    ("sun_rt", Some(2)),
                    ("local_rt", Some(1)),
                    ("soft_shadows", Some(2)),
                    ("frame_rate", Some(90)),
                    ("sync_interval", Some(0)),
                ],
                lod_scale: Some(1.0),
                upscaler_mode: Some("quality".to_owned()),
            }),
            env_locked_rows: Vec::new(),
        },
    }
}

fn scratch(name: &str) -> PathBuf {
    let folder = env::temp_dir().join(format!("velo-audit-{name}-{}", process::id()));
    let _ = fs::remove_dir_all(&folder);
    fs::create_dir_all(&folder).unwrap();
    folder
}

#[test]
fn the_rendered_audit_matches_the_golden_the_verifier_reads_byte_for_byte() {
    let rendered = render(&custom_90fps());
    if rendered != GOLDEN {
        println!("{rendered}");
    }
    assert_eq!(rendered, GOLDEN);
    assert!(rendered.len() <= MAX_BYTES);
}

#[test]
fn an_empty_audit_still_names_every_section_with_nulls() {
    let rendered = render(&Audit::default());
    for field in [
        "\"schema_version\":1",
        "\"velo_toml_path\":null",
        "\"sparse_keys_present\":[]",
        "\"sparse_keys_total\":0",
        "\"pipeline\":null",
        "\"lod_scale\":null",
        "\"view_distance\":null",
        "\"sync_interval\":null",
        "\"hdr_peak_nits\":null",
        "\"hdr_paper_white\":0",
        "\"rr_raw\":false",
        "\"raw_block\":{\"total\":0,\"refused\":0}",
        "\"guarded_title_block\":null",
        "\"width\":null",
        "\"explicit_sync_interval\":null",
        "\"env_locked_rows\":[]",
    ] {
        assert!(rendered.contains(field), "{field} missing from {rendered}");
    }
}

#[test]
fn a_dense_file_is_cut_to_the_byte_cap_and_the_total_still_counts_every_key() {
    let mut audit = custom_90fps();
    audit.sparse_keys_present = (0..400)
        .map(|index| format!("raw_block.some_long_raw_block_key_{index:03}"))
        .collect();
    let rendered = render(&audit);
    assert!(rendered.len() <= MAX_BYTES, "{}", rendered.len());
    assert!(rendered.contains("\"sparse_keys_total\":400"), "{rendered}");
    assert!(
        rendered.contains("some_long_raw_block_key_000"),
        "the first keys survive the cut"
    );
    assert!(
        !rendered.contains("some_long_raw_block_key_399"),
        "the last keys are the ones dropped"
    );
}

#[test]
fn quotes_backslashes_and_control_characters_are_escaped() {
    let mut audit = Audit::default();
    audit.velo_toml_path = Some(PathBuf::from("C:\\a \"b\"\\velo.toml"));
    audit.runtime.weather_mode = "x\ny\u{1}".to_owned();
    let rendered = render(&audit);
    assert!(
        rendered.contains(r#""velo_toml_path":"C:\\a \"b\"\\velo.toml""#),
        "{rendered}"
    );
    assert!(
        rendered.contains(r#""weather_mode":"x\ny\u0001""#),
        "{rendered}"
    );
    assert_eq!(
        rendered.matches('\n').count(),
        1,
        "one line, one trailing newline"
    );
}

#[test]
fn each_write_replaces_the_whole_file_and_leaves_no_temporary_behind() {
    let folder = scratch("atomic");
    let file_path = folder.join("logs").join("settings_audit.json");
    let first = custom_90fps();
    write(&file_path, &first).unwrap();
    assert_eq!(fs::read_to_string(&file_path).unwrap(), render(&first));
    let mut second = first.clone();
    second.runtime.frame_rate = FrameRateFacts {
        effective_us: 16667,
        title_asked_us: 16667,
    };
    second.sparse_keys_present.clear();
    write(&file_path, &second).unwrap();
    assert_eq!(fs::read_to_string(&file_path).unwrap(), render(&second));
    let left: Vec<_> = fs::read_dir(file_path.parent().unwrap())
        .unwrap()
        .map(|record| record.unwrap().file_name())
        .collect();
    assert_eq!(left, vec![std::ffi::OsString::from("settings_audit.json")]);
    let _ = fs::remove_dir_all(folder);
}

#[test]
fn the_audit_path_follows_the_variable_then_skips_benchmarks() {
    let executable = Path::new("D:\\velo\\bin");
    let named = Some(OsStr::new("E:\\out\\audit.json"));
    assert_eq!(
        audit_path(true, named, executable),
        Some(PathBuf::from("E:\\out\\audit.json"))
    );
    assert_eq!(
        audit_path(false, named, executable),
        Some(PathBuf::from("E:\\out\\audit.json"))
    );
    assert_eq!(audit_path(true, None, executable), None);
    assert_eq!(audit_path(true, Some(OsStr::new("")), executable), None);
    assert_eq!(
        audit_path(false, None, executable),
        Some(executable.join("logs").join("settings_audit.json"))
    );
}

#[test]
fn a_blocked_request_shows_what_was_asked_what_runs_and_why() {
    let document = VeloDoc::parse(
        "[graphics]\nupscaler = \"dlss\"\nupscaler_mode = \"balanced\"\nfg_backend = \"dlss_streamline\"\nfg_multiplier = \"3x\"\n",
    );
    let radeon = SystemCaps {
        gpu_vendor: GpuVendor::Amd,
        has_streamline_dll: false,
        has_dlssg_dll: false,
        ..ALL_CAPS
    };
    let ours = pipeline_of(
        &resolve_pipeline(&PipelineIntent::from_velo(&document), &radeon),
        &document,
    );
    assert_eq!(ours.upscaler_mode, "balanced");
    assert_eq!(ours.upscaler.requested, "dlss", "{ours:#?}");
    assert_ne!(ours.upscaler.effective, "dlss", "{ours:#?}");
    assert!(ours.upscaler.blocked.is_some(), "{ours:#?}");
    let rendered = render(&Audit {
        pipeline: Some(ours.clone()),
        ..Audit::default()
    });
    assert!(
        rendered.contains(&format!(
            "\"blocked\":{{\"upscaler\":\"{}\"",
            ours.upscaler.blocked.unwrap()
        )),
        "{rendered}"
    );
    let full = pipeline_of(
        &resolve_pipeline(&PipelineIntent::from_velo(&document), &ALL_CAPS),
        &document,
    );
    assert_eq!(
        (
            full.upscaler.requested.as_str(),
            full.upscaler.effective.as_str()
        ),
        ("dlss", "dlss")
    );
    assert_eq!(
        (full.fg_backend.as_str(), full.fg_multiplier.as_str()),
        ("dlss_streamline", "x3")
    );
    assert!(
        render(&Audit {
            pipeline: Some(full),
            ..Audit::default()
        })
        .contains("\"blocked\":{}")
    );
}

#[test]
fn the_guarded_block_reports_what_the_title_holds_not_what_was_asked() {
    let displacement = |lookup_key: &str| match SETTINGS
        .iter()
        .find(|definition| definition.key == lookup_key)
        .unwrap()
        .target
    {
        Target::Field {
            at: location,
            kind: category,
        } => (location, category),
        _ => panic!("{lookup_key} is not a block field"),
    };
    let mut duplicate = vec![0u128; BLOCK_SIZE.div_ceil(16)];
    let block = duplicate.as_mut_ptr().cast::<u8>();
    for (lookup_key, value) in [
        ("global_illumination_quality", 2.0),
        ("rt_directional_shadows", 0.0),
        ("rt_local_shadows", 1.0),
        ("shadow_soft_shadows", 3.0),
        ("frame_rate", 90.0),
        ("sync_interval", 2.0),
        ("lod_scale", 1.5),
    ] {
        let (location, category) = displacement(lookup_key);
        unsafe { crate::settings::write(block, location, category, value) };
    }
    let guarded = unsafe { guarded_from(block) };
    assert_eq!(
        guarded.values,
        vec![
            ("gi", Some(2)),
            ("sun_rt", Some(0)),
            ("local_rt", Some(1)),
            ("soft_shadows", Some(3)),
            ("frame_rate", Some(90)),
            ("sync_interval", Some(2)),
        ]
    );
    assert_eq!(guarded.lod_scale, Some(1.5));
    assert_eq!(displacement("frame_rate").1, Kind::U32);
}

#[test]
fn the_render_scale_maps_back_to_its_mode_only_when_it_is_one() {
    assert_eq!(mode_label(1.0), Some("native"));
    assert_eq!(mode_label(0.77), Some("ultra quality"));
    assert_eq!(mode_label(2.0 / 3.0), Some("quality"));
    assert_eq!(mode_label(0.5), Some("performance"));
    assert_eq!(mode_label(0.9), None);
    assert_eq!(
        (
            bias_curve(-1.0, true),
            bias_curve(-1.0, false),
            bias_curve(0.5, true)
        ),
        ("nvidia", "auto", "explicit")
    );
}

#[test]
fn sparse_keys_are_exactly_the_rows_the_file_names() {
    let document = VeloDoc::parse(
        "[display]\nframe_rate = 90\n\n[graphics]\nvignette = false\n\n[raw_block]\nmap_msaa = \"on\"\n\n[overrides]\nVELO_X = \"1\"\n",
    );
    assert_eq!(
        sparse_keys(&document),
        [
            "graphics.vignette",
            "display.frame_rate",
            "raw_block.map_msaa"
        ]
    );
    assert!(sparse_keys(&VeloDoc::new()).is_empty());
}

#[test]
fn raw_block_counts_track_accepted_and_refused_entries() {
    let document = VeloDoc::parse(
        "[raw_block]\nmap_msaa = true\nmirror_quality = \"high\"\nbogus_key = \"high\"\nlighting_quality = \"insane\"\n",
    );
    assert_eq!(
        raw_block_counts(&document),
        RawBlockCounts {
            total: 4,
            refused: 2
        }
    );
    assert_eq!(
        raw_block_counts(&VeloDoc::new()),
        RawBlockCounts {
            total: 0,
            refused: 0
        }
    );
}
