use std::env;
use std::fs;
use std::path::PathBuf;
use velo_ui::soft;

use velo_ingame_ui::prewarm::boot_bar;
use velo_ingame_ui::settings::{SettingId, Settings, value};
use velo_ingame_ui::showcase::{RecordingHost, display_4k};
use velo_ingame_ui::{OverlayShell, PrewarmLook, PrewarmReport};
use velo_ui::primitives::{FramePacket, OutputSpec};
use velo_ui::raster::{Image, render};
use velo_ui::shade::UiParams;
use velo_ui::text::{ATLAS_SIZE, TextSystem};

const W: u32 = 1920;
const H: u32 = 1080;

fn solid(rgb: [u8; 3]) -> Image {
    let rgba = (0..W * H)
        .flat_map(|_| [rgb[0], rgb[1], rgb[2], 255])
        .collect();
    Image {
        width: W,
        height: H,
        rgba,
    }
}

fn bright_scene() -> Image {
    let mut rgba = Vec::with_capacity((W * H * 4) as usize);
    for index in 0..H {
        for this_index in 0..W {
            let v = index as f32 / H as f32;
            let sun =
                (1.0 - ((this_index as f32 - 1300.0).hypot(index as f32 - 160.0) / 900.0)).max(0.0);
            let [r, g, b] = if v < 0.62 {
                [
                    168.0 + 80.0 * sun + 40.0 * v,
                    206.0 + 49.0 * sun,
                    244.0 + 11.0 * sun,
                ]
            } else {
                [
                    196.0 - 60.0 * (v - 0.62),
                    182.0 - 70.0 * (v - 0.62),
                    150.0 - 60.0 * (v - 0.62),
                ]
            };
            rgba.extend([
                r.min(255.0) as u8,
                g.min(255.0) as u8,
                b.min(255.0) as u8,
                255,
            ]);
        }
    }
    Image {
        width: W,
        height: H,
        rgba,
    }
}

fn shot(summary: PrewarmReport, backdrop: &Image) -> Image {
    let quiet = Settings::defaults()
        .with(SettingId::BootHint, value::OFF)
        .with(SettingId::PerfHud, value::HUD_OFF);
    let specification = OutputSpec::new(W, H, 1);
    let mut shell = OverlayShell::new(quiet, display_4k(), 0.0);
    let mut host = RecordingHost::default();
    let mut contents = TextSystem::new();
    let mut packet = FramePacket::with_capacity();
    shell.set_prewarm(summary, 0.1);
    let t = 1.5;
    shell.set_prewarm(summary, t);
    shell.tick(t, &mut host);
    assert_ne!(
        shell
            .build(&mut packet, &mut contents, specification, 1)
            .unwrap(),
        0
    );
    render(
        &packet,
        backdrop,
        contents.atlas().pixels(),
        ATLAS_SIZE,
        UiParams::default(),
    )
}

fn changed(displayed: &Image, backdrop: &Image) -> Vec<(u32, u32)> {
    displayed
        .rgba
        .chunks_exact(4)
        .zip(backdrop.rgba.chunks_exact(4))
        .enumerate()
        .filter(|(_, (chunk, this_chunk))| chunk != this_chunk)
        .map(|(index, _)| (index as u32 % W, index as u32 / W))
        .collect()
}

fn bounds(px: &[(u32, u32)]) -> (u32, u32, u32, u32) {
    px.iter()
        .fold((u32::MAX, u32::MAX, 0, 0), |(x0, y0, x1, y1), &(x, y)| {
            (x0.min(x), y0.min(y), x1.max(x), y1.max(y))
        })
}

fn save(name: &str, picture: &Image) {
    let Some(folder) = env::var_os("VELO_PREWARM_SHOTS").map(PathBuf::from) else {
        return;
    };
    fs::create_dir_all(&folder).unwrap();
    soft::write_png(picture, &folder.join(name)).unwrap();
}

const BOOT_SLATE: [u8; 3] = [0x35, 0x36, 0x43];

fn assert_centered(px: &[(u32, u32)], name: &str) {
    let (x0, y0, x1, y1) = bounds(px);
    let mid_x = (x0 + x1) as i64 / 2 - W as i64 / 2;
    assert!(
        mid_x.abs() <= 2,
        "{name}: drawn {x0}..{x1}, off center by {mid_x}"
    );
    assert!(
        y0 >= H * 40 / 100 && y1 <= H * 60 / 100,
        "{name}: drawn rows {y0}..{y1}"
    );
    assert!(x1 - x0 <= 600, "{name}: {} px wide", x1 - x0);
}

#[test]
fn the_boot_screen_sits_in_the_middle_of_the_slate_boot_backdrop() {
    let backdrop = solid(BOOT_SLATE);
    let bar = boot_bar(W as f32, H as f32);
    for (name, summary) in [
        (
            "01_boot_compiling_97pct_1080p.png",
            PrewarmReport::active(58_565, 60_620, false, PrewarmLook::Boot),
        ),
        (
            "02_boot_loading_42pct_1080p.png",
            PrewarmReport::active(25_460, 60_620, true, PrewarmLook::Boot),
        ),
    ] {
        let picture = shot(summary, &backdrop);
        let px = changed(&picture, &backdrop);
        assert!(px.len() > 3000, "{name}: {} pixels", px.len());
        assert_centered(&px, name);
        assert!(
            px.iter().any(|&(_, item)| item as f32 > bar.bottom() + 4.0),
            "{name}: no readout under the bar"
        );
        save(name, &picture);
    }
}

#[test]
fn an_unknown_total_pulses_the_bar_and_shows_no_count() {
    let backdrop = solid(BOOT_SLATE);
    let bar = boot_bar(W as f32, H as f32);
    let picture = shot(
        PrewarmReport::active(0, 0, false, PrewarmLook::Boot),
        &backdrop,
    );
    let px = changed(&picture, &backdrop);
    assert_centered(&px, "of == 0");
    assert!(
        px.iter()
            .all(|&(_, item)| item as f32 <= bar.bottom() + 1.0),
        "a count or percent was drawn for an unknown total"
    );
    save("03_boot_compiling_0pct_init_1080p.png", &picture);
}

#[test]
fn the_gameplay_banner_is_a_top_pill_that_leaves_the_middle_alone() {
    let backdrop = bright_scene();
    let picture = shot(
        PrewarmReport::active(812, 4_096, false, PrewarmLook::Banner),
        &backdrop,
    );
    let px = changed(&picture, &backdrop);
    let (x0, y0, x1, y1) = bounds(&px);
    assert!(px.len() > 2000, "{} pixels", px.len());
    assert!(y0 >= 4 && y1 <= 40, "the pill spans rows {y0}..{y1}");
    assert!(
        ((x0 + x1) as i64 / 2 - W as i64 / 2).abs() <= 2,
        "the pill spans {x0}..{x1}"
    );
    assert!(x1 - x0 < W / 3);
    save("04_gameplay_banner_optin_1080p.png", &picture);
}
