use super::*;
use std::sync::LazyLock;

pub(super) fn rtx50(gpu: &discover::Hardware) -> bool {
    static RTX50: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r"(?i)GeForce RTX\s*50\d\d").unwrap());
    gpu.arch_name() == "blackwell" || gpu.gpu.as_deref().is_some_and(|name| RTX50.is_match(name))
}

fn enabled(value: &str) -> bool {
    matches!(
        value.trim().to_ascii_lowercase().as_str(),
        "1" | "on" | "true"
    )
}

pub(super) fn warp_enabled(s: &str) -> bool {
    enabled(s) || matches!(s.trim().to_ascii_lowercase().as_str(), "native" | "ngx")
}
pub(super) const DUAL_WARNING: &str =
    "Two MFG proxies installed. Keep one DLL to avoid loading both.";

pub(super) fn find_mfg(
    root: &Path,
    local: Option<&Path>,
    explicit: Option<&str>,
) -> Option<PathBuf> {
    if let Some(file_path) = explicit.filter(|this_explicit| !this_explicit.is_empty()) {
        let library = root.join(file_path);
        return library.is_file().then_some(library);
    }
    let mut folders = vec![root.join("bin/mfg"), root.join("mfg")];
    if let Some(local) = local.filter(|this_local| !this_local.as_os_str().is_empty()) {
        for folder in ["mfg", "mfg-unlocker"] {
            folders.push(local.join("velo").join(folder));
        }
    }
    folders
        .into_iter()
        .flat_map(|folder| ["winmm.dll", "MFGUnlocker.dll"].map(|name| folder.join(name)))
        .chain([root.join("bin/winmm.dll")])
        .find(|library| library.is_file())
}

fn menu_mfg(root: &Path) -> Option<bool> {
    let title = discover::title_id(root, None);
    let file_path = inside(root, Path::new(&format!("data/{title}/menu_style.ini"))).ok()?;
    let raw_bytes = read(&file_path, 4 << 20).ok()?;
    let contents = std::str::from_utf8(&raw_bytes)
        .ok()?
        .trim_start_matches('\u{feff}');
    match contents.lines().rev().find_map(|text_line| {
        let (lookup_key, value) = text_line.split_once('=')?;
        let value = value.trim();
        (lookup_key.trim() == "mfg_unlocker" && !value.is_empty()).then_some(value)
    })? {
        "0" => Some(false),
        "1" => Some(true),
        _ => None,
    }
}

#[derive(Default)]
pub(super) struct Mfg {
    menu: Option<bool>,
    pub installed: bool,
    pub verified: bool,
    pub dual: bool,
    pub flag: Option<String>,
}

impl Mfg {
    #[cfg(test)]
    pub(super) fn detect(
        root: &Path,
        chosen_mode: &str,
        environment: &Map<String>,
        host: &Host,
    ) -> Self {
        Self::detect_with_context(root, chosen_mode, environment, host, false, false)
    }

    /// Detect MFG Unlocker state. Under `mode == "auto"`, strictly disables `mfg_unlocker`
    /// whenever `skodar` OR `frame_warp` is active, even when `winmm.dll`/`MFGUnlocker.dll`
    /// exists on disk.
    pub(super) fn detect_with_context(
        root: &Path,
        chosen_mode: &str,
        environment: &Map<String>,
        host: &Host,
        skodar: bool,
        frame_warp: bool,
    ) -> Self {
        let local = host.local.as_deref();
        let auto = find_mfg(root, local, None);
        let menu = menu_mfg(root);
        let installed = auto.is_some();
        let flag = match chosen_mode {
            "on" => Some("1".into()),
            "off" => Some("0".into()),
            _ => host
                .inherited
                .get("VELO_MFG_UNLOCKER")
                .filter(|item| !item.is_empty())
                .cloned()
                .or_else(|| {
                    (installed && menu.is_none() && !rtx50(&host.gpu) && !skodar && !frame_warp)
                        .then(|| "1".into())
                }),
        };
        let explicit = environment
            .get("VELO_MFG_UNLOCKER_DLL")
            .or_else(|| host.inherited.get("VELO_MFG_UNLOCKER_DLL"))
            .filter(|item| !item.is_empty());
        let selected = match explicit {
            Some(file_path) => find_mfg(root, local, Some(file_path)),
            None => auto,
        };
        let requested = explicit.is_some()
            || environment
                .get("VELO_MFG_UNLOCKER")
                .or(flag.as_ref())
                .filter(|item| !item.is_empty())
                .map_or(
                    installed && menu == Some(true) && !skodar && !frame_warp,
                    |value| enabled(value),
                );
        let beside = root.join("bin/winmm.dll");
        let dual = requested && selected.as_ref().is_some_and(|path| {
            beside.is_file()
                && matches!((path.canonicalize(), beside.canonicalize()), (Ok(a), Ok(b)) if a != b)
        });
        Self {
            menu,
            installed,
            verified: selected.is_some(),
            dual,
            flag,
        }
    }
}

