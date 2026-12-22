use std::env;
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

#[allow(dead_code)]
#[path = "build_normalize.rs"]
mod normalize;

const SOURCES: &[&str] = &[
    "bvh.rs",
    "det.rs",
    "dxbc.rs",
    "dxil.rs",
    "emit/bitcode.rs",
    "emit/bitcode/d2.rs",
    "emit/bitcode/d2/vote_lut.rs",
    "emit/bitcode/lds_preload.rs",
    "emit/bitcode/load_vec.rs",
    "emit/bitcode/opt.rs",
    "emit/bitcode/opt/blackwell_reg.rs",
    "emit/bitcode/opt/bounded_loops.rs",
    "emit/bitcode/opt/cbv_remat.rs",
    "emit/bitcode/opt/certain_loads.rs",
    "emit/bitcode/opt/finite_legacy_mul.rs",
    "emit/bitcode/opt/flm3.rs",
    "emit/bitcode/opt/flm_bounds.rs",
    "emit/bitcode/opt/gfx_flow.rs",
    "emit/bitcode/opt/guarded.rs",
    "emit/bitcode/opt/guarded_facts.rs",
    "emit/bitcode/opt/half_lanes.rs",
    "emit/bitcode/opt/hot4k.rs",
    "emit/bitcode/opt/lds_init.rs",
    "emit/bitcode/opt/loop_guard_break.rs",
    "emit/bitcode/opt/phi_forwarders.rs",
    "emit/bitcode/opt/pressure.rs",
    "emit/bitcode/opt/resolve_reads.rs",
    "emit/bitcode/opt/retry.rs",
    "emit/bitcode/opt/sm120_picks.rs",
    "emit/bitcode/opt/trial.rs",
    "emit/bitcode/opt/use_recompute.rs",
    "emit/bitcode/opt/use_recompute/measured.rs",
    "emit/bitcode/opt/wavec_barriers.rs",
    "emit/bitcode/opt/bitcode_passes.rs",
    "emit/bitcode/pairs.rs",
    "emit/bitcode/pass.rs",
    "emit/bitcode/reuse.rs",
    "emit/bitcode/structural.rs",
    "emit/bitcode/uniform_analysis.rs",
    "emit/bitcode/uniformity.rs",
    "emit/bitcode/verify.rs",
    "emit/by_hash.rs",
    "emit/by_hash/tune_table.rs",
    "emit/const_fold.rs",
    "emit/container.rs",
    "emit/counted.rs",
    "emit/f16native.rs",
    "emit/halves.rs",
    "emit/interphigh.rs",
    "emit/lower.rs",
    "emit/lower/quad_perm.rs",
    "emit/store_provenance.rs",
    "emit/made.rs",
    "emit/meshcounts.rs",
    "emit/meshexact.rs",
    "emit/mod.rs",
    "emit/rect.rs",
    "emit/sampler.rs",
    "emit/shader.rs",
    "emit/threading.rs",
    "emit/tile_balance.rs",
    "emit/wave.rs",
    "gfx10/fields.rs",
    "gfx10/mod.rs",
    "gfx10/opcodes.rs",
    "gfx10/sp3.rs",
    "io.rs",
    "ir.rs",
    "lib.rs",
    "native.rs",
    "resource.rs",
    "spill.rs",
    "structure.rs",
    "tile_alloc.rs",
];

const SCOPED_SOURCES: &[&str] = &[
    "emit/by_hash/rr_raw.rs",
    "emit/lower/rr_raw.rs",
    "emit/hdr_join.rs",
    "emit/join.rs",
    "emit/alike.rs",
    "emit/bitcode/mesh_fold.rs",
    "emit/bitcode/opt/mesh_fold_v2.rs",
    "emit/exchanges.rs",
    "emit/intersect.rs",
    "emit/lower/perm.rs",
    "emit/own_bits.rs",
    "emit/rayquery.rs",
    "emit/sites.rs",
    "emit/sites/sun_shadows.rs",
    "emit/sun_alpha.rs",
    "emit/sun_rr.rs",
];

