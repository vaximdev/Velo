//! The title's culling on the card never runs without its pipelines
//! (`VELO_CULL_FIRST`, on; `=0` as before).
//!
//! Each frame the title builds a depth pyramid (`CS_InitDepthPyramid3x3`,
//! `CS_DepthPyramid2`/`4`, `PS_DownsampleMinDepth`), resets its counts
//! (`CS_InitBatchCullDispatchArgs`, `CS_BatchCullInitArgs`,
//! `CS_InitTotalCulledMeshlets`, `CS_ClearCulledMeshletOffsets`,
//! `CS_AllocBatchCSCullOutput`) and culls (`CS_BatchCullMeshlets` and its
//! forms, `CS_Prop_`/`Tree_`/`Grass_`/`Slod_`/`Simple_BatchCull`,
//! `CS_Visibility`, `CS_CullMaskPass`) into the counts its indirect mesh
//! dispatches read. One of them dropped leaves those draws with another
//! frame's counts: trees and objects flicker in and out. So a pipeline with
//! one of these programs is always waited for (treated as lasting) and
//! `VELO_SKIP_PIPELINES` never skips it.

use std::env;
use std::sync::OnceLock;

/// The program name a shader container carries (`group:Name_hash`, ending
/// in `_Wrapped` in the container).
pub(crate) fn program_name(container: &[u8]) -> Option<&str> {
    const END: &[u8] = b"_Wrapped";
    let location = container.windows(END.len()).position(|pair| pair == END)?;
    let begin = container[..location]
        .iter()
        .rposition(|&item| !(item.is_ascii_alphanumeric() || item == b'_' || item == b':'))
        .map_or(0, |value| value + 1);
    (location - begin >= 4)
        .then(|| std::str::from_utf8(&container[begin..location]).ok())
        .flatten()
}

/// A program name without its group (`group:`) and its hash suffix (`_445ed429`).
fn bare(name: &str) -> &str {
    let name = name.rsplit(':').next().unwrap_or(name);
    match name.rsplit_once('_') {
        Some((head, tail))
            if tail.len() == 8 && tail.bytes().all(|byte| byte.is_ascii_hexdigit()) =>
        {
            head
        }
        _ => name,
    }
}

/// Whether the program named `name` builds the depth pyramid, resets the
/// culling's counts or culls.
pub(crate) fn in_chain(name: &str) -> bool {
    let bare_result = bare(name);
    let has = |contents: &str| bare_result.contains(contents);
    has("DepthPyramid")
        || has("DownsampleMinDepth")
        || has("HiZ")
        || has("Hiz")
        || has("BatchCull")
        || has("CullMeshlets")
        || has("CulledMeshlet")
        || has("BatchCSCull")
        || has("BatchNoCull")
        || has("CullMaskPass")
        || bare_result == "CS_Visibility"
}

/// Whether a `stage` shader with `container` is part of the culling chain
/// (compute and pixel programs only).
pub(crate) fn of_container(stage: &str, container: &[u8]) -> bool {
    matches!(stage, "compute" | "pixel") && program_name(container).is_some_and(in_chain)
}

/// Whether a program draws the title's shadows, by its name (`CS_`/`MS_`/`VS_`/`PS_` programs of
/// cascaded, cached, local and tiled shadows): its pipeline is waited for, never skipped while it is made
/// ([`shadow_wait`]).
pub(crate) fn shadow_container(container: &[u8]) -> bool {
    program_name(container).is_some_and(|value| value.contains("Shadow"))
}

/// `VELO_SHADOW_WAIT` (on by default; `0`/`off` disables): a draw of the title's shadows whose
/// pipeline is still being made waits for it instead of being skipped (`VELO_COMPILE_ASYNC`).
/// Cached far cascades keep a skipped caster missing until redrawn, causing shadow flicker.
pub(crate) fn shadow_wait() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = !env::var("VELO_SHADOW_WAIT").is_ok_and(|v| {
            matches!(
                v.trim().to_ascii_lowercase().as_str(),
                "0" | "off" | "false" | "no"
            )
        });
        tracing::info!(
            on,
            "pipelines: shadow draws wait for their pipeline, never skipped while it is made (VELO_SHADOW_WAIT)"
        );
        on
    })
}

/// `VELO_CULL_FIRST` (on by default; `0`/`off` disables).
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = !env::var("VELO_CULL_FIRST").is_ok_and(|v| {
            matches!(
                v.trim().to_ascii_lowercase().as_str(),
                "0" | "off" | "false" | "no"
            )
        });
        tracing::info!(
            on,
            "culling: the title's culling chain waits for its pipelines and is never skipped (VELO_CULL_FIRST)"
        );
        on
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_read_from_the_container() {
        assert_eq!(
            program_name(b"\0\x01billboard_nobump:CS_RaytracingResolve_a56bfb9c_Wrapped\0"),
            Some("billboard_nobump:CS_RaytracingResolve_a56bfb9c")
        );
        assert_eq!(program_name(b"nothing here"), None);
    }

    #[test]
    fn the_chain_is_known_by_name() {
        for item in [
            "g:CS_InitDepthPyramid3x3_0123abcd",
            "CS_DepthPyramid4",
            "PS_DownsampleMinDepth",
            "CS_InitBatchCullDispatchArgs",
            "CS_BatchCullInitArgs",
            "CS_InitTotalCulledMeshlets",
            "CS_ClearCulledMeshletOffsets",
            "CS_AllocBatchCSCullOutput",
            "x:CS_BatchCullMeshlets_Prev_deadbeef",
            "CS_Tree_BatchCull",
            "CS_Visibility",
            "CS_CullMaskPass",
        ] {
            assert!(in_chain(item), "{item}");
        }
        for item in [
            "CS_LodBlend",
            "CS_RaytracingResolve",
            "PS_Visibility2",
            "CS_Tonemap_0123abcd",
        ] {
            assert!(!in_chain(item), "{item}");
        }
        assert!(of_container(
            "compute",
            b"a:CS_Tree_BatchCull_0123abcd_Wrapped"
        ));
        assert!(!of_container(
            "vertex",
            b"a:CS_Tree_BatchCull_0123abcd_Wrapped"
        ));
    }
}
