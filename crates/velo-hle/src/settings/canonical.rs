use velo_game::settings::SETTINGS;
use velo_settings_core::registry::{Kind, RAW_BLOCK_REGISTRY, REGISTRY};
use velo_settings_core::toml::{self as core, VeloDoc, migrate_in_place};

use super::velo_config::{VeloDocument, VeloValue, game_setting_location};

const GRAPHICS: &str = "graphics";
const GAME: &str = "graphics.game";

const FG_KEYS: [&str; 3] = ["frame_generator", "streamline", "xess_fg"];
const LATENCY_KEYS: [&str; 2] = ["reflex", "frame_warp"];

const GAME_ALIASES: &[(&str, &str, &str)] = &[
    ("upscaler_sharpening", "graphics", "sharpening"),
    ("shadow_soft_shadows", "graphics", "soft_shadows"),
];

#[derive(Clone, Debug, Default)]
pub(super) struct Canonical {
    base: VeloDoc,
    view: VeloDocument,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Group {
    FrameGen,
    Multiplier,
    Latency,
    Upscaler,
    Tessellation,
    Game(&'static str),
}

pub(super) fn load(contents: &str) -> VeloDocument {
    let mut base = VeloDoc::parse(contents);
    migrate_in_place(&mut base);
    let filled = with_registry_defaults(&base);
    let mut resource_view = VeloDocument::parse(&filled.to_toml());
    add_engine_keys(&filled, &mut resource_view);
    let mut document = resource_view.clone();
    document.set_canonical(Canonical {
        base,
        view: resource_view,
    });
    document
}

fn with_registry_defaults(velo_doc: &VeloDoc) -> VeloDoc {
    let typed = REGISTRY
        .iter()
        .filter(|def| !matches!(def.kind, Kind::Text));
    let mut defaults = VeloDoc::new();
    for definition in typed.clone() {
        defaults.set(definition.section, definition.key, definition.default);
    }
    migrate_in_place(&mut defaults);
    let mut filled = velo_doc.clone();
    for definition in typed {
        if filled.get(definition.section, definition.key).is_none()
            && let Some(value) = defaults.get(definition.section, definition.key)
        {
            filled.set(definition.section, definition.key, value.clone());
        }
    }
    filled
}

pub(super) fn save(document: &VeloDocument) -> String {
    let (mut base, resource_view) = match document.canonical() {
        Some(canonical) => (canonical.base.clone(), canonical.view.clone()),
        None => (VeloDoc::new(), VeloDocument::new()),
    };
    let mut groups = Vec::new();
    for (section, lookup_key, value) in document.changed_since(&resource_view) {
        match group_of(&section, &lookup_key) {
            Some(group) => {
                if !groups.contains(&group) {
                    groups.push(group);
                }
            }
            None => put(&mut base, &section, &lookup_key, value.as_ref()),
        }
    }
    for group in groups {
        fold_group(&mut base, document, group);
    }
    base.to_toml()
}

fn group_of(section: &str, lookup_key: &str) -> Option<Group> {
    match (section, lookup_key) {
        (GRAPHICS, k) if FG_KEYS.contains(&k) => Some(Group::FrameGen),
        (GRAPHICS, "frame_generation") => Some(Group::Multiplier),
        (GRAPHICS, k) if LATENCY_KEYS.contains(&k) => Some(Group::Latency),
        (GRAPHICS, "upscaler") => Some(Group::Upscaler),
        (GRAPHICS, "tree_tessellation_enabled") => Some(Group::Tessellation),
        (GAME, k) => engine_game_key(k)
            .filter(|lookup_key| game_source(lookup_key).is_some())
            .map(Group::Game),
        _ => None,
    }
}

fn engine_game_key(lookup_key: &str) -> Option<&'static str> {
    SETTINGS
        .iter()
        .map(|setting| setting.key)
        .find(|option| *option == lookup_key && game_setting_location(option).0 == GAME)
}

fn game_source(lookup_key: &str) -> Option<(&'static str, &'static str)> {
    if let Some(&(_, section, canonical)) = GAME_ALIASES
        .iter()
        .find(|(alias, _, _)| *alias == lookup_key)
    {
        return Some((section, canonical));
    }
    if let Some(definition) = REGISTRY
        .iter()
        .find(|definition| definition.key == lookup_key)
    {
        return Some((definition.section, definition.key));
    }
    RAW_BLOCK_REGISTRY
        .iter()
        .find(|raw_block_registry| raw_block_registry.key == lookup_key)
        .map(|raw_block_registry| ("raw_block", raw_block_registry.key))
}

fn fold_group(velo_doc: &mut VeloDoc, document: &VeloDocument, group: Group) {
    let duplicate = |velo_doc: &mut VeloDoc, section: &str, lookup_key: &str| {
        put(
            velo_doc,
            section,
            lookup_key,
            document.get(section, lookup_key),
        )
    };
    match group {
        Group::FrameGen => {
            for lookup_key in FG_KEYS {
                duplicate(velo_doc, GRAPHICS, lookup_key);
            }
            velo_doc.remove(GRAPHICS, "fg_backend");
        }
        Group::Multiplier => {
            duplicate(velo_doc, GRAPHICS, "frame_generation");
            velo_doc.remove(GRAPHICS, "fg_multiplier");
        }
        Group::Latency => {
            for lookup_key in LATENCY_KEYS {
                duplicate(velo_doc, GRAPHICS, lookup_key);
            }
            velo_doc.remove(GRAPHICS, "latency_mode");
        }
        Group::Upscaler => match document
            .get_str(GRAPHICS, "upscaler")
            .map(|contents| contents.trim().to_ascii_lowercase())
        {
            Some(upscaler)
                if upscaler == "dlss-rr" || upscaler == "dlss_rr" || upscaler == "dlss" =>
            {
                velo_doc.set(GRAPHICS, "upscaler", "dlss");
                velo_doc.set(
                    GRAPHICS,
                    "ray_reconstruction",
                    core::VeloValue::Bool(upscaler != "dlss"),
                );
            }
            _ => duplicate(velo_doc, GRAPHICS, "upscaler"),
        },
        Group::Tessellation => {
            duplicate(velo_doc, GRAPHICS, "tree_tessellation_enabled");
            velo_doc.remove(GRAPHICS, "tree_tessellation");
        }
        Group::Game(lookup_key) => {
            velo_doc.remove(GAME, lookup_key);
            if let Some((section, canonical)) = game_source(lookup_key) {
                let mut moved = VeloDoc::new();
                put(&mut moved, GAME, lookup_key, document.get(GAME, lookup_key));
                migrate_in_place(&mut moved);
                match moved.get(section, canonical) {
                    Some(value) => velo_doc.set(section, canonical, value.clone()),
                    None => {
                        velo_doc.remove(section, canonical);
                    }
                }
            }
        }
    }
}

fn put(velo_doc: &mut VeloDoc, section: &str, lookup_key: &str, value: Option<&VeloValue>) {
    match value {
        Some(value) => velo_doc.set(section, lookup_key, to_core(value)),
        None => {
            velo_doc.remove(section, lookup_key);
        }
    }
}

fn to_core(value: &VeloValue) -> core::VeloValue {
    match value {
        VeloValue::Bool(b) => core::VeloValue::Bool(*b),
        VeloValue::Int(int) => core::VeloValue::Int(*int),
        VeloValue::Float(float) => core::VeloValue::Float(*float),
        VeloValue::Str(contents) => core::VeloValue::Str(contents.clone()),
        VeloValue::Array(items) => core::VeloValue::Array(
            items
                .iter()
                .map(|item| core::VeloValue::Str(item.clone()))
                .collect(),
        ),
    }
}

fn to_engine(value: &core::VeloValue) -> Option<VeloValue> {
    Some(match value {
        core::VeloValue::Bool(b) => VeloValue::Bool(*b),
        core::VeloValue::Int(int) => VeloValue::Int(*int),
        core::VeloValue::Float(float) => VeloValue::Float(*float),
        core::VeloValue::Str(contents) => VeloValue::Str(contents.clone()),
        _ => return None,
    })
}

fn token(velo_doc: &VeloDoc, section: &str, lookup_key: &str) -> Option<String> {
    velo_doc
        .get(section, lookup_key)?
        .scalar_text()
        .map(|contents| contents.trim().to_ascii_lowercase())
}

fn add_engine_keys(velo_doc: &VeloDoc, resource_view: &mut VeloDocument) {
    let text = |contents: &str| VeloValue::Str(contents.to_owned());
    resource_view.remove(GRAPHICS, "fg_backend");
    match token(velo_doc, GRAPHICS, "fg_backend").as_deref() {
        Some("dlss_streamline") => {
            resource_view.set(GRAPHICS, "frame_generator", text("dlss"));
            resource_view.set(GRAPHICS, "streamline", text("on"));
        }
        Some("dlss_ngx") => {
            resource_view.set(GRAPHICS, "frame_generator", text("dlss"));
            resource_view.set(GRAPHICS, "streamline", text("off"));
        }
        Some("skodar") => {
            resource_view.set(GRAPHICS, "frame_generator", text("skodar"));
            resource_view.set(GRAPHICS, "streamline", text("skodar"));
        }
        Some(backend @ ("fsr" | "xess" | "mvfg" | "off")) => {
            resource_view.set(GRAPHICS, "frame_generator", text(backend))
        }
        _ => {}
    }
    resource_view.remove(GRAPHICS, "fg_multiplier");
    if let Some(multiplier) = token(velo_doc, GRAPHICS, "fg_multiplier") {
        resource_view.set(GRAPHICS, "frame_generation", text(&multiplier));
    }
    resource_view.remove(GRAPHICS, "latency_mode");
    let latency = token(velo_doc, GRAPHICS, "latency_mode");
    let (reflex, warp) = match latency.as_deref() {
        Some("off") => (Some("off"), None),
        Some("reflex") => (Some("on"), None),
        Some("reflex_boost") => (Some("boost"), None),
        Some("frame_warp") => (Some("on"), Some("on")),
        _ => (None, None),
    };
    if let Some(reflex) = reflex {
        resource_view.set(GRAPHICS, "reflex", text(reflex));
    }
    if let Some(warp) = warp {
        resource_view.set(GRAPHICS, "frame_warp", text(warp));
    }
    if token(velo_doc, GRAPHICS, "upscaler").as_deref() == Some("dlss") {
        let rr = velo_doc
            .get(GRAPHICS, "ray_reconstruction")
            .and_then(core::VeloValue::as_bool)
            .unwrap_or_else(registry_rr_default);
        resource_view.set(
            GRAPHICS,
            "upscaler",
            text(if rr { "dlss-rr" } else { "dlss" }),
        );
    }
    if let Some(value) = velo_doc
        .get(GRAPHICS, "tree_tessellation")
        .and_then(to_engine)
    {
        resource_view.set(GRAPHICS, "tree_tessellation_enabled", value);
    }
    for setting in SETTINGS {
        let lookup_key = setting.key;
        if game_setting_location(lookup_key).0 != GAME || velo_doc.get(GAME, lookup_key).is_some() {
            continue;
        }
        let Some((section, canonical)) = game_source(lookup_key) else {
            continue;
        };
        let Some(value) = velo_doc.get(section, canonical) else {
            continue;
        };
        if let Some(value) = engine_game_value(lookup_key, value) {
            resource_view.set(GAME, lookup_key, value);
        }
    }
}

fn registry_rr_default() -> bool {
    REGISTRY
        .iter()
        .find(|definition| definition.section == GRAPHICS && definition.key == "ray_reconstruction")
        .and_then(|definition| core::parse_tolerant_bool(definition.default))
        .unwrap_or(false)
}

fn engine_game_value(lookup_key: &str, value: &core::VeloValue) -> Option<VeloValue> {
    let contents = value.scalar_text()?.trim().to_ascii_lowercase();
    match (lookup_key, contents.as_str()) {
        (_, "default") => None,
        ("hdr_tonemap", "vanilla") => Some(VeloValue::Str("game".to_owned())),
        ("upscaler_sharpening", contents)
            if contents
                .parse::<f64>()
                .is_ok_and(|this_value| this_value == 0.0) =>
        {
            Some(VeloValue::Str("off".to_owned()))
        }
        _ => to_engine(value),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::velo_config::set_game_setting;

    const CANONICAL: &str = r#"[meta]
profile = "custom"

[graphics]
upscaler = "dlss"
ray_reconstruction = true
fg_backend = "dlss_streamline"
fg_multiplier = "3x"
latency_mode = "reflex_boost"
motion_blur = false
tree_tessellation = true
sharpening = 0.5

[display]
hdr_tonemap = "vanilla"

[raw_block]
tree_quality = "high"

[controls.bindings]
jump = { key = "space", hold = false }
"#;

    fn text(document: &VeloDoc, section: &str, lookup_key: &str) -> Option<String> {
        document
            .get(section, lookup_key)
            .and_then(core::VeloValue::scalar_text)
    }

    #[test]
    fn the_engine_view_carries_every_legacy_key_the_engine_reads() {
        let resource_view = load(CANONICAL);
        let get = |section: &str, lookup_key: &str| resource_view.get_str(section, lookup_key);
        assert_eq!(get(GRAPHICS, "upscaler").as_deref(), Some("dlss-rr"));
        assert_eq!(get(GRAPHICS, "frame_generator").as_deref(), Some("dlss"));
        assert_eq!(get(GRAPHICS, "streamline").as_deref(), Some("on"));
        assert_eq!(get(GRAPHICS, "frame_generation").as_deref(), Some("3x"));
        assert_eq!(get(GRAPHICS, "reflex").as_deref(), Some("boost"));
        assert_eq!(
            resource_view.get_bool(GRAPHICS, "tree_tessellation_enabled"),
            Some(true)
        );
        assert_eq!(resource_view.get_bool(GAME, "motion_blur"), Some(false));
        assert_eq!(get(GAME, "hdr_tonemap").as_deref(), Some("game"));
        assert_eq!(
            resource_view.get_f64(GAME, "upscaler_sharpening"),
            Some(0.5)
        );
        assert_eq!(get(GAME, "tree_quality").as_deref(), Some("high"));
        for canonical in ["fg_backend", "fg_multiplier", "latency_mode"] {
            assert_eq!(resource_view.get(GRAPHICS, canonical), None, "{canonical}");
        }
    }

    #[test]
    fn saving_an_unchanged_view_keeps_the_canonical_document_value_for_value() {
        let stored = save(&load(CANONICAL));
        assert_eq!(
            VeloDoc::parse(&stored),
            VeloDoc::parse(&VeloDoc::parse(CANONICAL).to_toml())
        );
        assert!(stored.contains("jump = {"), "{stored}");
    }

    #[test]
    fn engine_edits_fold_back_into_canonical_keys_without_legacy_leftovers() {
        let mut resource_view = load(CANONICAL);
        set_game_setting(&mut resource_view, "frame_generation", "4x");
        set_game_setting(&mut resource_view, "reflex", "off");
        set_game_setting(&mut resource_view, "upscaler", "dlss");
        set_game_setting(&mut resource_view, "hdr_tonemap", "renodrt");
        set_game_setting(&mut resource_view, "motion_blur", "on");
        set_game_setting(&mut resource_view, "tree_quality", "low");
        let stored = VeloDoc::parse(&save(&resource_view));
        assert_eq!(
            text(&stored, GRAPHICS, "fg_multiplier").as_deref(),
            Some("4x")
        );
        assert_eq!(
            text(&stored, GRAPHICS, "fg_backend").as_deref(),
            Some("dlss_streamline")
        );
        assert_eq!(
            text(&stored, GRAPHICS, "latency_mode").as_deref(),
            Some("off")
        );
        assert_eq!(text(&stored, GRAPHICS, "upscaler").as_deref(), Some("dlss"));
        assert_eq!(
            text(&stored, GRAPHICS, "ray_reconstruction").as_deref(),
            Some("false")
        );
        assert_eq!(
            text(&stored, "display", "hdr_tonemap").as_deref(),
            Some("renodrt")
        );
        assert_eq!(
            text(&stored, GRAPHICS, "motion_blur").as_deref(),
            Some("true")
        );
        assert_eq!(
            text(&stored, "raw_block", "tree_quality").as_deref(),
            Some("low")
        );
        assert_eq!(
            text(&stored, GRAPHICS, "sharpening").as_deref(),
            Some("0.5")
        );
        for legacy in [
            "frame_generator",
            "streamline",
            "frame_generation",
            "reflex",
            "frame_warp",
        ] {
            assert_eq!(stored.get(GRAPHICS, legacy), None, "{legacy}");
        }
        assert_eq!(stored.section(GAME).count(), 0);
        assert!(stored.get("controls.bindings", "jump").is_some());
    }

    #[test]
    fn an_engine_edit_of_a_game_key_lands_on_its_canonical_key_and_leaves_no_game_copy() {
        let mut resource_view = load(
            "[graphics]\nmotion_blur = false\n\n[graphics.game]\nmotion_blur = \"off\"\nhdr_tonemap = \"game\"\n",
        );
        set_game_setting(&mut resource_view, "motion_blur", "on");
        set_game_setting(&mut resource_view, "hdr_tonemap", "renodrt");
        let stored = VeloDoc::parse(&save(&resource_view));
        assert_eq!(
            text(&stored, GRAPHICS, "motion_blur").as_deref(),
            Some("true")
        );
        assert_eq!(
            text(&stored, "display", "hdr_tonemap").as_deref(),
            Some("renodrt")
        );
        assert_eq!(stored.section(GAME).count(), 0);
    }

    #[test]
    fn a_new_backend_choice_replaces_the_canonical_backend() {
        let mut resource_view = load(CANONICAL);
        resource_view.set(GRAPHICS, "streamline", VeloValue::Str("off".to_owned()));
        let stored = VeloDoc::parse(&save(&resource_view));
        assert_eq!(
            text(&stored, GRAPHICS, "fg_backend").as_deref(),
            Some("dlss_ngx")
        );
        assert_eq!(
            text(&stored, GRAPHICS, "fg_multiplier").as_deref(),
            Some("3x")
        );
    }

    #[test]
    fn mvfg_round_trips_as_a_native_generator() {
        let resource_view =
            load("[graphics]\nframe_generator = \"mvfg\"\nframe_generation = \"5x\"\n");
        assert_eq!(
            resource_view
                .get_str(GRAPHICS, "frame_generator")
                .as_deref(),
            Some("mvfg")
        );
        assert!(resource_view.get_str(GRAPHICS, "streamline").is_none());
        let stored = VeloDoc::parse(&save(&resource_view));
        assert_eq!(
            text(&stored, GRAPHICS, "fg_backend").as_deref(),
            Some("mvfg")
        );
        assert_eq!(
            text(&stored, GRAPHICS, "fg_multiplier").as_deref(),
            Some("5x")
        );
        assert!(stored.get(GRAPHICS, "frame_generator").is_none());
    }

    #[test]
    fn a_legacy_file_is_read_through_its_canonical_form() {
        let resource_view = load(
            "[graphics]\nframe_generator = \"fsr\"\nframe_generation = \"2x\"\nframe_warp = true\n\n[graphics.game]\nmotion_blur = \"off\"\n",
        );
        assert_eq!(
            resource_view
                .get_str(GRAPHICS, "frame_generator")
                .as_deref(),
            Some("fsr")
        );
        assert_eq!(
            resource_view
                .get_str(GRAPHICS, "frame_generation")
                .as_deref(),
            Some("2x")
        );
        assert_eq!(
            resource_view.get_str(GRAPHICS, "frame_warp").as_deref(),
            Some("on")
        );
        assert_eq!(resource_view.get_bool(GAME, "motion_blur"), Some(false));
        let stored = VeloDoc::parse(&save(&resource_view));
        assert_eq!(
            text(&stored, GRAPHICS, "fg_backend").as_deref(),
            Some("fsr")
        );
        assert_eq!(
            text(&stored, GRAPHICS, "latency_mode").as_deref(),
            Some("frame_warp")
        );
        assert_eq!(
            text(&stored, GRAPHICS, "motion_blur").as_deref(),
            Some("false")
        );
    }
}