const DATA_SOURCES: &[&str] = &[
    "emit/bitcode/opt/blackwell_cliff_table.rs",
    "emit/join/hdr_join.ll",
    "emit/by_hash/alike.rs",
    "emit/by_hash/batched_lane_reads.rs",
    "emit/by_hash/bounded_scalar_reads.rs",
    "emit/by_hash/cascades_alpha_cb.rs",
    "emit/by_hash/chosen_samplers.rs",
    "emit/by_hash/code.rs",
    "emit/by_hash/counted_views.rs",
    "emit/by_hash/cube_arrays.rs",
    "emit/by_hash/defrag_scan.rs",
    "emit/by_hash/exchanged_adds.rs",
    "emit/by_hash/fog_tile_bounds.rs",
    "emit/by_hash/hair_shadows.rs",
    "emit/by_hash/half_wave_lds.rs",
    "emit/by_hash/idle_raw_loads.rs",
    "emit/by_hash/lds_bytes.rs",
    "emit/by_hash/loops_open.rs",
    "emit/by_hash/ordered_views.rs",
    "emit/by_hash/own_barriers.rs",
    "emit/by_hash/rounded_point_samples.rs",
    "emit/by_hash/rt_opaque.rs",
    "emit/by_hash/rules.rs",
    "emit/by_hash/snapshot_lane_reads.rs",
    "emit/by_hash/sound_legacy_muls.rs",
    "emit/by_hash/stripped_gone.rs",
    "emit/by_hash/tiled_shadow_pairs.rs",
    "emit/by_hash/tune_table_entries.rs",
    "emit/by_hash/whole.rs",
    "emit/sites/table.rs",
    "emit/sites/table/002e93a6cc2aa355.rs",
    "emit/sites/table/02737aba304c298a.rs",
    "emit/sites/table/07c93bfb77fecebb.rs",
    "emit/sites/table/0873f80dd84a3c5c.rs",
    "emit/sites/table/08e50a381bf0a55d.rs",
    "emit/sites/table/0e64f14fae060d04.rs",
    "emit/sites/table/0f9382de73901605.rs",
    "emit/sites/table/0fa0a1fcb90a8d21.rs",
    "emit/sites/table/1250dc0656b3c091.rs",
    "emit/sites/table/17829ac71aab4e8d.rs",
    "emit/sites/table/221925bf9ed4e06e.rs",
    "emit/sites/table/22f3f0f74693bff9.rs",
    "emit/sites/table/306e8053bb5c7b83.rs",
    "emit/sites/table/32ed072b9f845048.rs",
    "emit/sites/table/3592426e3e9142d8.rs",
    "emit/sites/table/36f04a4ed0ad1d9b.rs",
    "emit/sites/table/381ef16494cc782d.rs",
    "emit/sites/table/3adb6fc86da11a5b.rs",
    "emit/sites/table/3d121c93c7f9a057.rs",
    "emit/sites/table/41d9434155880e8a.rs",
    "emit/sites/table/43ce3255529b200a.rs",
    "emit/sites/table/47c46db387f30d7e.rs",
    "emit/sites/table/4e816e1ef600ddcf.rs",
    "emit/sites/table/51ada146938b49a2.rs",
    "emit/sites/table/534b3645dd344ab2.rs",
    "emit/sites/table/559d9f0184e15fe3.rs",
    "emit/sites/table/5f13c9550dc4ab39.rs",
    "emit/sites/table/645f920002a6a43f.rs",
    "emit/sites/table/693d1d787d4a22eb.rs",
    "emit/sites/table/6d7fe7745ab9c6d8.rs",
    "emit/sites/table/7ec122fc9eedf367.rs",
    "emit/sites/table/813783478ebb80e6.rs",
    "emit/sites/table/881646f629ed5b13.rs",
    "emit/sites/table/8e5d070d8d4793ea.rs",
    "emit/sites/table/96ccb14ef981fd85.rs",
    "emit/sites/table/9701445db7a7e2f9.rs",
    "emit/sites/table/9ac4b1d124bf5473.rs",
    "emit/sites/table/9ad3577822ed8af2.rs",
    "emit/sites/table/a1b20bc47e3c9597.rs",
    "emit/sites/table/a41f0b553a07e79d.rs",
    "emit/sites/table/a74a0746279f960d.rs",
    "emit/sites/table/a96bb7e19625fc8d.rs",
    "emit/sites/table/aeb93e0888250bd3.rs",
    "emit/sites/table/afeea48bbb9913ad.rs",
    "emit/sites/table/b0f711280e298008.rs",
    "emit/sites/table/b1e1f8b58b12a8bb.rs",
    "emit/sites/table/b58eb3ca6ee46427.rs",
    "emit/sites/table/be1e7049f0bd75d0.rs",
    "emit/sites/table/be59cd593738e557.rs",
    "emit/sites/table/c2d3fdeffa839418.rs",
    "emit/sites/table/c44697c4f620d86e.rs",
    "emit/sites/table/ca91c1392fd098a4.rs",
    "emit/sites/table/caf96a3229145fa6.rs",
    "emit/sites/table/d50c03da6d935d87.rs",
    "emit/sites/table/d5f6125b52723fc9.rs",
    "emit/sites/table/dbdbf36298727135.rs",
    "emit/sites/table/e8c962358d862e3f.rs",
    "emit/sites/table/e9c39e7efe3c508d.rs",
    "emit/sites/table/f22a76fcb967ee59.rs",
    "emit/sites/table/f607780aa8e502d0.rs",
    "emit/sites/table/f656e96a62bb116b.rs",
    "emit/sites/table/f76abe011ea678b3.rs",
    "emit/sites/table/fb515ca95d694c18.rs",
    "emit/sites/table/ffd9788ba9fec033.rs",
];

