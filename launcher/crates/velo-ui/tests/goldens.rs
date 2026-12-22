use sha2::{Digest, Sha256};
use velo_ui::backdrop;
use velo_ui::primitives::{FramePacket, OutputSpec};
use velo_ui::raster::render;
use velo_ui::shade::UiParams;
use velo_ui::text::{ATLAS_SIZE, TextSystem};
use velo_ui::views::{Scene, SceneState, build};

const GOLDENS_1080P: [(Scene, &str); 4] = [
    (
        Scene::LauncherHome,
        "c45cc58c45c5cf9e757db94ea6cb30cdbad59e9108824bb7d39c9a68bed6c72e",
    ),
    (
        Scene::LauncherGraphics,
        "a16d4aeb78fbc57e88028cd1e6d0b072d4a128786c7f987d45a0db7ea1684b63",
    ),
    (
        Scene::IngameQuicksheetHud,
        "239ba49c5ccecb3aa758610d2b9e0727e889f8de52c245f59dbf576929e01c62",
    ),
    (
        Scene::IngameCompactHud,
        "ea80eac237abcd19d3030c354255dbf452f8053f80f91b21f4115c1eebb8a927",
    ),
];

fn rendered_hash(scene: Scene, width: u32, height: u32) -> String {
    let mut contents = TextSystem::new();
    let mut packet = FramePacket::with_capacity();
    build(
        scene,
        &mut packet,
        &mut contents,
        OutputSpec::new(width, height, 1),
        1,
        &SceneState::default(),
    )
    .unwrap();
    let background = backdrop::for_scene(scene.is_launcher(), width, height, None);
    let picture = render(
        &packet,
        &background,
        contents.atlas().pixels(),
        ATLAS_SIZE,
        UiParams::default(),
    );
    Sha256::digest(&picture.rgba)
        .iter()
        .map(|item| format!("{item:02x}"))
        .collect()
}

#[test]
fn procedural_1080p_scenes_match_their_goldens() {
    let mismatches: Vec<String> = GOLDENS_1080P
        .iter()
        .filter_map(|(scene, golden)| {
            let actual = rendered_hash(*scene, 1920, 1080);
            (actual != *golden).then(|| format!("{}: {actual}", scene.file_name()))
        })
        .collect();
    assert!(
        mismatches.is_empty(),
        "golden mismatch:\n{}",
        mismatches.join("\n")
    );
}

#[test]
fn rendering_twice_is_bit_identical() {
    assert_eq!(
        rendered_hash(Scene::IngameQuicksheetHud, 640, 360),
        rendered_hash(Scene::IngameQuicksheetHud, 640, 360)
    );
}
