use crate::cardmem;
use crate::hud_layout;
use crate::output_mode;
use std::env;
use std::sync::Once;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use velo_core::NATIVE_OUTPUT;

use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D12::{D3D12_VIEWPORT, ID3D12Resource};
use windows::core::GUID;

pub(crate) const FULL: (u64, u32) = (3840, 2160);
pub(crate) const HALF: (u64, u32) = (1920, 1080);
const FORMAT: u32 = 28;
const TARGET_UNORDERED: u32 = 5;
const MARK: GUID = GUID::from_u128(0x5d2c_8a71_3e46_4b09_a1f7_c03b_96e4_2d58);

static ANY: AtomicBool = AtomicBool::new(false);

fn toggle(raw: Option<&str>) -> bool {
    matches!(
        raw.map(|v| v.trim().to_ascii_lowercase()).as_deref(),
        Some("1" | "true" | "on" | "yes")
    )
}

fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = toggle(env::var("VELO_UI_HALF").ok().as_deref());
        tracing::info!(
            on,
            "interface targets: half-size host copies {} (VELO_UI_HALF)",
            if on { "allowed" } else { "off" }
        );
        on
    })
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn wanted(
    width: u64,
    height: u32,
    format: u32,
    flag_bits: u32,
    mips: u16,
    location: usize,
    shares: bool,
    fits: bool,
    layout: bool,
) -> bool {
    location == 0
        && (width, height) == FULL
        && format == FORMAT
        && flag_bits & 7 == TARGET_UNORDERED
        && mips == 1
        && shares
        && fits
        && !layout
}

pub(crate) fn wanted_now(
    width: u64,
    height: u32,
    format: u32,
    flag_bits: u32,
    mips: u16,
    location: usize,
) -> bool {
    (width, height) == FULL
        && enabled()
        && wanted(
            width,
            height,
            format,
            flag_bits,
            mips,
            location,
            cardmem::share_pool(),
            output_mode::fits(HALF.0 as u32, HALF.1),
            hud_layout::virtual_hud() || NATIVE_OUTPUT.get().is_some(),
        )
}

pub(crate) fn halved(texture: &ID3D12Resource) {
    let mark = 1u8;
    if let Err(e) = unsafe { texture.SetPrivateData(&MARK, 1, Some((&raw const mark).cast())) } {
        tracing::warn!(error = %e, "interface targets: a half-size host copy takes no mark; its draws are not rescaled");
        return;
    }
    ANY.store(true, Ordering::Release);
    static SAID: Once = Once::new();
    SAID.call_once(|| {
        tracing::info!(
            "interface targets: host copies made 1920x1080 for a card sharing its alias pool and a 1080p output (4K on the \
             console; set by VELO_UI_HALF=1)"
        )
    });
}

pub(crate) fn is_halved(texture: &ID3D12Resource) -> bool {
    if !ANY.load(Ordering::Acquire) {
        return false;
    }
    let (mut mark, mut size) = (0u8, 1u32);
    let requested =
        unsafe { texture.GetPrivateData(&MARK, &mut size, Some((&raw mut mark).cast())) };
    requested.is_ok() && size == 1 && mark == 1
}

pub(crate) fn rescales([plain, halved]: [usize; 2]) -> bool {
    if halved > 0 && plain > 0 {
        static SAID: Once = Once::new();
        SAID.call_once(|| {
            tracing::warn!(
                halved,
                plain,
                "interface targets: a half-size copy bound beside a full-size attachment; its draws keep their scale \
                 (said once)"
            )
        });
        return false;
    }
    halved > 0
}

pub(crate) fn viewport(d3_d12_viewport: &D3D12_VIEWPORT) -> D3D12_VIEWPORT {
    D3D12_VIEWPORT {
        TopLeftX: d3_d12_viewport.TopLeftX * 0.5,
        TopLeftY: d3_d12_viewport.TopLeftY * 0.5,
        Width: d3_d12_viewport.Width * 0.5,
        Height: d3_d12_viewport.Height * 0.5,
        ..*d3_d12_viewport
    }
}

fn halve(lo: i32, high: i32) -> (i32, i32) {
    let low = lo.div_euclid(2);
    if high <= lo {
        return (low, low);
    }
    (low, (i64::from(high) + 1).div_euclid(2) as i32)
}