pub(super) fn streamline(root: &Path, output: &Map<String>) -> bool {
    let folders = if let Some(folder) = output.get("VELO_STREAMLINE_DIR") {
        vec![PathBuf::from(folder)]
    } else {
        let mut paths = vec![root.join("bin/streamline"), root.join("bin/dlss")];
        paths.extend(output.get("VELO_DLSS_PATH").map(PathBuf::from));
        paths
    };
    folders
        .into_iter()
        .map(|folder| root.join(folder))
        .find(|folder| folder.join("sl.interposer.dll").is_file())
        .is_some_and(|folder| {
            [
                "sl.common.dll",
                "sl.dlss_g.dll",
                "sl.reflex.dll",
                "sl.pcl.dll",
            ]
            .iter()
            .all(|library| folder.join(library).is_file())
        })
}

pub(super) fn options(mapping: &Map<String>, output: &mut Map<String>, mfg: &Mfg) {
    if let Some(flag) = &mfg.flag {
        output.insert("VELO_MFG_UNLOCKER".into(), flag.clone());
    }
    if mapping["hdr"] == "on" {
        output
            .entry("VELO_HDR".into())
            .or_insert_with(|| "1".into());
    }
    if output
        .get("VELO_HDR")
        .is_some_and(|this_value| enabled(this_value))
    {
        if mapping["hdr_auto"] == "off" {
            output
                .entry("VELO_HDR_AUTO".into())
                .or_insert_with(|| "0".into());
        }
        for lookup_key in ["hdr_paper_white", "hdr_tonemap", "hdr_max_nits"] {
            let value = mapping[lookup_key].trim();
            if lookup_key == "hdr_max_nits"
                && (value.is_empty()
                    || value == "0"
                    || value.eq_ignore_ascii_case("auto")
                    || value.eq_ignore_ascii_case("display"))
            {
                continue;
            }
            if !value.eq_ignore_ascii_case("display") {
                output
                    .entry(format!("VELO_{}", lookup_key.to_ascii_uppercase()))
                    .or_insert_with(|| mapping[lookup_key].clone());
            }
        }
    }
    if mapping
        .get("ds_speaker")
        .is_some_and(|this_value| this_value == "off")
    {
        output
            .entry("VELO_DS_SPEAKER".into())
            .or_insert_with(|| "0".into());
    }
    if let Some(gain) = mapping
        .get("ds_speaker_gain")
        .filter(|item| item.as_str() != "0")
    {
        output
            .entry("VELO_DS_SPEAKER_GAIN_DB".into())
            .or_insert_with(|| gain.clone());
    }
    if mapping
        .get("ds_police_radio")
        .is_some_and(|this_value| this_value == "off")
    {
        output
            .entry("VELO_DS_POLICE_RADIO".into())
            .or_insert_with(|| "0".into());
    }
}

/// Auto-pick the DLSS 5 Neural Rendering DLL build (`"fp8"` on Blackwell / RTX 50,
/// `"fp16"` on RTX 20/30/40) and locate `nvngx_dlssnr.dll` across `bin/dlssnr/<build>`,
/// `bin/dlssnr`, and `bin/dlss`.
pub(super) fn resolve_dlss_nr_build(requested: &str, gpu: &discover::Hardware) -> &'static str {
    match requested.trim().to_ascii_lowercase().as_str() {
        "fp8" => "fp8",
        "fp16" => "fp16",
        "standard" => "standard",
        _ => {
            if rtx50(gpu) {
                "fp8"
            } else {
                "fp16"
            }
        }
    }
}

pub(super) fn find_dlss_nr_dir(
    root: &Path,
    requested_build: &str,
    gpu: &discover::Hardware,
) -> Option<PathBuf> {
    let build = resolve_dlss_nr_build(requested_build, gpu);
    let mut candidates = vec![root.join("bin/dlssnr").join(build)];
    if build == "fp8" {
        candidates.push(root.join("bin/dlssnr/standard"));
    }
    candidates.push(root.join("bin/dlssnr"));
    candidates.push(root.join("dlssnr").join(build));
    candidates.push(root.join("dlssnr"));
    candidates.push(root.join("bin/dlss-nr-compat"));
    candidates.push(root.join("bin/dlss"));
    candidates
        .into_iter()
        .find(|option| option.join("nvngx_dlssnr.dll").is_file())
}

