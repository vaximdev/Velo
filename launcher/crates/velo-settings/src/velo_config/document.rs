use super::*;
use std::collections::BTreeSet;
use velo_settings_core::{
    pipeline::{FgBackend, LatencyMode, PipelineIntent},
    registry::{Backend, RAW_BLOCK_REGISTRY, REGISTRY, SettingId},
    toml::{VeloDoc, VeloValue, migrate_in_place},
};

const SECTIONS: &[&str] = &[
    "",
    "meta",
    "display",
    "graphics",
    "graphics.game",
    "controls",
    "controls.bindings",
    "addons",
    "ui",
    "launcher",
    "updates",
    "mods",
    "achievements",
    "overrides",
    "raw_block",
];

fn remove_override_spellings(document: &mut VeloDoc, section: &str, lookup_key: &str) {
    if section != "overrides" {
        return;
    }
    let spellings: Vec<String> = document
        .section(section)
        .map(|(spelling, _)| spelling)
        .filter(|spelling| spelling.eq_ignore_ascii_case(lookup_key))
        .map(str::to_owned)
        .collect();
    for spelling in spellings {
        document.remove(section, &spelling);
    }
}

fn project_changes(target: &mut VeloDoc, earlier: &VeloDoc, later: &VeloDoc, section: &str) {
    for (lookup_key, _) in earlier.section(section) {
        if later.get(section, lookup_key).is_none() {
            remove_override_spellings(target, section, lookup_key);
            target.remove(section, lookup_key);
        }
    }
    for (lookup_key, value) in later.section(section) {
        if earlier.get(section, lookup_key) != Some(value) {
            remove_override_spellings(target, section, lookup_key);
            target.set(section, lookup_key, value.clone());
        }
    }
}

fn legacy_value(value: &VeloValue) -> Option<TomlValue> {
    Some(match value {
        VeloValue::Bool(value) => TomlValue::Bool(*value),
        VeloValue::Int(value) => TomlValue::Int(*value),
        VeloValue::Float(value) => TomlValue::Float(*value),
        VeloValue::Str(value) => TomlValue::Str(value.clone()),
        VeloValue::Array(values) => TomlValue::Array(
            values
                .iter()
                .map(|value| value.as_str().map(str::to_owned))
                .collect::<Option<_>>()?,
        ),
        _ => return None,
    })
}

impl VeloConfig {
    /// Provide the structured document and a typed view for existing launcher services.
    pub fn from_document(mut doc: VeloDoc) -> Self {
        migrate_in_place(&mut doc);
        let mut config = Self::default();
        config.controls.bindings_rev = 0;
        for &section in SECTIONS {
            for (lookup_key, value) in doc.section(section) {
                if let Some(value) = legacy_value(value) {
                    config.apply_parsed_entry(section, lookup_key, value);
                }
            }
        }
        let intent = PipelineIntent::from_velo(&doc);
        if intent.ray_reconstruction && config.graphics.upscaler == "dlss" {
            config.graphics.upscaler = "dlss-rr".into();
        }
        config.graphics.frame_generation = intent.fg_multiplier.as_str().into();
        let (generator, streamline) = match intent.fg_backend {
            FgBackend::Auto => ("dlss", "auto"),
            FgBackend::Off => ("off", "auto"),
            FgBackend::DlssStreamline => ("dlss", "on"),
            FgBackend::DlssNgx => ("dlss", "off"),
            FgBackend::Fsr => ("fsr", "auto"),
            FgBackend::Xess => ("xess", "auto"),
            FgBackend::Mvfg => ("mvfg", "auto"),
        };
        config.graphics.frame_generator = generator.into();
        config.graphics.streamline = streamline.into();
        if intent.fg_backend == FgBackend::Xess {
            config.graphics.xess_fg = intent.fg_multiplier.as_str().into();
        }
        let (reflex, warp) = match intent.latency_mode {
            LatencyMode::Off => ("off", "off"),
            LatencyMode::Reflex => ("on", "off"),
            LatencyMode::ReflexBoost => ("boost", "off"),
            LatencyMode::FrameWarp => ("on", "on"),
        };
        config.graphics.reflex = reflex.into();
        config.graphics.frame_warp = warp.into();

        // These values are still read by legacy launcher services and reports.
        for definition in REGISTRY.iter().filter(|def| {
            def.section == "graphics"
                && def.id != SettingId::TreeTessellation
                && matches!(def.backend, Backend::GameBlock { .. })
        }) {
            if let Some(value) = doc
                .get(definition.section, definition.key)
                .and_then(VeloValue::scalar_text)
            {
                config.graphics.game.insert(definition.key.into(), value);
            }
        }
        for definition in RAW_BLOCK_REGISTRY {
            if let Some(value) = doc
                .get("raw_block", definition.key)
                .and_then(VeloValue::scalar_text)
            {
                config.graphics.game.insert(definition.key.into(), value);
            }
        }
        config.dedup_canonical_game_keys();
        config.ui.check_updates = config.updates.check_on_startup;
        config.migrate_legacy_controls_bindings();
        config.document = Some(doc);
        config
    }