const AUX_SOURCES: &[&str] = &[
    "emit/bitcode/cbuffer_rows.rs",
    "emit/buffer_tests.rs",
    "emit/by_hash/wide_tiles_tests.rs",
    "emit/execz_tests.rs",
    "emit/host.rs",
    "emit/partial_wave_tests.rs",
    "emit/sites/derive.rs",
    "emit/sites/local.rs",
    "emit/user_zero_rows_tests.rs",
    "emit/validator.rs",
    "ir/tests.rs",
];

fn main() {
    emit_translator_digest();
    link_bitwuzla();
}

fn read_listed(src: &Path, name: &str) -> String {
    let file_path = src.join(name);
    println!("cargo:rerun-if-changed={}", file_path.display());
    fs::read_to_string(&file_path)
        .unwrap_or_else(|error| panic!("listed source {name} cannot be read: {error}"))
}

fn byte_array(raw_bytes: &[u8; 32]) -> String {
    let mut output = String::from("[");
    for byte in raw_bytes {
        write!(output, "{byte:#04x},").unwrap();
    }
    output.push(']');
    output
}

fn name_list(contents: &mut String, name: &str, names: &[&str]) {
    write!(contents, "const {name}: &[&str] = &[").unwrap();
    for this_name in names {
        write!(contents, "{this_name:?},").unwrap();
    }
    contents.push_str("];\n");
}

fn emit_translator_digest() {
    let manifest = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let source = manifest.join("src");
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=build_normalize.rs");
    println!("cargo:rerun-if-changed={}", source.display());
    let core: Vec<(&str, String)> = SOURCES
        .iter()
        .map(|&this_source| (this_source, read_listed(&source, this_source)))
        .collect();
    let translator = blake3::hash(&normalize::digest_input(
        normalize::TRANSLATOR_DOMAIN,
        core.iter().map(|(n, t)| (*n, t.as_str())),
    ));
    let mut output = String::new();
    writeln!(
        output,
        "#[doc = \"Digest of the translator's normalized sources ([`sources`]).\"]\npub const TRANSLATOR_DIGEST: [u8; 32] = {};",
        byte_array(translator.as_bytes())
    )
    .unwrap();
    output.push_str("#[doc = \"Digest of each scoped source ([`scoped_sources`]), fed only for the programs it can apply to.\"]\npub const SCOPED_DIGESTS: &[(&str, [u8; 32])] = &[");
    for &name in SCOPED_SOURCES {
        let contents = read_listed(&source, name);
        let digest = blake3::hash(&normalize::digest_input(
            normalize::SCOPED_DOMAIN,
            [(name, contents.as_str())],
        ));
        write!(output, "({name:?}, {}),", byte_array(digest.as_bytes())).unwrap();
    }
    output.push_str("];\n");
    for &name in DATA_SOURCES.iter().chain(AUX_SOURCES) {
        read_listed(&source, name);
    }
    name_list(&mut output, "SOURCE_LIST", SOURCES);
    name_list(&mut output, "SCOPED_SOURCE_LIST", SCOPED_SOURCES);
    name_list(&mut output, "DATA_SOURCE_LIST", DATA_SOURCES);
    name_list(&mut output, "AUX_SOURCE_LIST", AUX_SOURCES);
    let destination =
        PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR")).join("translator_digest.rs");
    fs::write(destination, output).expect("translator_digest.rs");
}

fn link_bitwuzla() {
    if env::var_os("CARGO_FEATURE_SMT_VERIFY").is_none()
        || env::var("CARGO_CFG_TARGET_FAMILY").as_deref() != Ok("unix")
    {
        return;
    }
    println!("cargo:rerun-if-env-changed=BITWUZLA_LIB_DIR");
    println!("cargo:rerun-if-env-changed=VELO_TOOLS");
    let lib_folder = env::var_os("BITWUZLA_LIB_DIR")
        .map(PathBuf::from)
        .or_else(|| env::var_os("VELO_TOOLS").map(|item| PathBuf::from(item).join("bitwuzla/lib")))
        .or_else(|| {
            env::var_os("HOME").map(|item| PathBuf::from(item).join("velo/tools/bitwuzla/lib"))
        })
        .expect("set BITWUZLA_LIB_DIR or VELO_TOOLS for --features smt-verify");
    assert!(
        lib_folder.join("libbitwuzla.a").exists(),
        "libbitwuzla.a not found in {} (set BITWUZLA_LIB_DIR)",
        lib_folder.display()
    );
    println!("cargo:rustc-link-search=native={}", lib_folder.display());
    for lib in [
        "bitwuzla",
        "bitwuzlals",
        "bitwuzlabv",
        "bitwuzlabb",
        "mpfr",
        "gmpxx",
        "gmp",
    ] {
        if lib_folder.join(format!("lib{lib}.a")).exists() {
            println!("cargo:rustc-link-lib=static:-bundle={lib}");
        }
    }
    if env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        println!("cargo:rustc-link-lib=dylib=c++");
    } else {
        println!("cargo:rustc-link-lib=dylib=stdc++");
    }
    println!("cargo:rustc-link-lib=dylib=m");
}
