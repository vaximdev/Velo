use super::rows::{self, ROWS};
use velo_settings::velo_config::VeloConfig;
use velo_settings_core::toml::VeloDoc;

pub(crate) const PILL: &str = "Beer RR (Crisp Reflections)";
pub(crate) const NEEDS_RTX: &str =
    "Beer RR needs an NVIDIA RTX GPU (it runs on DLSS Ray Reconstruction)";
pub(crate) const INACTIVE: &str = "Inactive: needs RTX + DLSS + Ray Reconstruction";

fn value(document: &VeloDoc, lookup_key: &str) -> String {
    ROWS[rows::index(lookup_key)].value(document)
}

pub(crate) fn is_on(document: &VeloDoc) -> bool {
    value(document, "rr_raw") == "on"
}

pub(crate) fn note(rt_quality: &str) -> String {
    format!(
        "Beer RR enabled: DLSS + Ray Reconstruction + RT Quality ({}) + Raw Reflections",
        ROWS[rows::index("rt_ultra")].label(rt_quality)
    )
}

pub(crate) fn enable(config: &mut VeloConfig) -> String {
    let rt_quality = match value(&config.document(), "rt_ultra").as_str() {
        "off" => "crisp".to_owned(),
        retained => retained.to_owned(),
    };
    for (lookup_key, desired) in [
        ("upscaler", "dlss"),
        ("ray_reconstruction", "on"),
        ("rt_ultra", rt_quality.as_str()),
        ("rr_rt_blend", "off"),
        ("rr_raw", "on"),
    ] {
        ROWS[rows::index(lookup_key)].set(config, desired);
    }
    note(&rt_quality)
}
