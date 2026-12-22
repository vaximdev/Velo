use std::iter;
use std::sync::LazyLock;
use velo_settings::velo_config::VeloConfig;
use velo_settings_core::{
    pipeline::FgBackend,
    registry::{self, BlockKind, RAW_BLOCK_REGISTRY, REGISTRY, SearchHit, SettingId, Tab, When},
    toml::{VeloDoc, VeloValue, parse_tolerant_bool},
};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Section {
    Core,
    Display,
    Controls,
    Overlay,
    Advanced,
    PreLaunch,
    Raw,
}

impl Section {
    pub(crate) const ALL: [Self; 7] = [
        Self::Core,
        Self::Display,
        Self::Controls,
        Self::Overlay,
        Self::Advanced,
        Self::PreLaunch,
        Self::Raw,
    ];

    pub(crate) fn title(self) -> &'static str {
        match self {
            Self::Core => "Graphics",
            Self::Display => "Display & HDR",
            Self::Controls => "Controls",
            Self::Overlay => "Overlay & HUD",
            Self::Advanced => "Experimental",
            Self::PreLaunch => "Pre-Launch",
            Self::Raw => "Raw Engine Tweaks",
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum Kind {
    Choice,
    Toggle,
    Slider {
        min: i64,
        max: i64,
        step: i64,
        unit: &'static str,
    },
    Monitor,
    Preset,
    Text,
}

#[derive(Clone, Copy)]
pub(crate) struct Row {
    pub source: SearchHit,
    pub key: &'static str,
    pub title: &'static str,
    pub about: &'static str,
    pub help: &'static str,
    pub section: Section,
    pub kind: Kind,
}

pub(crate) static ROWS: LazyLock<Vec<Row>> = LazyLock::new(|| {
    let mut rows: Vec<Row> = REGISTRY
        .iter()
        .map(SearchHit::Setting)
        .chain(RAW_BLOCK_REGISTRY.iter().map(SearchHit::RawBlock))
        .map(Row::new)
        .collect();
    place_after(&mut rows, "rr_raw", "ray_reconstruction");
    place_after(&mut rows, "fg_camera", "fg_multiplier");
    rows
});

fn place_after(table_rows: &mut Vec<Row>, lookup_key: &str, neighbour: &str) {
    let Some(origin) = table_rows
        .iter()
        .position(|table_row| table_row.key == lookup_key)
    else {
        return;
    };
    let table_row = table_rows.remove(origin);
    let location = table_rows
        .iter()
        .position(|table_row| table_row.key == neighbour)
        .map_or(origin, |value| value + 1);
    table_rows.insert(location, table_row);
}

fn about(lookup_key: &str) -> &'static str {
    match lookup_key {
        "fg_backend" => {
            "Auto picks for you: Streamline (Skodar) on RTX 40/50 with DLSS (RTX 20/30 too once the MFG Unlocker is installed), XeSS when XeSS is the upscaler, and FSR on AMD, Intel and everything else. Streamline (Skodar) is NVIDIA DLSS frame generation with multi-frame. DLSS NGX is the older NVIDIA path, 2x only. MVFG is the engine's own generator, 2x to 6x on any GPU. FSR runs on any GPU at 2x. XeSS reaches 4x on Intel Arc."
        }
        "fg_multiplier" => {
            "How many frames are shown for each rendered frame. 2x works on every backend. 3x and up need Streamline (Skodar) on RTX 50 (or the MFG Unlocker on RTX 40), MVFG, or XeSS on Intel Arc. On RTX 20/30, Streamline (Skodar) needs the MFG Unlocker in bin/mfg even at 2x; without it Auto uses FSR."
        }
        "ray_reconstruction" => {
            "DLSS Ray Reconstruction cleans up ray-traced lighting and reflections with NVIDIA's AI denoiser. Needs an RTX GPU and DLSS as the upscaler."
        }
        "rr_raw" => {
            "Sharper, cleaner ray-traced reflections: raw reflection rays go straight to DLSS Ray Reconstruction. Needs an NVIDIA RTX GPU; on AMD, Intel and GTX cards it stays inactive, also inside the PS5 Pro and High-End PC presets that ship with it. One click wires the whole combo: DLSS + Ray Reconstruction + RT Quality (Crisp) + Raw Reflections, with the legacy RR blend switched off. Turning it off leaves the rest alone."
        }
        "fg_camera" => {
            "Camera data sent to DLSS Frame Generation. Projection avoids pan ghosting; Synced (GPU) uses render-frame matrices to reduce character warble; Real uses legacy CPU camera."
        }
        "ds_ps5_feel" => {
            "Uses PS5 engine and shake tuning on PlayStation DualSense controllers only. Auto leaves Xbox controllers on stock Xbox rumble."
        }
        "rt_gi_ultra" => {
            "Higher-quality ray-traced indirect light, the bounce lighting in shade and interiors. Costs GPU time and video memory, so it suits high-end cards."
        }
        _ => "",
    }
}

impl Row {
    fn new(source: SearchHit) -> Self {
        let (section, category, when) = match source {
            SearchHit::Setting(definition) => {
                let section = match definition.tab {
                    Tab::Graphics if definition.id == SettingId::StreamBudget => Section::PreLaunch,
                    Tab::Graphics => Section::Core,
                    Tab::Experimental if definition.id == SettingId::RrRaw => Section::Core,
                    Tab::DisplayHdr => Section::Display,
                    Tab::Controls => Section::Controls,
                    Tab::OverlayHud => Section::Overlay,
                    Tab::Experimental => Section::Advanced,
                    Tab::PreLaunch => Section::PreLaunch,
                };
                let category = match (definition.id, definition.kind) {
                    (SettingId::Monitor, _) => Kind::Monitor,
                    (SettingId::GraphicsPreset, _) => Kind::Preset,
                    (_, registry::Kind::Bool) => Kind::Toggle,
                    (_, registry::Kind::IntRange { max: maximum, .. }) if maximum > 10_000 => {
                        Kind::Text
                    }
                    (
                        _,
                        registry::Kind::IntRange {
                            min: minimum,
                            max: maximum,
                            step,
                            unit,
                        },
                    ) => {
                        let minimum = if definition.id == SettingId::FirstPersonFov {
                            minimum - 1
                        } else {
                            minimum
                        };
                        Kind::Slider {
                            min: minimum,
                            max: maximum,
                            step,
                            unit,
                        }
                    }
                    (_, registry::Kind::Text) => Kind::Text,
                    _ => Kind::Choice,
                };
                (section, category, definition.when)
            }
            SearchHit::RawBlock(raw_block) => (Section::Raw, Kind::Choice, raw_block.when),
        };
        let help = match when {
            When::Live => "Can be changed in F10 during play.",
            When::FrameReset => "Takes effect when the game resets the renderer.",
            When::Restart => "Takes effect on game restart.",
        };
        Self {
            source,
            key: source.key(),
            title: source.label(),
            about: about(source.key()),
            help,
            section,
            kind: category,
        }
    }

