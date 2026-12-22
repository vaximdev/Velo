//! Cutscene letterbox bar removal (`velo_game::hooks::Letterbox`, issue #65).
//!
//! Letterbox effect toggle: in retail build
//! 1.0.2.1 (`b99f876b...`), replacing the 4-byte `vmulps xmm0, xmm2, xmm0` at
//! `title+0x1914942` with `vxorps xmm0, xmm2, xmm2` zeroes the cutscene
//! letterbox bar height before `vmovlps` stores it at `title+0x1914946`.
//!
//! Activation (`VELO_NO_LETTERBOX` or alias `VELO_ULTRAWIDE_LETTERBOX`):
//! - Unset / `auto` (default): automatically enabled when the configured display
//!   output is wider than 16:9 (e.g. 21:9 `2560x1080` / `3440x1440` /
//!   `3840x1600`, 32:9 `5120x1440`).
//! - `1` / `on` / `true` / `yes` / `always`: always enabled (even on 16:9).
//! - `0` / `off` / `false` / `no`: always disabled.

use std::env;
use velo_core::NATIVE_OUTPUT;
use velo_game::hooks;
use velo_game::hooks::Letterbox;
use velo_hle::settings;

/// Aspect ratio threshold above 16:9 (~1.7955) to distinguish true ultrawide
/// outputs from 16:9 (1.7778) and 16:10 (1.6000) modes.
const ULTRAWIDE_ASPECT_MIN: f64 = (16.0 / 9.0) * 1.01;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    Auto,
    Always,
    Off,
}

fn parse_one(value: Option<&str>) -> Option<Result<Mode, String>> {
    let raw_value = value?;
    let trimmed = raw_value.trim();
    if trimmed.is_empty() {
        return None;
    }
    Some(match trimmed.to_ascii_lowercase().as_str() {
        "auto" => Ok(Mode::Auto),
        "1" | "on" | "true" | "yes" | "always" => Ok(Mode::Always),
        "0" | "off" | "false" | "no" => Ok(Mode::Off),
        _ => Err(format!("unrecognised letterbox setting {raw_value:?}")),
    })
}

fn resolve_mode(primary: Option<&str>, alias: Option<&str>) -> Result<Mode, String> {
    if let Some(single) = parse_one(primary) {
        return single;
    }
    if let Some(single) = parse_one(alias) {
        return single;
    }
    Ok(Mode::Auto)
}

fn is_ultrawide_aspect(width: u32, height: u32) -> bool {
    height > 0 && (f64::from(width) / f64::from(height)) > ULTRAWIDE_ASPECT_MIN
}

fn should_apply(chosen_mode: Mode, output_resolution: Option<(u32, u32)>) -> bool {
    match chosen_mode {
        Mode::Always => true,
        Mode::Off => false,
        Mode::Auto => output_resolution.is_some_and(|(w, h)| is_ultrawide_aspect(w, h)),
    }
}

/// Checks all three signature windows (`before`, `patch.old`, `after`) within
/// `image_size` and invokes `apply_patch` only if every byte matches verbatim.
fn verify_and_patch<FRead, FPatch>(
    letterbox: Letterbox,
    image_size: usize,
    mut read_bytes: FRead,
    mut apply_patch: FPatch,
) -> Result<(), String>
where
    FRead: FnMut(usize, usize) -> Option<Vec<u8>>,
    FPatch: FnMut(usize, &[u8], &[u8]) -> Result<(), String>,
{
    let checks: [(&str, usize, &[u8]); 3] = [
        ("before", letterbox.before.0, letterbox.before.1),
        ("patch", letterbox.patch.rva, letterbox.patch.old),
        ("after", letterbox.after.0, letterbox.after.1),
    ];
    for (name, image_offset, expected) in checks {
        let Some(finish) = image_offset.checked_add(expected.len()) else {
            return Err(format!("{name} offset {image_offset:#x} overflows"));
        };
        if finish > image_size {
            return Err(format!(
                "{name} at title+{image_offset:#x}..{finish:#x} exceeds image size {image_size:#x}"
            ));
        }
        let Some(actual) = read_bytes(image_offset, expected.len()) else {
            return Err(format!("could not read {name} at title+{image_offset:#x}"));
        };
        if actual.as_slice() != expected {
            return Err(format!(
                "{name} bytes at title+{image_offset:#x} do not match this build"
            ));
        }
    }
    apply_patch(
        letterbox.patch.rva,
        letterbox.patch.old,
        letterbox.patch.new,
    )
}

