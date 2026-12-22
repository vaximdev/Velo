use super::*;
use std::env;
use std::fs;
use std::process;

use std::sync::atomic::{AtomicU32, Ordering};

struct TestDir(PathBuf);

impl TestDir {
    fn new() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let add = NEXT.fetch_add(1, Ordering::Relaxed);
        let folder = env::temp_dir().join(format!("velo-catalog-{}-{add}", process::id()));
        let _ = fs::remove_dir_all(&folder);
        fs::create_dir_all(&folder).unwrap();
        TestDir(folder)
    }

    fn with(self, name: &str, raw_bytes: &[u8]) -> Self {
        fs::write(self.0.join(name), raw_bytes).unwrap();
        self
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn words(values: &[u32]) -> Vec<u8> {
    values
        .iter()
        .flat_map(|value| value.to_le_bytes())
        .collect()
}

fn sub(category: u32, raw_bytes: &[u8]) -> Vec<u8> {
    [
        words(&[category, raw_bytes.len() as u32]),
        raw_bytes.to_vec(),
    ]
    .concat()
}

fn blend(padding: u8) -> Vec<u8> {
    let mut payload = words(&[0, 0]);
    for _ in 0..8 {
        payload.extend(words(&[1, 0, 5, 6, 1, 2, 1, 1, 4]));
        payload.push(15);
        payload.extend([padding; 3]);
    }
    payload
}

fn rasterizer(depth_bias_clamp: f32) -> Vec<u8> {
    words(&[3, 3, 0, 0, depth_bias_clamp.to_bits(), 0, 1, 0, 0, 0, 0])
}

fn input_layout(names: &[&str]) -> Vec<u8> {
    let mut payload = words(&[names.len() as u32]);
    for (index, name) in names.iter().enumerate() {
        payload.extend(words(&[name.len() as u32]));
        payload.extend(name.as_bytes());
        payload.extend(words(&[0, 2, 0, 12 * index as u32, 0, 0]));
    }
    payload
}

fn depth_stencil(padding: u8) -> Vec<u8> {
    let mut payload = words(&[1, 1, 4, 0]);
    payload.extend([0xff, 0xff, padding, padding]);
    payload.extend(words(&[1, 1, 1, 8, 1, 1, 1, 8, 0]));
    payload.extend([padding; 4]);
    payload
}

fn state_with(padding: u8, names: &[&str]) -> Vec<u8> {
    [
        sub(BLEND, &blend(padding)),
        sub(SAMPLE_MASK, &words(&[u32::MAX])),
        sub(RASTERIZER, &rasterizer(0.0)),
        sub(INPUT_LAYOUT, &input_layout(names)),
        sub(TOPOLOGY, &words(&[3])),
        sub(TARGETS, &words(&[28, 0, 0, 0, 0, 0, 0, 0, 1])),
        sub(DEPTH_FORMAT, &words(&[45])),
        sub(SAMPLES, &words(&[1, 0])),
        sub(DEPTH_STENCIL1, &depth_stencil(padding)),
    ]
    .concat()
}

fn state(padding: u8) -> Vec<u8> {
    state_with(padding, &["POSITION", "TEXCOORD", "BLENDINDICES"])
}

fn graphics(vs: u64, ps: u64, current_state: Vec<u8>) -> Recipe {
    Recipe {
        shaders: vec![(0, vs), (1, ps)],
        state: Some(current_state),
    }
}

fn compute(cs: u64) -> Recipe {
    Recipe {
        shaders: vec![(5, cs)],
        state: None,
    }
}

fn mesh(millis: u64, ps: u64, current_state: Vec<u8>) -> Recipe {
    Recipe {
        shaders: vec![(7, millis), (1, ps)],
        state: Some(current_state),
    }
}

fn parsed(raw_bytes: &[u8]) -> Result<BTreeSet<Recipe>> {
    let mut recipes = BTreeSet::new();
    parse_recipes(raw_bytes, |r| {
        recipes.insert(r);
    })?;
    Ok(recipes)
}

fn refusal(current_state: Vec<u8>) -> String {
    format!(
        "{:#}",
        parsed(&recipe_list([&graphics(1, 2, current_state)])).unwrap_err()
    )
}

const A: &str = "0123456789abcdef0123456789abcdef";
const B: &str = "fe82fb68eae0270d80818df967132d79";
const C: &str = "ffffffffffffffffffffffffffffffff";

#[test]
fn sanitizing_zeroes_exactly_the_padding_and_keeps_every_field() {
    let is_dirty = state(0xab);
    let clean = sanitize_state(&is_dirty).unwrap();
    assert_eq!(clean, state(0));
    assert_eq!(sanitize_state(&clean).unwrap(), clean);
    let modified = is_dirty.iter().zip(&clean).filter(|(d, c)| d != c).count();
    assert_eq!(modified, 8 * 3 + 2 + 4);
    assert_eq!(clean.len(), is_dirty.len());
}

#[test]
fn recipes_round_trip_through_the_catalog_with_one_shared_state() {
    let raw_value = [
        graphics(1, 2, state(0x5a)),
        graphics(3, 2, state(0)),
        mesh(4, 2, state(0x11)),
        compute(5),
        compute(5),
    ];
    let recipes = parsed(&recipe_list(&raw_value)).unwrap();
    assert_eq!(recipes.len(), 4);
    assert!(
        recipes
            .iter()
            .filter_map(|recipe| recipe.state.as_ref())
            .all(|item| *item == state(0))
    );
    let (file, raw_length) = encode(&recipes).unwrap();
    assert!(file.starts_with(b"VICPSOS2") && raw_length > 0);
    let decoded = decode(&file).unwrap();
    assert_eq!(decoded, recipes);
    assert_eq!(parsed(&recipe_list(&decoded)).unwrap(), recipes);
    assert_eq!(encode(&decoded).unwrap().0, file);
    let flag_bits: Vec<u8> = recipes.iter().map(Recipe::tier_flags).collect();
    assert_eq!(flag_bits, [0, 0, TIER_COMPUTE, TIER_MESH]);
}

#[test]
fn a_torn_final_record_is_left_out_and_counted() {
    let mut list = recipe_list([&compute(9), &graphics(1, 2, state(0))]);
    list.extend(100u32.to_le_bytes());
    list.extend([1; 10]);
    let mut visited = 0;
    assert_eq!(parse_recipes(&list, |_| visited += 1).unwrap(), (2, 14));
    assert_eq!(visited, 2);
}

#[test]
fn shader_containers_and_blobs_are_refused_in_every_input_file() {
    for marker in ["VICPSHD1", "VICBLOB1", "VSH2", "DXBC"] {
        for file in [RECIPES_FILE, DRAWN_FILE, QUADS_FILE] {
            let folder = TestDir::new().with(file, format!("{marker}\0\0\0\0").as_bytes());
            let error = merge_dir(&mut Merged::default(), &folder.0).unwrap_err();
            assert!(
                format!("{error:#}").contains(&format!("refused: {marker}")),
                "{marker} {file}"
            );
        }
    }
}

#[test]
fn only_whitelisted_input_semantics_pass() {
    for name in SEMANTICS {
        assert!(sanitize_state(&state_with(0, &[name])).is_ok(), "{name}");
    }
    for name in ["SECRET_GAME_STR", "position", "SV_Position", "COLOR\0"] {
        assert!(
            refusal(state_with(0, &[name])).contains("is not allowed"),
            "{name}"
        );
    }
}

#[test]
fn unknown_or_repeated_kinds_bad_sizes_and_out_of_range_values_are_refused() {
    let base = state(0);
    let with = |extra: Vec<u8>| [base.clone(), extra].concat();
    assert!(refusal(with(sub(1, b"DXBC shader"))).contains("kind 1 is not allowed"));
    assert!(refusal(with(sub(11, &[0; 8]))).contains("kind 11 is not allowed"));
    assert!(refusal(with(sub(TOPOLOGY, &words(&[3])))).contains("kind 14 twice"));
    let mut wide_blend = blend(0);
    wide_blend.push(0);
    assert!(refusal(sub(BLEND, &wide_blend)).contains("bytes past its fields"));
    assert!(refusal(sub(BLEND, &blend(0)[..327])).contains("truncated"));
    let mut bad_factor = blend(0);
    bad_factor[16..20].copy_from_slice(&99u32.to_le_bytes());
    assert!(refusal(sub(BLEND, &bad_factor)).contains("outside"));
    assert!(refusal(sub(RASTERIZER, &rasterizer(f32::NAN))).contains("non-finite"));
    assert!(refusal(sub(SAMPLES, &words(&[0, 0]))).contains("outside"));
}

#[test]
fn compute_recipes_carry_no_state_and_graphics_recipes_need_one() {
    let stateful_compute = Recipe {
        shaders: vec![(5, 1)],
        state: Some(state(0)),
    };
    let stateless_graphics = Recipe {
        shaders: vec![(0, 1), (1, 2)],
        state: None,
    };
    let compute_and_pixel = Recipe {
        shaders: vec![(5, 1), (1, 2)],
        state: None,
    };
    for recipe in [stateful_compute, stateless_graphics, compute_and_pixel] {
        assert!(parsed(&recipe_list([&recipe])).is_err(), "{recipe:?}");
    }
}

#[test]
fn key_lists_take_whole_lowercase_keys_and_drop_only_a_torn_hex_tail() {
    let keys = |contents: &str| parse_keys(contents.as_bytes());
    let b_tree_set: BTreeSet<String> = [A, B].map(str::to_owned).into();
    assert_eq!(keys(&format!("{B}\n{A}\n{B}\n")).unwrap(), b_tree_set);
    assert_eq!(keys(&format!("{B}\n{A}")).unwrap(), b_tree_set);
    assert_eq!(keys(&format!("{B}\n{A}\nfe82fb")).unwrap(), b_tree_set);
    assert_eq!(keys("").unwrap(), BTreeSet::new());
    assert!(keys(&format!("{}\n", A.to_uppercase())).is_err());
    assert!(keys(&format!("{A}\n\n{B}\n")).is_err());
    assert!(keys(&format!("{A}0\n")).is_err());
    assert!(keys("SECRET_GAME_STR\n").is_err());
}

#[test]
fn merging_is_byte_identical_in_any_input_order() {
    let single = TestDir::new()
        .with(
            RECIPES_FILE,
            &recipe_list([&graphics(1, 2, state(0x33)), &compute(7)]),
        )
        .with(DRAWN_FILE, format!("{B}\n{A}\n").as_bytes())
        .with(QUADS_FILE, format!("{B}\n").as_bytes());
    let two = TestDir::new()
        .with(
            RECIPES_FILE,
            &recipe_list([&compute(7), &mesh(3, 2, state(0x44))]),
        )
        .with(DRAWN_FILE, format!("{C}\n{A}\n").as_bytes());
    let (out_a, out_b) = (TestDir::new(), TestDir::new());
    let merge_result = merge(&[single.0.clone(), two.0.clone()], &out_a.0).unwrap();
    let result = merge(&[two.0.clone(), single.0.clone()], &out_b.0).unwrap();
    assert_eq!(merge_result, result);
    assert_eq!(
        (
            merge_result.recipes_read,
            merge_result.recipes,
            merge_result.compute,
            merge_result.states
        ),
        (4, 3, 1, 1)
    );
    assert_eq!((merge_result.drawn, merge_result.quads), (3, 1));
    for file in [DRAWN_FILE, QUADS_FILE, MASTER_FILE] {
        let raw_bytes = fs::read(out_a.0.join(file)).unwrap();
        assert_eq!(raw_bytes, fs::read(out_b.0.join(file)).unwrap(), "{file}");
    }
    let drawn = fs::read_to_string(out_a.0.join(DRAWN_FILE)).unwrap();
    assert_eq!(drawn, format!("{A}\n{B}\n{C}\n"));
    let master = fs::read(out_a.0.join(MASTER_FILE)).unwrap();
    assert_eq!(master.len(), merge_result.master_bytes);
    assert_eq!(decode(&master).unwrap().len(), 3);
}

#[test]
fn an_input_without_any_catalog_file_is_refused() {
    let empty = TestDir::new();
    assert!(merge(&[empty.0.clone()], &empty.0.join("out")).is_err());
    assert!(merge(&[], &empty.0.join("out")).is_err());
}

fn record(content: &[u8]) -> Vec<u8> {
    [
        RECIPES_TAG.to_vec(),
        (content.len() as u32).to_le_bytes().to_vec(),
        content.to_vec(),
    ]
    .concat()
}

fn compute_body(cs: u64, marker: u8, tail: &[u8]) -> Vec<u8> {
    [
        vec![1, COMPUTE],
        cs.to_le_bytes().to_vec(),
        vec![marker],
        tail.to_vec(),
    ]
    .concat()
}

#[test]
fn a_forbidden_tag_at_a_record_boundary_is_refused_never_torn() {
    for marker in FORBIDDEN_TAGS {
        let mut after_first = recipe_list([&compute(9)]);
        after_first.extend(marker);
        after_first.extend([0; 6]);
        let mut torn_body = recipe_list([&compute(9)]);
        torn_body.extend(1000u32.to_le_bytes());
        torn_body.extend(marker);
        let mut at_start = RECIPES_TAG.to_vec();
        at_start.extend(marker);
        for list in [after_first, torn_body, at_start] {
            let error = format!("{:#}", parsed(&list).unwrap_err());
            assert!(
                error.contains(&format!("refused: {}", String::from_utf8_lossy(marker))),
                "{error}"
            );
        }
    }
}

#[test]
fn a_compute_stream_with_an_empty_state_vector_is_a_compute_recipe() {
    let expected: BTreeSet<Recipe> = [compute(7)].into();
    assert_eq!(parsed(&record(&compute_body(7, 0, &[]))).unwrap(), expected);
    assert_eq!(parsed(&record(&compute_body(7, 1, &[]))).unwrap(), expected);
    for (marker, tail) in [(1, state(0)), (0, vec![0xaa]), (1, vec![0xaa]), (2, vec![])] {
        assert!(
            parsed(&record(&compute_body(7, marker, &tail))).is_err(),
            "{marker} {tail:?}"
        );
    }
}

#[test]
fn bytes_after_the_zlib_stream_are_refused() {
    let recipes: BTreeSet<Recipe> = [compute(5), graphics(1, 2, state(0))].into();
    let (file, _) = encode(&recipes).unwrap();
    assert_eq!(decode(&file).unwrap(), recipes);
    for extra in [&[0u8][..], b"DXBC", &file[12..]] {
        let longer = [file.as_slice(), extra].concat();
        assert!(
            format!("{:#}", decode(&longer).unwrap_err()).contains("past the zlib stream"),
            "{extra:?}"
        );
    }
    assert!(decode(&file[..file.len() - 1]).is_err());
}

#[test]
fn oversized_lengths_and_counts_are_refused_before_allocating() {
    let mut huge = MASTER_TAG.to_vec();
    huge.extend(u32::MAX.to_le_bytes());
    assert!(format!("{:#}", decode(&huge).unwrap_err()).contains("byte limit"));
    let mut empty_body = MASTER_TAG.to_vec();
    empty_body.extend(64u32.to_le_bytes());
    assert!(decode(&empty_body).is_err());
    let too_many_recipes = [0u32.to_le_bytes(), u32::MAX.to_le_bytes()].concat();
    assert!(
        format!(
            "{:#}",
            decode(&pack(&too_many_recipes).unwrap()).unwrap_err()
        )
        .contains("limit")
    );
    let too_many_states = u32::MAX.to_le_bytes();
    assert!(
        format!(
            "{:#}",
            decode(&pack(&too_many_states).unwrap()).unwrap_err()
        )
        .contains("index")
    );
    assert!(pack(&vec![0; MAX_PAYLOAD_BYTES + 1]).is_err());
    assert!(
        sanitize_state(&vec![0; MAX_STATE_BYTES + 1])
            .unwrap_err()
            .to_string()
            .contains("limit")
    );
    let folder = TestDir::new().with(DRAWN_FILE, &[b'a'; 9]);
    assert!(read_capped(&folder.0.join(DRAWN_FILE), 8).is_err());
    assert_eq!(
        read_capped(&folder.0.join(DRAWN_FILE), 9).unwrap(),
        [b'a'; 9]
    );
}

#[test]
fn undefined_or_conflicting_d3d12_values_are_refused() {
    for factor in [12u32, 13] {
        let mut bad = blend(0);
        bad[16..20].copy_from_slice(&factor.to_le_bytes());
        assert!(refusal(sub(BLEND, &bad)).contains("outside"), "{factor}");
    }
    let mut both = blend(0);
    both[8..12].copy_from_slice(&1u32.to_le_bytes());
    both[12..16].copy_from_slice(&1u32.to_le_bytes());
    assert!(refusal(sub(BLEND, &both)).contains("both enabled"));
    let raster = |forced: u32| words(&[3, 3, 0, 0, 0, 0, 1, 0, 0, forced, 0]);
    assert!(refusal(sub(RASTERIZER, &raster(3))).contains("outside"));
    assert!(refusal(sub(TOPOLOGY, &words(&[64]))).contains("outside"));
    assert!(refusal(sub(DEPTH_FORMAT, &words(&[2]))).contains("outside"));
    for succeeded in [
        sub(RASTERIZER, &raster(16)),
        sub(TOPOLOGY, &words(&[19])),
        sub(TOPOLOGY, &words(&[32])),
        sub(DEPTH_FORMAT, &words(&[118])),
    ] {
        assert_eq!(sanitize_state(&succeeded).unwrap(), succeeded);
    }
}

#[test]
fn inactive_render_target_formats_are_zeroed() {
    let is_dirty = sub(TARGETS, &words(&[28, 10, 87, 0, 0, 0, 0, 999, 1]));
    let clean = sub(TARGETS, &words(&[28, 0, 0, 0, 0, 0, 0, 0, 1]));
    assert_eq!(sanitize_state(&is_dirty).unwrap(), clean);
    assert!(
        refusal(sub(TARGETS, &words(&[28, 0, 0, 0, 0, 0, 0, 0, 9]))).contains("render targets")
    );
    assert!(refusal(sub(TARGETS, &words(&[999, 0, 0, 0, 0, 0, 0, 0, 1]))).contains("format"));
    let stored: BTreeSet<Recipe> = [graphics(1, 2, clean)].into();
    let (file, _) = encode(&stored).unwrap();
    assert_eq!(
        parsed(&recipe_list([&graphics(1, 2, is_dirty)])).unwrap(),
        stored
    );
    assert_eq!(decode(&file).unwrap(), stored);
}