pub(super) fn dlss_nr(
    root: &Path,
    this_map: &Map<String>,
    gpu: &discover::Hardware,
    output: &mut Map<String>,
) {
    if this_map
        .get("dlss_nr")
        .is_some_and(|this_value| this_value.eq_ignore_ascii_case("on"))
    {
        output
            .entry("VELO_DLSS_NR".into())
            .or_insert_with(|| "1".into());
    }
    if !output
        .get("VELO_DLSS_NR")
        .is_some_and(|this_value| enabled(this_value))
    {
        return;
    }
    let build = match this_map.get("dlss_nr_build").map(String::as_str) {
        Some("fp16") => "fp16",
        Some("fp8") => "fp8",
        Some("auto") => resolve_dlss_nr_build("auto", gpu),
        _ => "standard",
    };
    output
        .entry("VELO_DLSS_NR_BUILD".into())
        .or_insert_with(|| build.into());
    for (opt_key, environment_key) in [
        ("dlss_nr_intensity", "VELO_DLSS_NR_INTENSITY"),
        ("dlss_nr_structure", "VELO_DLSS_NR_STRUCTURE"),
        ("dlss_nr_tone", "VELO_DLSS_NR_TONE"),
        ("dlss_nr_skin", "VELO_DLSS_NR_SKIN"),
    ] {
        if let Some(v) = this_map.get(opt_key).filter(|item| !item.is_empty()) {
            output
                .entry(environment_key.into())
                .or_insert_with(|| v.clone());
        }
    }
    if let Some(model) = this_map.get("dlss_nr_model").map(String::as_str) {
        let code = match model {
            "a" => "0",
            "b" => "1",
            _ => "2",
        };
        output
            .entry("VELO_DLSS_NR_MODEL".into())
            .or_insert_with(|| code.into());
    }
    if let Some(net) = this_map
        .get("dlss_nr_network")
        .filter(|item| !item.is_empty())
    {
        output
            .entry("VELO_DLSS_NR_PRESET".into())
            .or_insert_with(|| net.clone());
    }
    if let Some(bit_mask) = this_map.get("dlss_nr_automask").map(String::as_str) {
        let value = if bit_mask == "off" { "0" } else { "1" };
        output
            .entry("VELO_DLSS_NR_AUTOMASK".into())
            .or_insert_with(|| value.into());
    }
    if !output.contains_key("VELO_DLSS_NR_PATH") {
        let candidates = [
            root.join("bin/dlssnr").join(build),
            root.join("bin/dlssnr"),
            root.join("bin/dlss"),
        ];
        if let Some(folder) = candidates
            .into_iter()
            .find(|option| option.join("nvngx_dlssnr.dll").is_file())
        {
            output.insert(
                "VELO_DLSS_NR_PATH".into(),
                folder.to_string_lossy().into_owned(),
            );
        }
    }
}

pub(super) fn adapter_defaults(gpu: &discover::Hardware, mapping: &mut Map<String>) {
    static AMD: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r"(?i)\b(AMD|ATI|Radeon)\b").unwrap());
    static OTHER: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r"(?i)\b(NVIDIA|Intel)\b").unwrap());
    let name = gpu.gpu.as_deref().unwrap_or_default();
    let lookup_key = "VELO_RT_OWN_COMPACTION";
    if gpu.vendor == Some(0x1002) || AMD.is_match(name) {
        mapping.insert(lookup_key.into(), "0".into());
    } else if !matches!(gpu.vendor, Some(0..=0xffff)) && !OTHER.is_match(name) {
        mapping.remove(lookup_key);
    }
}

pub(super) fn has_pack(folder: &Path, scopes: bool) -> bool {
    if no_link(folder).is_err() {
        return false;
    }
    let Ok(entries) = fs::read_dir(folder) else {
        return false;
    };
    entries.flatten().any(|record| {
        let name = record.file_name().to_string_lossy().to_ascii_lowercase();
        if name.starts_with('.') || name == "cache" {
            return false;
        }
        let Ok(category) = record.file_type() else {
            return false;
        };
        if category.is_file() {
            return name.ends_with(".data") || name.ends_with(".index");
        }
        if !category.is_dir() {
            return false;
        }
        let path = record.path();
        if name.contains("-generation-") {
            return no_link(&path).is_ok()
                && matches!(path.join(".compact.incomplete").try_exists(), Ok(false))
                && fs::read_dir(path).is_ok_and(|files| {
                    files.flatten().any(|file| {
                        file.file_name()
                            .to_string_lossy()
                            .to_ascii_lowercase()
                            .ends_with(".data")
                            && file.file_type().is_ok_and(|value| value.is_file())
                    })
                });
        }
        scopes && (name == "shaders" || name.starts_with("blobs")) && has_pack(&path, false)
    })
}

fn shared_cache(local: &Path) -> Result<PathBuf> {
    let shared = local.join("velo-epoch3-frontier/cache-v06");
    fs::create_dir_all(&shared)?;
    let mut probe = tempfile::NamedTempFile::new_in(&shared)?;
    probe.write_all(b"ok")?;
    probe.close()?;
    Ok(shared)
}