pub(crate) fn scissor(area: &RECT) -> RECT {
    let (left, right) = halve(area.left, area.right);
    let (top, bottom) = halve(area.top, area.bottom);
    RECT {
        left,
        top,
        right,
        bottom,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host;
    use crate::output_mode;
    use crate::resource;

    fn ui(location: usize, shares: bool, fits: bool, layout: bool) -> bool {
        wanted(3840, 2160, 28, 5, 1, location, shares, fits, layout)
    }

    #[test]
    fn only_the_interface_targets_on_a_sharing_card_with_a_1080p_output_are_halved() {
        assert!(ui(0, true, true, false));
        assert!(!ui(0, false, true, false));
        assert!(!ui(0, true, false, false));
        assert!(!ui(0, true, true, true));
        assert!(!ui(0x1518000000, true, true, false));
        assert!(!wanted(3840, 2160, 19, 2, 1, 0, true, true, false));
        assert!(!wanted(3840, 2160, 29, 1, 1, 0, true, true, false));
        assert!(!wanted(3840, 2160, 28, 1, 1, 0, true, true, false));
        assert!(!wanted(3840, 2160, 28, 5, 2, 0, true, true, false));
        assert!(!wanted(1920, 1080, 28, 5, 1, 0, true, true, false));
    }

    #[test]
    fn halving_takes_an_explicit_opt_in_on_any_card() {
        assert!(!toggle(None));
        assert!(!toggle(Some("")));
        assert!(!toggle(Some("0")));
        assert!(!toggle(Some("off")));
        assert!(!toggle(Some("maybe")));
        assert!(toggle(Some("1")));
        assert!(toggle(Some(" ON ")));
        assert!(toggle(Some("true")));
        assert!(toggle(Some("yes")));
    }

    #[test]
    fn the_4k_viewport_and_scissors_land_on_the_half_copy() {
        let full = D3D12_VIEWPORT {
            TopLeftX: 0.0,
            TopLeftY: 0.0,
            Width: 3840.0,
            Height: 2160.0,
            MinDepth: 0.0,
            MaxDepth: 1.0,
        };
        let half = viewport(&full);
        assert_eq!(
            (
                half.TopLeftX,
                half.TopLeftY,
                half.Width,
                half.Height,
                half.MaxDepth
            ),
            (0.0, 0.0, 1920.0, 1080.0, 1.0)
        );
        let corner = D3D12_VIEWPORT {
            TopLeftX: 2880.0,
            TopLeftY: 1620.0,
            Width: 640.0,
            Height: 360.0,
            ..full
        };
        let corner = viewport(&corner);
        assert_eq!(
            (
                corner.TopLeftX,
                corner.TopLeftY,
                corner.Width,
                corner.Height
            ),
            (1440.0, 810.0, 320.0, 180.0)
        );
        let scissor_result = scissor(&RECT {
            left: 101,
            top: 7,
            right: 3001,
            bottom: 2160,
        });
        assert_eq!(
            (
                scissor_result.left,
                scissor_result.top,
                scissor_result.right,
                scissor_result.bottom
            ),
            (50, 3, 1501, 1080)
        );
        let empty = scissor(&RECT {
            left: 5,
            top: 9,
            right: 5,
            bottom: 9,
        });
        assert_eq!(
            (empty.left, empty.top, empty.right, empty.bottom),
            (2, 4, 2, 4),
            "a zero-area scissor stays empty"
        );
        let flipped = scissor(&RECT {
            left: 7,
            top: 3,
            right: 1,
            bottom: 1,
        });
        assert_eq!(
            (flipped.left, flipped.right, flipped.top, flipped.bottom),
            (3, 3, 1, 1)
        );
        let most = scissor(&RECT {
            left: 0,
            top: 0,
            right: i32::MAX,
            bottom: i32::MAX,
        });
        assert_eq!(
            (most.right, most.bottom),
            (1 << 30, 1 << 30),
            "no overflow at the largest end"
        );
    }

    #[test]
    fn draws_rescale_only_when_every_attachment_is_halved() {
        assert!(!rescales([0, 0]));
        assert!(rescales([0, 1]));
        assert!(rescales([0, 3]));
        assert!(!rescales([2, 0]));
        assert!(
            !rescales([1, 1]),
            "a full-size depth beside a halved target"
        );
        assert!(!rescales([1, 2]));
    }

    const CHILD: &str = "VELO_TEST_UI_HALF_CHILD";

    fn made(flag_bits: u32) -> (u64, u32, bool) {
        let data_words: [u32; 14] = [
            3,
            0,
            0,
            0,
            3840,
            0,
            2160,
            1 | 1 << 16,
            28,
            1,
            0,
            0,
            flag_bits,
            0,
        ];
        let texture = resource::title_texture_for_test(&data_words)
            .expect("a host copy of a 4K interface target");
        let descriptor = unsafe { texture.GetDesc() };
        (descriptor.Width, descriptor.Height, is_halved(&texture))
    }

    fn child(case: &str) {
        let (size, halves) = case.split_once(':').expect("a case of size:halves");
        let (w, h) = size.split_once('x').expect("a size of WxH");
        output_mode::set_present_size(w.parse().expect("a width"), h.parse().expect("a height"));
        host::host().expect("a D3D12 device");
        let expected = if halves == "true" {
            (1920, 1080, true)
        } else {
            (3840, 2160, false)
        };
        assert_eq!(
            made(TARGET_UNORDERED),
            expected,
            "{case}: the interface target"
        );
        assert_eq!(
            made(1),
            (3840, 2160, false),
            "{case}: a target without unordered access keeps its size"
        );
    }

    #[test]
    #[ignore = "requires D3D12"]
    fn d3d12_ui_half_halves_targets_only_when_sharing_and_1080p() {
        if let Ok(case) = std::env::var(CHILD) {
            child(&case);
            return;
        }
        let cases = [
            ("1", "1920x1080", Some("1"), true),
            ("1", "1920x1080", None, false),
            ("1", "1920x1080", Some("0"), false),
            ("0", "1920x1080", Some("1"), false),
            ("1", "3840x2160", Some("1"), false),
            ("1", "2560x1080", Some("1"), false),
        ];
        for (share, size, opt_in, halves) in cases {
            let mut run =
                std::process::Command::new(std::env::current_exe().expect("test executable"));
            run.args([
                "--exact",
                "ui_half::tests::d3d12_ui_half_halves_targets_only_when_sharing_and_1080p",
                "--ignored",
                "--test-threads=1",
                "--nocapture",
            ])
            .env(CHILD, format!("{size}:{halves}"))
            .env("VELO_ALIAS_SHARE", share);
            match opt_in {
                Some(value) => run.env("VELO_UI_HALF", value),
                None => run.env_remove("VELO_UI_HALF"),
            };
            let status = run.status().expect("a child test run");
            assert!(
                status.success(),
                "share {share}, output {size}, VELO_UI_HALF {opt_in:?}: halved {halves} expected"
            );
        }
    }
}
