/// The tested options' places: tab, then its sections and their keys. A
/// key that is not an option is passed over; `*style` is the menu's style.
const LAYOUT: &[(&str, &[(&str, &[&str])])] = &[
    (
        "look.tab.display",
        &[
            (
                "look.section.output",
                &[
                    "*console",
                    "+display_mode",
                    "resolution",
                    "frame_rate",
                    "sync_interval",
                ],
            ),
            ("look.section.image", &["gamma", "exposure"]),
            ("look.section.language", &["language"]),
            ("look.section.output", &["+stretch"]),
            (
                "look.section.menu",
                &["*style", "*see", "*text", "*export", "*import", "*restart"],
            ),
        ],
    ),
    (
        "look.tab.controls",
        &[
            (
                "look.section.mouse",
                &["+sensitivity", "+invert_y", "+wheel_invert"],
            ),
            (
                "look.section.camera",
                &["first_person", "first_person_fov", "+vehicle_auto_center"],
            ),
            ("look.section.vehicle", &["*keyboard_driving"]),
            (
                "look.section.pad",
                &["+controls", "+mixed_input", "+prompts", "+ds_triggers"],
            ),
        ],
    ),
    (
        "look.tab.hud",
        &[
            ("look.section.indicators", &["+advisor"]),
            (
                "look.section.panels",
                &[
                    "+panel_shown",
                    "+perf_overlay",
                    "+perf_overlay_style",
                    "+panel_corner",
                    "+panel_scale",
                    "+panel_opacity",
                    "+panel_color",
                    "+shader_toast",
                ],
            ),
            ("look.section.panel_small", &["+panel_small_detail"]),
        ],
    ),
    (
        "look.tab.memory",
        &[(
            "look.section.memory",
            &["+stream_budget", "+card_budget", "nvapi_cvv"],
        )],
    ),
    (
        "look.tab.upscaling",
        &[
            (
                "look.section.upscaler",
                &[
                    "upscaler",
                    "scaling_mode",
                    "upscaler_mode",
                    "upscaler_sharpening",
                ],
            ),
            ("look.section.detail", &["taa", "texture_detail"]),
        ],
    ),
    (
        "look.tab.frames",
        &[
            (
                "look.section.generation",
                &["frame_generation", "frame_generator", "+fg_backend"],
            ),
            ("look.section.compat", &["+mfg_unlocker"]),
            ("look.section.latency", &["reflex"]),
            (
                "look.section.blur",
                &[
                    "motion_blur",
                    "motion_blur_limit",
                    "motion_blur_scale",
                    "+depth_of_field",
                    "+aim_vignette",
                    "+weather_fix",
                    "+rain_fix",
                ],
            ),
        ],
    ),
];

/// The untested options' tabs, by their keys.
const UNTESTED_TABS: [&str; 4] = [
    "look.tab.quality",
    "look.tab.shadows",
    "look.tab.textures",
    "look.tab.water",
];

pub(super) fn layout_tab(lookup_key: &str) -> Option<&'static str> {
    LAYOUT
        .iter()
        .find(|(_, sections)| sections.iter().any(|(_, keys)| keys.contains(&lookup_key)))
        .map(|(name, _)| *name)
}

pub(super) fn untested_tab_name(lookup_key: &str) -> &'static str {
    UNTESTED_TABS[untested_tab(lookup_key)]
}

pub(super) const OTHER_TAB: &str = LAYOUT[0].0;

fn untested_tab(lookup_key: &str) -> usize {
    if lookup_key.contains("shadow") || lookup_key.starts_with("rt_") {
        1
    } else if lookup_key.starts_with("water") || lookup_key.starts_with("volumetrics") {
        3
    } else if lookup_key.starts_with("tex_")
        || lookup_key.contains("lod")
        || lookup_key.contains("texture")
        || lookup_key.contains("mip")
        || lookup_key.contains("cull")
        || lookup_key.contains("decoration")
    {
        2
    } else {
        0
    }
}