pub(super) fn finish(
    root: &Path,
    host: &Host,
    settings: (&Map<String>, &Mfg),
    game: &Map<String>,
    environment: &Map<String>,
    output: &mut Map<String>,
    xess: bool,
) {
    let (o, mfg) = settings;
    if !output.contains_key("VELO_RECORDER_WORKERS")
        && !output.contains_key("VELO_SUBRENDER_WORKERS")
        && !environment.contains_key("VELO_SUBRENDER_WORKERS")
    {
        output.insert(
            "VELO_SUBRENDER_WORKERS".into(),
            workers(host, &o["threads_auto"]).to_string(),
        );
    }
    if !environment.contains_key("VELO_CACHE_DIR")
        && !host
            .inherited
            .get("VELO_CACHE_DIR")
            .is_some_and(|this_value| !this_value.is_empty())
        && let Some(local) = host
            .local
            .as_deref()
            .filter(|this_local| this_local.is_absolute())
        && let Ok(shared) = shared_cache(local)
        && (!has_pack(&root.join("cache-v06"), true) || has_pack(&shared, true))
    {
        output.insert(
            "VELO_CACHE_DIR".into(),
            shared.to_string_lossy().into_owned(),
        );
    }
    if output
        .get("VELO_JOIN_WAKE")
        .is_some_and(|this_value| this_value.trim() == "report")
        && !host
            .inherited
            .get("VELO_MAIN_PRIO")
            .is_some_and(|this_value| !this_value.is_empty())
        && !environment.contains_key("VELO_MAIN_PRIO")
    {
        output.remove("VELO_MAIN_PRIO");
    }
    let setting = |lookup_key: &str| {
        game.get(lookup_key)
            .map(|item| item.trim().to_ascii_lowercase())
            .unwrap_or_default()
    };
    let generator = setting("frame_generator");
    let multiplier = if let Some(value) = output.get("VELO_FRAME_GENERATION") {
        value.trim().to_ascii_lowercase()
    } else {
        setting("frame_generation")
    };
    let multi = matches!(multiplier.as_str(), "3x" | "4x" | "5x" | "6x");
    let skodar = output
        .get("VELO_FRAME_GENERATOR")
        .map(|item| item.trim())
        .filter(|item| !item.is_empty())
        .unwrap_or(&generator)
        .eq_ignore_ascii_case("skodar");
    let warp = output
        .get("VELO_FRAME_WARP")
        .is_some_and(|this_value| warp_enabled(this_value));
    static RTX40: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r"(?i)GeForce RTX\s+40\d\d").unwrap());
    if mfg.menu.is_none()
        && o["mfg_unlocker"] == "auto"
        && multi
        && !skodar
        && !warp
        && !environment.contains_key("VELO_MFG_UNLOCKER")
        && !output.contains_key("VELO_MFG_UNLOCKER")
        && host
            .gpu
            .gpu
            .as_deref()
            .is_some_and(|name| RTX40.is_match(name))
    {
        output.insert("VELO_MFG_UNLOCKER".into(), "1".into());
    }
    let requested = output
        .get("VELO_MFG_UNLOCKER")
        .filter(|item| !item.is_empty())
        .map_or(mfg.installed && mfg.menu == Some(true), |this_value| {
            enabled(this_value)
        })
        || output.contains_key("VELO_MFG_UNLOCKER_DLL");
    let unlocked = requested || (o["dlss_unlocked"] != "off" && host.unlocked);
    let pattern = r"(?i)GeForce RTX\s*(20|30)\d\d";
    if !unlocked
        && !output.contains_key("VELO_FRAME_GENERATOR")
        && !environment.contains_key("VELO_FRAME_GENERATOR")
        && matches!(generator.as_str(), "" | "default")
        && multi
        && host
            .gpu
            .gpu
            .as_ref()
            .is_some_and(|this_gpu| regex::Regex::new(pattern).unwrap().is_match(this_gpu))
    {
        output.insert("VELO_FRAME_GENERATOR".into(), "mvfg".into());
    }
    if warp && xess && !environment.contains_key("VELO_XESS_FG") {
        output.insert("VELO_XESS_FG".into(), "off".into());
    }
    if output.contains_key("VELO_FG_BACKEND") || environment.contains_key("VELO_FG_BACKEND") {
        return;
    }
    if warp || skodar && requested && streamline(root, output) {
        output.insert("VELO_FG_BACKEND".into(), "native".into());
    } else if !skodar && o["streamline"] != "off" && !xess {
        output.insert("VELO_FG_BACKEND".into(), "streamline".into());
    }
}

#[cfg(test)]
mod tests;