    pub(crate) fn listed(self) -> bool {
        self.key != "rr_rt_blend"
    }

    pub(crate) fn grants_addon(self) -> bool {
        matches!(
            self.source,
            SearchHit::Setting(def)
                if matches!(def.id, SettingId::UltimateEdition | SettingId::ViceCityPack)
        )
    }

    pub(crate) fn location(self) -> (&'static str, &'static str) {
        match self.source {
            SearchHit::Setting(definition) => (definition.section, definition.key),
            SearchHit::RawBlock(raw_block) => ("raw_block", raw_block.key),
        }
    }

    pub(crate) fn default(self) -> &'static str {
        match self.source {
            SearchHit::Setting(definition) => definition.default,
            SearchHit::RawBlock(_) => "default",
        }
    }

    pub(crate) fn value(self, document: &VeloDoc) -> String {
        let (section, lookup_key) = self.location();
        let Some(value) = document.get(section, lookup_key) else {
            return self.default().into();
        };
        if matches!(self.kind, Kind::Toggle) {
            return if value.as_bool().unwrap_or(self.default() == "on") {
                "on"
            } else {
                "off"
            }
            .into();
        }
        if let VeloValue::Array(items) = value {
            return items
                .iter()
                .filter_map(VeloValue::as_str)
                .collect::<Vec<_>>()
                .join(", ");
        }
        value.scalar_text().unwrap_or_else(|| self.default().into())
    }

    #[cfg(test)]
    pub(crate) fn get(self, config: &VeloConfig) -> String {
        self.value(&config.document())
    }

    pub(crate) fn accepts(self, contents: &str) -> bool {
        match self.source {
            SearchHit::Setting(definition) if definition.id == SettingId::ExtraIds => {
                valid_extra_ids(contents)
            }
            SearchHit::Setting(definition) => definition.accepts(contents),
            SearchHit::RawBlock(raw_definition) => {
                contents == "default" || raw_definition.accepts(contents)
            }
        }
    }

