use crate::*;
pub const V06: &str = "v0.6";
pub const V07: &str = "v0.7";
pub const V08: &str = "v0.8";
pub const V06_V3: &str = "516ab4598a7ffec2cd3be7a88606a6dc07d7fd79845cc230afef5a9852207405";
pub const V06_ZEN: &str = "5d0e3b2dc0fe6e9b36a988041c08bc15e5d77393da1495e5be8fdcb29d0a4764";

pub const REQUIREMENT: &str =
    "This launcher requires a v1.0.x (or compatible v0.8.x, v0.7.x or v0.6.x) runtime install.";

/// Parse an engine version tag (`"v0.7.0"`, `"0.7.1-rc1"`, `"v0.7"`, `"v0.6.3"`, etc.) into semver.
pub fn parse_engine_version(marker: &str) -> Option<semver::Version> {
    let trimmed = marker.trim();
    let stripped = trimmed
        .strip_prefix('v')
        .or_else(|| trimmed.strip_prefix('V'))
        .unwrap_or(trimmed);
    if let Ok(v) = semver::Version::parse(stripped) {
        return Some(v);
    }
    // Support short major.minor tags like "v0.6", "v0.7", "v0.6-rc1", "v0.7-dev"
    let (core, remainder) = match stripped.find(['-', '+']) {
        Some(index) => (&stripped[..index], &stripped[index..]),
        None => (stripped, ""),
    };
    let mut pieces = core.split('.');
    let major = pieces.next()?.parse::<u64>().ok()?;
    let minor = pieces.next()?.parse::<u64>().ok()?;
    if pieces.next().is_some() {
        return None;
    }
    semver::Version::parse(&format!("{major}.{minor}.0{remainder}")).ok()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EngineCompat {
    /// v0.8.x, and v1.0.x, which is the same runtime under Velo's own number.
    V08(semver::Version),
    V07(semver::Version),
    V06Legacy(semver::Version),
    Unsupported(String),
}

impl EngineCompat {
    /// Runtimes of one series can use each other's shader packs.
    pub fn native_series(&self) -> Option<(u64, u64)> {
        match self {
            EngineCompat::V08(_) => Some((0, 8)),
            EngineCompat::V07(_) => Some((0, 7)),
            EngineCompat::V06Legacy(_) | EngineCompat::Unsupported(_) => None,
        }
    }

    pub fn is_native(&self) -> bool {
        self.native_series().is_some()
    }
}

pub fn check_engine_version(marker: &str) -> EngineCompat {
    match parse_engine_version(marker) {
        Some(engine_version)
            if matches!(
                (engine_version.major, engine_version.minor),
                (1, 0) | (0, 8)
            ) =>
        {
            EngineCompat::V08(engine_version)
        }
        Some(engine_version) if engine_version.major == 0 && engine_version.minor == 7 => {
            EngineCompat::V07(engine_version)
        }
        Some(engine_version) if engine_version.major == 0 && engine_version.minor == 6 => {
            EngineCompat::V06Legacy(engine_version)
        }
        _ => EngineCompat::Unsupported(marker.trim().to_string()),
    }
}

pub fn canonical(marker: &str) -> &str {
    match check_engine_version(marker) {
        EngineCompat::V08(_) => V08,
        EngineCompat::V07(_) => V07,
        EngineCompat::V06Legacy(_) => V06,
        EngineCompat::Unsupported(_) => marker,
    }
}

/// Identifies a known CPU variant leaf binary.
/// For v0.7.x builds, SHA-256 pinning is unlocked (any valid rebuilt binary is accepted);
/// for legacy v0.6.x pin checks, `identify_pinned` preserves strict hash matching.
pub fn identify(version: &str, leaf: &str, sha: &str) -> Option<&'static str> {
    match check_engine_version(version) {
        EngineCompat::V08(_) | EngineCompat::V07(_) => match leaf {
            "velo.exe" => Some("x86-64-v3"),
            "velo-znver5.exe" => Some("znver5"),
            "velo-alderlake.exe" => Some("alderlake"),
            _ => None,
        },
        EngineCompat::V06Legacy(_) => match (leaf, sha) {
            ("velo.exe", V06_V3) => Some("x86-64-v3"),
            ("velo-znver5.exe", V06_ZEN) => Some("znver5"),
            ("velo-alderlake.exe", _) if crate::hash(sha) => Some("alderlake"),
            _ => None,
        },
        EngineCompat::Unsupported(_) => None,
    }
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Index {
    pub release: String,
    pub commit: String,
    pub universal_zip: Option<String>,
    pub files: Map<String>,
}
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Mapping {
    pub key: String,
    pub env: String,
    pub skip: String,
    pub values: Map<String>,
}
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Quality {
    pub source: String,
    pub sha256: String,
    pub launcher: Map<String>,
    pub game: Map<String>,
}
impl Quality {
    // Compile Frontier's wildcard resets once per release. Only preset-owned
    // keys participate, so applying a preset never resets unrelated settings.
    fn complete(presets: &mut Map<Self>) {
        // Fix Cinematic (High End PC) preset self-conflict:
        // remove sync_interval = 2 alongside frame_generation = 2x,
        // and remove clamped alpha_transmission = ultra.
        if let Some(cinematic) = presets.get_mut("Cinematic") {
            cinematic.game.remove("sync_interval");
            cinematic.game.remove("alpha_transmission");
        }
        let mut launcher = Map::new();
        let mut game = Map::new();
        for preset in presets.values() {
            for lookup_key in preset.launcher.keys() {
                launcher.insert(lookup_key.clone(), String::from("default"));
            }
            for lookup_key in preset.game.keys() {
                game.insert(lookup_key.clone(), String::from("default"));
            }
        }
        // Keep sync_interval and alpha_transmission in the preset reset set so switching
        // presets cleanly clears any stale values from older installs.
        game.entry("sync_interval".into())
            .or_insert_with(|| String::from("default"));
        game.entry("alpha_transmission".into())
            .or_insert_with(|| String::from("default"));
        for preset in presets.values_mut() {
            let mut options = launcher.clone();
            let mut settings = game.clone();
            options.append(&mut preset.launcher);
            settings.append(&mut preset.game);
            preset.launcher = options;
            preset.game = settings;
        }
    }

    /// Replace every preset-owned value, including resets for omitted keys.
    pub fn patch(&self, options: &mut Map<String>, game: &mut Map<String>) {
        options.extend(self.launcher.clone());
        game.extend(self.game.clone());
    }
}
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Plan {
    pub sources: Map<String>,
    pub defaults: Map<String>,
    pub inherit: Vec<String>,
    pub options: Map<[String; 2]>,
    pub shipped: Map<String>,
    pub mapping: Vec<Mapping>,
    pub computed: Map<String>,
    pub protocol: String,
    pub title: String,
    pub paths: Map<String>,
}
pub struct Legacy {
    pub quality: Map<Quality>,
    pub index: Index,
    pub catalog: Catalog,
    pub rules: Conflicts,
    pub plan: Plan,
    pub preset: Preset,
}
pub fn load() -> Result<Legacy> {
    load_for(V06)
}
pub fn load_for(release: &str) -> Result<Legacy> {
    let compat = check_engine_version(release);
    ensure!(
        matches!(
            compat,
            EngineCompat::V08(_) | EngineCompat::V07(_) | EngineCompat::V06Legacy(_)
        ),
        REQUIREMENT
    );
    macro_rules! embedded {
        ($name:literal) => {
            include_bytes!(concat!("../../../compat/v0.6/", $name)).as_slice()
        };
    }
    let signed = embedded!("index.sha256");
    ed25519_dalek::VerifyingKey::from_bytes(embedded!("fixture.pub").try_into()?)?.verify_strict(
        signed,
        &ed25519_dalek::Signature::from_bytes(embedded!("index.sig").try_into()?),
    )?;
    macro_rules! read {
        ($name:literal) => {{
            let b = embedded!($name);
            ensure!(
                std::str::from_utf8(signed)?
                    .lines()
                    .any(|l| l == format!("{}  {}", digest(b), $name))
            );
            parse(b)?
        }};
    }
    let mut quality = read!("quality.json");
    Quality::complete(&mut quality);
    let mut index: Index = read!("manifest.json");
    let catalog: Catalog = read!("settings-schema.json");
    ensure!(index.release == V06 && catalog.release == V06);
    let (v3, zen) = (V06_V3, V06_ZEN);
    ensure!(v3 != zen && hash(v3) && hash(zen));
    for (file_path, token, pin) in [
        ("bin/velo.exe", "V06_V3", v3),
        ("bin/velo-znver5.exe", "V06_ZEN", zen),
    ] {
        let slot = index.files.get_mut(file_path).context("missing v0.6 pin")?;
        ensure!(slot == token);
        *slot = pin.into();
    }
    let legacy = Legacy {
        quality,
        index,
        catalog,
        rules: read!("conflicts.json"),
        plan: read!("launch-plan.json"),
        preset: read!("preset.json"),
    };
    let this_catalog = &legacy.catalog;
    ensure!(
        this_catalog.release == V06
            && legacy.index.commit == this_catalog.commit
            && legacy.index.release == this_catalog.release
            && legacy
                .index
                .files
                .get("bin/velo.exe")
                .is_some_and(|file| identify(V06, "velo.exe", file).is_some())
            && legacy
                .index
                .files
                .get("bin/velo-znver5.exe")
                .is_some_and(|file| identify(V06, "velo-znver5.exe", file).is_some())
    );
    this_catalog.validate()?;
    this_catalog.rules(&legacy.rules)?;
    this_catalog.preset(&legacy.preset)?;
    Ok(legacy)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn semver_engine_compat_unlocks_v07_and_keeps_v06_while_rejecting_v05() {
        assert!(matches!(
            check_engine_version("v0.7.0"),
            EngineCompat::V07(_)
        ));
        assert!(matches!(
            check_engine_version("v0.7.4-hotfix.1"),
            EngineCompat::V07(_)
        ));
        assert!(matches!(
            check_engine_version("0.7.99"),
            EngineCompat::V07(_)
        ));
        assert!(matches!(
            check_engine_version("v0.6.3"),
            EngineCompat::V06Legacy(_)
        ));
        assert!(matches!(
            check_engine_version("v0.5.3"),
            EngineCompat::Unsupported(_)
        ));
        assert!(matches!(
            check_engine_version("v0.9.0"),
            EngineCompat::Unsupported(_)
        ));
        assert!(load_for("v0.7.0").is_ok());
        assert!(load_for("v0.7.2-rc1").is_ok());
        assert!(load_for("v0.6.0").is_ok());
        assert!(load_for("v0.5.3").is_err());
        assert_eq!(
            identify("v0.7.0", "velo-alderlake.exe", "anyhash"),
            Some("alderlake")
        );
        assert_eq!(
            identify("v0.7.0", "velo-znver5.exe", "anyhash"),
            Some("znver5")
        );
        assert_eq!(identify("v0.7.0", "velo.exe", "anyhash"), Some("x86-64-v3"));
    }

    #[test]
    fn v08_runtimes_are_native_while_v07_and_v06_stay_supported() {
        for marker in [
            "v0.8.0",
            "0.8.1",
            "v0.8.1-hotfix.1",
            "v0.8.0-rc1",
            "v0.8",
            "v1.0.0",
            "1.0.0",
            "V1.0.0",
            "v1.0.3",
        ] {
            let compat = check_engine_version(marker);
            assert!(matches!(compat, EngineCompat::V08(_)), "{marker}");
            assert!(compat.is_native(), "{marker}");
            assert_eq!(compat.native_series(), Some((0, 8)), "{marker}");
            assert_eq!(canonical(marker), V08, "{marker}");
            assert!(load_for(marker).is_ok(), "{marker}");
            assert_eq!(
                identify(marker, "velo.exe", "anyhash"),
                Some("x86-64-v3"),
                "{marker}"
            );
            assert_eq!(
                identify(marker, "velo-znver5.exe", "anyhash"),
                Some("znver5"),
                "{marker}"
            );
            assert_eq!(
                identify(marker, "velo-alderlake.exe", "anyhash"),
                Some("alderlake"),
                "{marker}"
            );
            assert_eq!(identify(marker, "title.exe", "anyhash"), None, "{marker}");
        }
        for marker in ["v0.7.0", "v0.7.1", "0.7.2-rc1"] {
            let compat = check_engine_version(marker);
            assert!(matches!(compat, EngineCompat::V07(_)), "{marker}");
            assert_eq!(compat.native_series(), Some((0, 7)), "{marker}");
            assert_eq!(canonical(marker), V07, "{marker}");
            assert!(load_for(marker).is_ok(), "{marker}");
            assert_eq!(
                identify(marker, "velo.exe", "anyhash"),
                Some("x86-64-v3"),
                "{marker}"
            );
        }
        for marker in ["v0.6.0", "v0.6.3"] {
            let compat = check_engine_version(marker);
            assert!(matches!(compat, EngineCompat::V06Legacy(_)), "{marker}");
            assert!(!compat.is_native(), "{marker}");
            assert_eq!(canonical(marker), V06, "{marker}");
            assert_eq!(load_for(marker).unwrap().index.release, V06, "{marker}");
            assert_eq!(
                identify(marker, "velo.exe", V06_V3),
                Some("x86-64-v3"),
                "{marker}"
            );
            assert_eq!(identify(marker, "velo.exe", "anyhash"), None, "{marker}");
        }
        for marker in [
            "v0.5.0", "v0.9.0", "v1.1.0", "v1.8.0", "v2.0.0", "v0.80.0", "garbage",
        ] {
            let compat = check_engine_version(marker);
            assert!(matches!(compat, EngineCompat::Unsupported(_)), "{marker}");
            assert!(!compat.is_native(), "{marker}");
            assert_eq!(canonical(marker), marker, "{marker}");
            let error = load_for(marker).err().map(|item| item.to_string());
            assert_eq!(error.as_deref(), Some(REQUIREMENT), "{marker}");
            assert_eq!(identify(marker, "velo.exe", "anyhash"), None, "{marker}");
        }
        assert!(REQUIREMENT.contains("v0.8.x"));
        assert!(!REQUIREMENT.contains("requires a v0.7.x (or compatible v0.6.x)"));
    }

    #[test]
    fn quality_targets() {
        let load_result = load().unwrap();
        assert_eq!(load_result.quality.len(), 6);
        for (label, console, resource, rate, factor) in [
            ("Low-End PC", "s", "1920x1080", "30", "performance"),
            ("Series S (XSS)", "s", "2560x1440", "unlimited", "balanced"),
            ("Series X (XSX)", "x", "2560x1440", "unlimited", "quality"),
            ("PS5 Pro", "x", "default", "unlimited", "quality"),
            ("Cinematic", "x", "3840x2160", "unlimited", "balanced"),
        ] {
            let p = &load_result.quality[label];
            let mut mapping = Map::new();
            let mut this_map = Map::from([("sync_interval".into(), "1".into())]);
            p.patch(&mut mapping, &mut this_map);
            assert_eq!(mapping["_console"], console);
            assert_eq!(this_map["resolution"], resource);
            assert_eq!(this_map["frame_rate"], rate);
            assert_eq!(this_map["upscaler_mode"], factor);
            // Cinematic self-conflict removed: sync_interval and alpha_transmission are both default.
            assert_eq!(this_map["sync_interval"], "default");
            assert_eq!(this_map["alpha_transmission"], "default");
            assert!(
                !this_map.contains_key("desired_fps")
                    && !this_map.contains_key("*")
                    && !mapping.contains_key("*")
            );
        }
    }

    #[test]
    fn cinematic_to_low_end_resets_both_layers() {
        let load_result = load().unwrap();
        let low = &load_result.quality["Low-End PC"];
        let mut clean = (Map::new(), Map::new());
        low.patch(&mut clean.0, &mut clean.1);
        let mut switched = (Map::new(), Map::new());
        load_result.quality["Cinematic"].patch(&mut switched.0, &mut switched.1);
        assert_eq!(switched.1["tex_lod_scale_global"], "4");
        assert_eq!(switched.1["bvh_quality"], "ultra+");
        low.patch(&mut switched.0, &mut switched.1);
        assert_eq!(switched, clean);
        assert_eq!(switched.1["tex_lod_scale_global"], "default");
        assert_eq!(switched.1["bvh_quality"], "default");

        let mut options = Map::from([
            ("bindings".into(), "custom".into()),
            ("game_path".into(), "custom".into()),
        ]);
        let mut game = Map::from([
            ("hdr".into(), "on".into()),
            ("save_slot".into(), "2".into()),
        ]);
        for item in load_result.quality.values() {
            item.patch(&mut options, &mut game);
            assert_eq!(options["bindings"], "custom");
            assert_eq!(options["game_path"], "custom");
            assert_eq!(game["hdr"], "on");
            assert_eq!(game["save_slot"], "2");
        }
    }
}