    pub fn document(&self) -> VeloDoc {
        let mut doc = self.document.clone().unwrap_or_default();
        let baseline = self
            .document
            .as_ref()
            .map_or_else(Self::default, |source| Self::from_document(source.clone()));
        // Apply only changes made through the compatibility view. The source owns
        // canonical values, absent settings and tables the typed view cannot represent.
        let earlier = baseline.compatibility_projection();
        let later = self.compatibility_projection();
        for section in SECTIONS.iter().copied().chain(
            baseline
                .extra_sections
                .keys()
                .chain(self.extra_sections.keys())
                .map(String::as_str),
        ) {
            project_changes(&mut doc, &earlier, &later, section);
        }
        if !self.controls.bindings.is_empty()
            && earlier
                .section("controls.bindings")
                .ne(later.section("controls.bindings"))
        {
            doc.set(
                "controls",
                "bindings_rev",
                VeloValue::Int(i64::from(
                    self.controls.bindings_rev.max(CONTROLS_BINDINGS_REV),
                )),
            );
        }
        doc
    }

    fn compatibility_projection(&self) -> VeloDoc {
        let mut output = ConfigOutput::Document {
            doc: VeloDoc::new(),
            section: String::new(),
        };
        self.write_fields(&mut output);
        let ConfigOutput::Document {
            doc: mut document, ..
        } = output
        else {
            unreachable!()
        };
        migrate_in_place(&mut document);
        document
    }

    /// Returns true if any `(section, key)` was modified differently by both `self` and `disk`
    /// relative to `previous`.
    pub fn has_rebase_conflict(&self, previous: &Self, disk: &Self) -> bool {
        let earlier = previous.document();
        let mine = self.document();
        let latest = disk.document();
        let sections: BTreeSet<&str> = SECTIONS
            .iter()
            .copied()
            .chain(previous.extra_sections.keys().map(String::as_str))
            .chain(self.extra_sections.keys().map(String::as_str))
            .chain(disk.extra_sections.keys().map(String::as_str))
            .collect();
        for section in sections {
            let keys: BTreeSet<&str> = earlier
                .section(section)
                .map(|(k, _)| k)
                .chain(mine.section(section).map(|(k, _)| k))
                .chain(latest.section(section).map(|(k, _)| k))
                .collect();
            for lookup_key in keys {
                let get_result = earlier.get(section, lookup_key);
                let result = mine.get(section, lookup_key);
                let outcome = latest.get(section, lookup_key);
                if result != get_result && outcome != get_result && result != outcome {
                    return true;
                }
            }
        }
        false
    }

    /// Keep local edits while retaining unrelated changes made by an external writer.
    pub fn rebase_document(&mut self, previous: &Self, disk: &Self) {
        let earlier = previous.document();
        let mine = self.document();
        let mut latest = disk.document();
        for section in SECTIONS.iter().copied().chain(
            previous
                .extra_sections
                .keys()
                .chain(self.extra_sections.keys())
                .map(String::as_str),
        ) {
            project_changes(&mut latest, &earlier, &mine, section);
        }
        *self = Self::from_document(latest);
    }

    pub fn edit_document(&mut self, change: impl FnOnce(&mut VeloDoc)) {
        let mut doc = self.document();
        change(&mut doc);
        *self = Self::from_document(doc);
    }
}