    pub(crate) fn set(self, config: &mut VeloConfig, contents: &str) {
        if !self.accepts(contents) {
            return;
        }
        if matches!(self.source, SearchHit::Setting(def) if def.id == SettingId::ControlPreset)
            && contents != "custom"
        {
            config.apply_controls_preset(contents);
        }
        let (section, lookup_key) = self.location();
        config.edit_document(|document| {
            let value = match self.source {
                SearchHit::Setting(definition) if definition.id == SettingId::ExtraIds => {
                    VeloValue::Array(
                        contents
                            .split(',')
                            .map(str::trim)
                            .filter(|identifier| !identifier.is_empty())
                            .map(VeloValue::from)
                            .collect(),
                    )
                }
                SearchHit::RawBlock(_) if contents == "default" => {
                    document.remove(section, lookup_key);
                    return;
                }
                SearchHit::RawBlock(definition) if definition.kind == BlockKind::Bool => {
                    VeloValue::Bool(parse_tolerant_bool(contents).unwrap_or_default())
                }
                _ => contents.into(), // The shared migration normalizes the on-disk type.
            };
            document.set(section, lookup_key, value);
        });
    }

    pub(crate) fn choices(self) -> Vec<(String, String)> {
        let tokens: Vec<String> = match self.source {
            SearchHit::Setting(definition) => match definition.kind {
                registry::Kind::Enum(values) => {
                    values.iter().map(|choice| choice.text.into()).collect()
                }
                registry::Kind::FloatStep { values } => values.iter().map(f64::to_string).collect(),
                registry::Kind::Bool => ["off".into(), "on".into()].into(),
                _ => vec![],
            },
            SearchHit::RawBlock(raw_block) => iter::once("default".into())
                .chain(raw_block.choices.iter().map(|choice| choice.text.into()))
                .collect(),
        };
        tokens
            .into_iter()
            .map(|token| {
                let label = self.label(&token);
                (token, label)
            })
            .collect()
    }

    pub(crate) fn label(self, contents: &str) -> String {
        if let Kind::Slider { unit, .. } = self.kind {
            return match (self.key, contents, unit) {
                ("first_person_fov", "0", _) => "Default".into(),
                ("frame_rate", "0", _) => "Uncapped".into(),
                ("hdr_peak_nits", "0", _) => "Auto (EDID)".into(),
                (_, _, "") => contents.into(),
                _ => format!("{contents} {unit}"),
            };
        }
        if self.key == "hdr_brightness"
            && let Ok(value) = contents.parse::<f64>()
        {
            return format!("{value:.2}×");
        }
        if self.key == "fg_backend"
            && let Some(backend) = FgBackend::from_token(contents)
        {
            return backend.label().into();
        }
        match contents {
            "vanilla" | "game" if self.key == "hdr_tonemap" => "Vanilla (Game)".into(),
            "projection" if self.key == "fg_camera" => "Projection (Default)".into(),
            "synced" if self.key == "fg_camera" => "Synced (GPU)".into(),
            "real" if self.key == "fg_camera" => "Real (CPU)".into(),
            "renodrt" => "RenoDRT".into(),
            "renodx" => "RenoDX".into(),
            "psychov" => "PsychoV".into(),
            "frame_warp" => "Frame Warp (Exp.)".into(),
            "dlss" => "DLSS".into(),
            "fsr" => "FSR".into(),
            "xess" => "XeSS".into(),
            "dittosr" => "DittoSR".into(),
            "match_monitor" => "Match monitor".into(),
            "auto_vrr" => "Auto VRR".into(),
            "nis" => "NIS".into(),
            "cas" => "CAS".into(),
            "fp8" | "fp16" => contents.to_ascii_uppercase(),
            raw_value if self.key == "fg_multiplier" && raw_value.ends_with('x') => {
                raw_value.replace('x', "×")
            }
            raw_value if self.key == "resolution" => raw_value.replace('x', "×"),
            raw_value => raw_value
                .replace(['_', '-'], " ")
                .split_whitespace()
                .map(|data_word| {
                    let mut chars = data_word.chars();
                    chars.next().map_or_else(String::new, |char| {
                        char.to_uppercase().chain(chars).collect::<String>()
                    })
                })
                .collect::<Vec<_>>()
                .join(" "),
        }
    }
}

pub(crate) fn valid_extra_ids(contents: &str) -> bool {
    contents.trim().is_empty()
        || contents.split(',').all(|identifier| {
            let identifier = identifier.trim();
            (4..=20).contains(&identifier.len())
                && identifier.bytes().all(|byte| byte.is_ascii_alphanumeric())
        })
}

pub(crate) fn index(lookup_key: &str) -> usize {
    ROWS.iter()
        .position(|table_row| table_row.key == lookup_key)
        .unwrap_or_else(|| panic!("missing row {lookup_key}"))
}