/// Applies the cutscene letterbox removal patch before title code runs when
/// enabled (or auto-enabled on an ultrawide output resolution).
pub fn install(blake3_hex: &str, base: usize, image_size: usize) {
    let primary = env::var("VELO_NO_LETTERBOX").ok();
    let alias = env::var("VELO_ULTRAWIDE_LETTERBOX").ok();
    let chosen_mode = match resolve_mode(primary.as_deref(), alias.as_deref()) {
        Ok(m) => m,
        Err(why) => {
            tracing::warn!("letterbox: {why}; falling back to auto");
            Mode::Auto
        }
    };
    let resource = NATIVE_OUTPUT
        .get()
        .copied()
        .or_else(settings::effective_resolution);
    if !should_apply(chosen_mode, resource) {
        if chosen_mode == Mode::Off {
            tracing::info!("letterbox: removal disabled by env");
        }
        return;
    }

    let Some(lb) = hooks::hooks(blake3_hex).and_then(|value| value.letterbox) else {
        tracing::debug!("letterbox: no patch entry for this build");
        return;
    };

    let result = verify_and_patch(
        lb,
        image_size,
        |image_offset, length| {
            // SAFETY: `rva + len <= image_size` was checked above; image is mapped
            // at `base` and no title thread is running yet.
            let slice =
                unsafe { core::slice::from_raw_parts((base + image_offset) as *const u8, length) };
            Some(slice.to_vec())
        },
        |image_offset, previous, updated| {
            // SAFETY: all 3 signature windows verified above before title threads start.
            unsafe { velo_loader::patch(base + image_offset, previous, updated) }
                .map_err(|error| error.to_string())
        },
    );

    match result {
        Ok(()) => {
            let reason = match (chosen_mode, resource) {
                (Mode::Always, _) => "forced by env".to_owned(),
                (Mode::Auto, Some((w, h))) => format!("auto for {w}x{h} ultrawide"),
                _ => "enabled".to_owned(),
            };
            tracing::info!(
                "letterbox: cutscene letterbox bars removed at title+{:#x} ({reason})",
                lb.patch.rva
            );
        }
        Err(why) => {
            tracing::warn!("letterbox: {why}; leaving cutscene letterboxing untouched");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn env_resolution_and_precedence() {
        assert_eq!(resolve_mode(None, None), Ok(Mode::Auto));
        assert_eq!(resolve_mode(Some(""), Some("")), Ok(Mode::Auto));
        assert_eq!(resolve_mode(Some("auto"), None), Ok(Mode::Auto));
        assert_eq!(resolve_mode(Some("1"), None), Ok(Mode::Always));
        assert_eq!(resolve_mode(Some("on"), None), Ok(Mode::Always));
        assert_eq!(resolve_mode(Some("0"), None), Ok(Mode::Off));
        assert_eq!(resolve_mode(Some("off"), None), Ok(Mode::Off));
        // Alias works when primary is unset or empty.
        assert_eq!(resolve_mode(None, Some("1")), Ok(Mode::Always));
        assert_eq!(resolve_mode(Some(""), Some("off")), Ok(Mode::Off));
        // Primary takes precedence over alias.
        assert_eq!(resolve_mode(Some("0"), Some("1")), Ok(Mode::Off));
        assert_eq!(resolve_mode(Some("1"), Some("0")), Ok(Mode::Always));
        assert!(resolve_mode(Some("maybe"), None).is_err());
    }

    #[test]
    fn ultrawide_aspect_detection() {
        assert!(!is_ultrawide_aspect(1920, 1080));
        assert!(!is_ultrawide_aspect(2560, 1440));
        assert!(!is_ultrawide_aspect(3840, 2160));
        assert!(!is_ultrawide_aspect(2560, 1600));
        assert!(!is_ultrawide_aspect(3440, 0));
        assert!(is_ultrawide_aspect(2560, 1080));
        assert!(is_ultrawide_aspect(3440, 1440));
        assert!(is_ultrawide_aspect(3840, 1600));
        assert!(is_ultrawide_aspect(5120, 1440));
        assert!(is_ultrawide_aspect(5120, 2160));

        assert!(!should_apply(Mode::Auto, None));
        assert!(!should_apply(Mode::Auto, Some((3840, 2160))));
        assert!(should_apply(Mode::Auto, Some((3440, 1440))));
        assert!(should_apply(Mode::Auto, Some((5120, 1440))));
        assert!(should_apply(Mode::Auto, Some((5120, 2160))));
        assert!(should_apply(Mode::Auto, Some((3840, 1600))));
        assert!(should_apply(Mode::Always, Some((1920, 1080))));
        assert!(should_apply(Mode::Always, None));
        assert!(!should_apply(Mode::Off, Some((3440, 1440))));
    }

    #[test]
    fn verify_and_patch_checks_all_three_windows_before_writing() {
        let lb = velo_game::hooks::hooks(
            "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93",
        )
        .and_then(|value| value.letterbox)
        .expect("1.0.2.1 letterbox entry");
        let base_image_offset = lb.before.0;
        let image_size = lb.after.0 + lb.after.1.len() + 16;

        let mut buffer = vec![0u8; image_size - base_image_offset];
        buffer
            [lb.before.0 - base_image_offset..lb.before.0 - base_image_offset + lb.before.1.len()]
            .copy_from_slice(lb.before.1);
        buffer[lb.patch.rva - base_image_offset
            ..lb.patch.rva - base_image_offset + lb.patch.old.len()]
            .copy_from_slice(lb.patch.old);
        buffer[lb.after.0 - base_image_offset..lb.after.0 - base_image_offset + lb.after.1.len()]
            .copy_from_slice(lb.after.1);

        // Matching image writes `patch.new` cleanly.
        let mut applied = Vec::new();
        let resource = verify_and_patch(
            lb,
            image_size,
            |image_offset, length| {
                Some(
                    buffer[image_offset - base_image_offset
                        ..image_offset - base_image_offset + length]
                        .to_vec(),
                )
            },
            |image_offset, _old, updated| {
                applied.push((image_offset, updated.to_vec()));
                Ok(())
            },
        );
        assert_eq!(resource, Ok(()));
        assert_eq!(applied, vec![(lb.patch.rva, lb.patch.new.to_vec())]);

        // Corrupting `after` must prevent writing the patch.
        buffer[lb.after.0 - base_image_offset] ^= 0xFF;
        applied.clear();
        let resource = verify_and_patch(
            lb,
            image_size,
            |image_offset, length| {
                Some(
                    buffer[image_offset - base_image_offset
                        ..image_offset - base_image_offset + length]
                        .to_vec(),
                )
            },
            |image_offset, _old, updated| {
                applied.push((image_offset, updated.to_vec()));
                Ok(())
            },
        );
        assert!(resource.is_err());
        assert!(applied.is_empty());
    }
}
