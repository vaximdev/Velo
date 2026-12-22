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
        "8e46256968b8de14e3f7f479788e310c1277601ec99a51f98af52586277619d4",
    ),
    (
        Scene::LauncherGraphics,
        "07460af594929a69884144269b1a689745f3a3a04567057fb78741732674d81a",
    ),
    (
        Scene::IngameQuicksheetHud,
        "e5c5e7fe8879f908ba704337aba7240e124e8d62154da34b9e75cdb7bca89602",
    ),
    (
        Scene::IngameCompactHud,
        "19491bec5ee22e1d00d801e758cc2d3435d1d144929dabfda60b735484ffbb7b",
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
