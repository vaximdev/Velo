use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::env;
use std::fs;
use std::io::ErrorKind;
use std::path::PathBuf;
use std::process;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use velo_shader::emit::*;

static LISTINGS: AtomicU64 = AtomicU64::new(0);

fn corpus(number: u64) -> Option<Vec<u8>> {
    let folder = env::var_os("VELO_CORPUS_DXBC_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("./shader-corpus"));
    if !folder.is_dir() {
        assert!(
            env::var("VELO_RR_RAW_REQUIRE").as_deref() != Ok("1")
                && env::var_os("VELO_CORPUS_DXBC_DIR").is_none(),
            "missing title corpus at {}",
            folder.display()
        );
        eprintln!("Skipping {number:016x} without the title corpus");
        return None;
    }
    let raw_bytes = fs::read(folder.join(format!("{number:016x}.dxbc"))).unwrap();
    assert_eq!(
        &blake3::hash(&raw_bytes).as_bytes()[..8],
        &number.to_be_bytes()
    );
    Some(raw_bytes)
}

fn setup() {
    set_host_nvidia(true);
    set_host_nvidia_windows(true);
    set_host_max_wave(32);
    set_host_native_16bit(true);
}

fn abi(a: &HostShader, b: &HostShader) -> Result<(), &'static str> {
    macro_rules! fields {
        ($($field:ident),*) => { $( if a.$field != b.$field { return Err(stringify!($field)); } )* };
    }
    fields!(
        stage,
        user_data,
        samplers,
        static_samplers,
        global_sampler_regs,
        root_cbvs,
        root_srvs,
        root_uavs,
        flat_tables,
        promo_cbvs,
        static_views,
        root_indexed_views,
        half_views,
        slot_views
    );
    Ok(())
}

const MASKS: [u16; 5] = [0x444, 0x244, 0x144, 0x744, 0x440];
const RESOLVE: u64 = 0x4031_c6c0_5fa7_ec48;

fn matrix(number: u64) {
    setup();
    let Some(raw_bytes) = corpus(number) else {
        return;
    };
    with_static_view_promo(true, || {
        let stock = translate(&raw_bytes).unwrap();
        let lookup_key = rules_for(&raw_bytes);
        let off = translate_rr_stripped(&raw_bytes, RrRtBlend::Off).unwrap();
        assert_eq!(stock.dxil, off.dxil);
        assert_eq!(
            lookup_key,
            rules_for_rr_stripped(&raw_bytes, RrRtBlend::Off)
        );
        let mut variants = BTreeSet::new();
        let mut keys = BTreeSet::new();
        for keep in MASKS {
            let rr_raw = RrRaw { keep };
            let option = translate_rr_raw(&raw_bytes, rr_raw).unwrap();
            let digest = rules_for_rr_raw(&raw_bytes, rr_raw);
            assert_eq!(abi(&stock, &option), Ok(()), "{number:016x} {keep:03x}");
            assert_eq!(stock.store_provenance, option.store_provenance);
            if number == RR_RAW[3] && matches!(keep, 0x244 | 0x144 | 0x744) {
                assert_eq!(option.constant_reads, [(0, 1032, 0x30c, 7)]);
            } else {
                assert_eq!(stock.constant_reads, option.constant_reads);
            }
            assert_ne!(digest, lookup_key);
            assert_ne!(option.dxil, stock.dxil);
            keys.insert(digest);
            variants.insert(*blake3::hash(&option.dxil).as_bytes());
        }
        let total = if number == RR_RAW[3] { MASKS.len() } else { 1 };
        assert_eq!(variants.len(), total);
        assert_eq!(keys.len(), total);
        assert_eq!(rules_for(&raw_bytes), lookup_key);
        assert_eq!(translate(&raw_bytes).unwrap().dxil, stock.dxil);
    });
}

#[test]
fn rr_raw_opaque() {
    matrix(RR_RAW[0]);
}
#[test]
fn rr_raw_water() {
    matrix(RR_RAW[1]);
}
#[test]
fn rr_raw_water_ssr() {
    matrix(RR_RAW[2]);
}
#[test]
fn rr_raw_cull() {
    matrix(RR_RAW[3]);
}
#[test]
fn rr_raw_material_masks() {
    matrix(RR_RAW[4]);
}

#[test]
fn rr_raw_water_table_feeds_only_the_ray_pair() {
    use velo_shader::ir::{self, Reg};
    for (h, picture, factor, convert, bit_mask, extra, pair) in [
        (RR_RAW[1], 0x2c8, 0x404, 0x414, 0x470, 0x484, [0x6e8, 0x6ec]),
        (RR_RAW[2], 0x3a4, 0x3e8, 0x400, 0x40c, 0x510, [0x818, 0x81c]),
    ] {
        let Some(raw_bytes) = corpus(h) else { return };
        let parse_result = velo_shader::Container::parse(&raw_bytes).unwrap();
        let native = velo_shader::native_programs(
            parse_result.part(velo_shader::FourCC::DXIL).unwrap().data,
        )
        .unwrap();
        let p = &native[0];
        let ir = ir::build(&p.patched_code(), p.wave64, p.vgprs).unwrap();
        let instructions = || ir.blocks.iter().flat_map(|block| &block.insts);
        let location = |pc| {
            instructions()
                .find(|item| item.machine.offset == pc)
                .unwrap()
        };
        let input = |pc| {
            let value = location(pc)
                .reads
                .iter()
                .find(|(r, _)| matches!(r, Reg::V(_)))
                .unwrap();
            instructions()
                .find(|item| item.writes.contains(value))
                .unwrap()
                .machine
                .offset
        };
        assert_eq!(location(picture).name(), "image_sample_lz");
        assert_eq!(location(bit_mask).name(), "v_and_b32");
        assert_eq!(location(extra).name(), "v_cvt_f32_ubyte0");
        assert_eq!(
            [extra, bit_mask, convert, factor].map(input),
            [bit_mask, convert, factor, picture]
        );
        let table: Vec<_> = instructions()
            .filter(|i| matches!(i.name(), "v_cvt_f32_ubyte0" | "v_cvt_f32_ubyte1"))
            .map(|item| item.machine.offset)
            .filter(|&pc| location(input(pc)).name() == "buffer_load_format_x")
            .collect();
        assert_eq!(table, pair);
    }
}

#[test]
fn rr_raw_resolve_stays_stock_and_new_word_fails_abi() {
    setup();
    let Some(raw_bytes) = corpus(RESOLVE) else {
        return;
    };
    let stock = translate(&raw_bytes).unwrap();
    let mut option = translate_rr_raw(&raw_bytes, RrRaw::default()).unwrap();
    assert_eq!(option.dxil, stock.dxil);
    assert_eq!(
        rules_for_rr_raw(&raw_bytes, RrRaw::default()),
        rules_for(&raw_bytes)
    );
    assert_eq!(abi(&stock, &option), Ok(()));
    let mut data_word = *option.user_data.last().unwrap();
    data_word.index += 1;
    data_word.sparse += 1;
    data_word.root = velo_shader::native::RootType::Other(0x10d);
    option.user_data.push(data_word);
    assert_eq!(abi(&stock, &option), Err("user_data"));
}

fn disassemble(host_shader: &HostShader, number: u64) -> Option<String> {
    let dxc = env::var_os("DXC").unwrap_or_else(|| "dxc".into());
    let unique = LISTINGS.fetch_add(1, Ordering::Relaxed);
    let file = env::temp_dir().join(format!("raw-{}-{number:016x}-{unique}.dxil", process::id()));
    fs::write(&file, &host_shader.dxil).unwrap();
    let result = Command::new(dxc).arg("-dumpbin").arg(&file).output();
    fs::remove_file(file).unwrap();
    let result = match result {
        Err(error) if error.kind() == ErrorKind::NotFound => {
            assert!(
                env::var("VELO_RR_RAW_REQUIRE").as_deref() != Ok("1")
                    && env::var_os("DXC").is_none(),
                "missing DXC for {number:016x}"
            );
            eprintln!("Skipping emitted DXIL inspection without DXC");
            return None;
        }
        another => another.unwrap(),
    };
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    Some(String::from_utf8(result.stdout).unwrap())
}

fn pcg_azimuth(definitions: &Definitions<'_>, contents: &str) -> bool {
    let pair = |name: &str, operation: &str| {
        definitions
            .get(name)?
            .strip_prefix(operation)?
            .split_once(", ")
    };
    let unmix = |data_word: &str| {
        let (running_sum, shifted) = pair(data_word, "xor i32 ")?;
        (pair(shifted, "lshr i32 ")? == (running_sum, "16")).then_some(running_sum)
    };
    let check = |operation: &str| {
        let (_, angle) = operation.split_once("@dx.op.unary.f32(i32 29, float ")?;
        let mut name = angle.split(')').next()?;
        for _ in 0..3 {
            let Some((left, right)) = pair(name, "fmul fast float ") else {
                break;
            };
            name = if left.starts_with('%') { left } else { right };
        }
        let scaled = definitions
            .get(name)?
            .strip_prefix("fadd fast float 5.000000e-01, ")?;
        let converted = definitions
            .get(scaled)?
            .split_once("(i32 46, float ")?
            .1
            .split_once(", float 0x3EF0000000000000, float -5.000000e-01)")?
            .0;
        let bit_pattern = definitions
            .get(converted)?
            .strip_prefix("uitofp i32 ")?
            .strip_suffix(" to float")?;
        let (v1, "8") = pair(bit_pattern, "lshr i32 ")? else {
            return None;
        };
        let (y, zx) = pair(v1, "add i32 ")?;
        let (z2, v0) = pair(zx, "mul i32 ")?;
        let (x, yz) = pair(v0, "add i32 ")?;
        let (first_z, xy) = pair(unmix(z2)?, "add i32 ")?;
        Some(
            first_z == contents
                && pair(yz, "mul i32 ")? == (y, z2)
                && pair(xy, "mul i32 ")? == (unmix(x)?, unmix(y)?),
        )
    };
    definitions
        .values()
        .any(|definition| check(definition) == Some(true))
}

fn adaptive_tag(contents: &str) -> bool {
    let definitions: Definitions<'_> = contents
        .lines()
        .filter_map(|text_line| text_line.trim().split_once(" = "))
        .collect();
    let pair = |name: &str, operation: &str| {
        definitions
            .get(name)?
            .strip_prefix(operation)?
            .split_once(", ")
    };
    let check = |store: &str| {
        let value = store.split(", float ").nth(1)?;
        let data_word = definitions
            .get(value)?
            .strip_prefix("bitcast i32 ")?
            .strip_suffix(" to float")?;
        let (active, remainder) = definitions
            .get(data_word)?
            .strip_prefix("select i1 ")?
            .split_once(", i32 ")?;
        let (tagged, initial) = remainder.split_once(", i32 ")?;
        let (base, shifted) = pair(tagged, "or i32 ")?;
        Some(
            pair(base, "and i32 ")? == (initial, "-50331649")
                && pair(shifted, "shl i32 ")?.1 == "24"
                && pair(active, "icmp ugt i32 ")?.1 == "4",
        )
    };
    contents
        .lines()
        .filter(|text_line| text_line.contains("call void @dx.op.textureStore.f32("))
        .any(|text_line| check(text_line) == Some(true))
}

fn frame_seed(contents: &str) -> bool {
    let definitions: BTreeMap<_, _> = contents
        .lines()
        .filter_map(|text_line| text_line.trim().split_once(" = "))
        .collect();
    let location = |name: &str, operation: &str| definitions.get(name)?.strip_prefix(operation);
    let load = |value: &str| {
        let cast = location(value, "bitcast float ")?.strip_suffix(" to i32")?;
        let extract = location(cast, "extractvalue %dx.types.ResRet.f32 ")?.strip_suffix(", 0")?;
        let read = location(
            extract,
            "call %dx.types.ResRet.f32 @dx.op.rawBufferLoad.f32(",
        )?;
        let (raw_handle, remainder) = read.split_once(", i32 ")?;
        let address = remainder.split(',').next()?;
        let (base, byte) = location(address, "add i32 ")?.split_once(", ")?;
        Some((raw_handle, base, byte))
    };
    definitions.iter().any(|(&z, operation)| {
        let Some(product) = operation
            .strip_prefix("add i32 ")
            .and_then(|this_value| this_value.strip_suffix(", 1013904223"))
        else {
            return false;
        };
        let Some(random_seed) = definitions
            .get(product)
            .and_then(|definition| definition.strip_prefix("mul i32 "))
            .and_then(|this_value| this_value.strip_suffix(", 1664525"))
        else {
            return false;
        };
        let Some((render, shift)) =
            location(random_seed, "xor i32 ").and_then(|this_value| this_value.split_once(", "))
        else {
            return false;
        };
        let Some(frame) =
            location(shift, "shl i32 ").and_then(|this_value| this_value.strip_suffix(", 16"))
        else {
            return false;
        };
        matches!((load(render),load(frame)), (Some((a,x,"776")),Some((b,y,"384"))) if a==b && x==y)
            && pcg_azimuth(&definitions, z)
    })
}

#[test]
fn rr_raw_pcg_uses_both_frame_words() {
    setup();
    with_static_view_promo(true, || {
        for &item in &RR_RAW[..3] {
            let Some(raw_bytes) = corpus(item) else {
                return;
            };
            let output = translate_rr_raw(&raw_bytes, RrRaw::default()).unwrap();
            let Some(ll) = disassemble(&output, item) else {
                return;
            };
            assert!(frame_seed(&ll), "PCG seed or channel order for {item:016x}");
            assert!(!frame_seed(&ll.replace(", 776", ", 384")));
            assert!(!frame_seed(&ll.replace("shl i32", "lshr i32")));
            assert!(!frame_seed(&ll.replace("1013904223", "1013904224")));
            assert!(!frame_seed(&ll.replace("1664525", "1664526")));
        }
    });
}

#[test]
fn rr_raw_cull_immediates() {
    setup();
    let h = RR_RAW[3];
    let Some(raw_bytes) = corpus(h) else { return };
    for keep in MASKS.into_iter().chain([0x544, 0x644]) {
        let output = translate_rr_raw(&raw_bytes, RrRaw { keep }).unwrap();
        let Some(ll) = disassemble(&output, h) else {
            return;
        };
        assert_eq!(
            adaptive_tag(&ll),
            matches!(keep, 0x544 | 0x644 | 0x744),
            "adaptive tag for {keep:03x}"
        );
        if keep == 0x744 {
            assert!(!adaptive_tag(&ll.replace("-50331649", "-50331648")));
            assert!(!adaptive_tag(
                &ll.replace(", 24\n", ", 23\n").replace(", 24\r", ", 23\r")
            ));
        }
        for bit_mask in MASKS.into_iter().chain([0x544, 0x644]) {
            assert_eq!(
                ll.contains(&format!("lshr i32 {bit_mask}, %")),
                bit_mask == keep
            );
        }
    }
}

fn lds_shape(contents: &str) -> [usize; 4] {
    let lds = |this_text: &&&str| {
        this_text.contains("addrspace(3)") && !this_text.contains("getelementptr")
    };
    let lines: Vec<&str> = contents.lines().collect();
    [
        lines
            .iter()
            .filter(lds)
            .filter(|text_line| text_line.contains(" = load "))
            .count(),
        lines
            .iter()
            .filter(lds)
            .filter(|text_line| text_line.trim_start().starts_with("store "))
            .count(),
        lines
            .iter()
            .filter(lds)
            .filter(|text_line| text_line.contains("atomicrmw ") || text_line.contains("cmpxchg "))
            .count(),
        lines
            .iter()
            .filter(|text_line| text_line.contains("@dx.op.barrier(i32 80"))
            .count(),
    ]
}

#[test]
fn rr_raw_cull_keeps_the_stock_guarded_lds() {
    setup();
    let h = RR_RAW[3];
    let Some(raw_bytes) = corpus(h) else { return };
    let Some(stock) = disassemble(&translate(&raw_bytes).unwrap(), h) else {
        return;
    };
    let shape = lds_shape(&stock);
    assert!(shape[0] > 0 && shape[1] > 0 && shape[3] > 0, "{shape:?}");
    for keep in MASKS {
        let output = translate_rr_raw(&raw_bytes, RrRaw { keep }).unwrap();
        let Some(ll) = disassemble(&output, h) else {
            return;
        };
        assert_eq!(lds_shape(&ll), shape, "{keep:03x}");
    }
}

#[test]
fn rr_raw_lane_pairs_keeps_space4_and_removes_eight_dithers() {
    setup();
    if shader_opt() != 0 {
        let child = Command::new(env::current_exe().unwrap())
            .env("VELO_SHADER_OPT", "0")
            .args([
                "--exact",
                "rr_raw_lane_pairs_keeps_space4_and_removes_eight_dithers",
            ])
            .output()
            .unwrap();
        assert!(
            child.status.success(),
            "{}{}",
            String::from_utf8_lossy(&child.stdout),
            String::from_utf8_lossy(&child.stderr)
        );
        assert!(String::from_utf8_lossy(&child.stdout).contains("1 passed"));
        return;
    }
    let h = RR_RAW[4];
    let Some(raw_bytes) = corpus(h) else { return };
    with_static_view_promo(true, || {
        let stock = translate(&raw_bytes).unwrap();
        let raw_value = translate_rr_raw(&raw_bytes, RrRaw::default()).unwrap();
        assert!(raw_value.static_views.len() >= 12);
        let Some(earlier) = disassemble(&stock, h) else {
            return;
        };
        let later = disassemble(&raw_value, h).unwrap();
        let compares = |contents: &str| {
            contents
                .lines()
                .filter(|text_line| {
                    text_line.contains("fcmp oge float") && text_line.ends_with(", 1.000000e+00")
                })
                .count()
        };
        assert_eq!(compares(&later), compares(&earlier) + 8);
    });
}

type Definitions<'a> = BTreeMap<&'a str, &'a str>;

fn packed_paths<'a>(
    definitions: &Definitions<'a>,
    value: &'a str,
    file_path: &str,
    located: &mut BTreeSet<(String, &'a str)>,
    depth: u8,
) {
    if depth == 0 {
        return;
    }
    if matches!(value, "-1" | "0xFFFFFFFFE0000000") {
        located.insert((file_path.to_owned(), "-1"));
        return;
    }
    let Some(definition) = definitions.get(value) else {
        return;
    };
    if definition.starts_with("or i32 ") {
        located.insert((file_path.to_owned(), value));
    } else if let Some(x) = definition
        .strip_prefix("bitcast i32 ")
        .and_then(|this_value| this_value.strip_suffix(" to float"))
    {
        packed_paths(definitions, x, file_path, located, depth - 1);
    } else if let Some(arguments) = definition.strip_prefix("select i1 ") {
        let mut arguments = arguments.split(", ");
        let predicate = arguments.next().unwrap();
        for (arm, argument) in arguments.enumerate() {
            if let Some((_, x)) = argument.split_once(' ') {
                packed_paths(
                    definitions,
                    x,
                    &format!("{file_path}/{predicate}:{arm}"),
                    located,
                    depth - 1,
                );
            }
        }
    } else if definition.starts_with("phi i32 ") || definition.starts_with("phi float ") {
        for edge in definition.split("[ ").skip(1) {
            let (x, label) = edge.split_once(", ").unwrap();
            let label = label.split_whitespace().next().unwrap();
            packed_paths(
                definitions,
                x,
                &format!("{file_path}/{label}"),
                located,
                depth - 1,
            );
        }
    }
}

fn packed_stores(contents: &str) -> Vec<(usize, bool)> {
    let definitions: Definitions<'_> = contents
        .lines()
        .filter_map(|text_line| text_line.trim().split_once(" = "))
        .collect();
    contents
        .lines()
        .filter(|this_line| this_line.contains("call void @dx.op.textureStore."))
        .enumerate()
        .filter_map(|(index, text_line)| {
            let mut channels = text_line.split(", ").skip(5).take(4).map(|channel| {
                let mut paths = BTreeSet::new();
                let (_, value) = channel.split_once(' ').unwrap();
                packed_paths(&definitions, value, "", &mut paths, 12);
                paths
            });
            let mut common = channels.next().unwrap();
            for another in channels {
                common.retain(|this_common| another.contains(this_common));
            }
            common.first().map(|(_, v)| (index, *v == "-1"))
        })
        .collect()
}

#[test]
fn rr_raw_packed_words_reach_stores_bitwise() {
    setup();
    let sites: &[(u64, &[(usize, usize, bool)])] = &[
        (
            RR_RAW[0],
            &[(0, 0x1eb0, false), (1, 0x20d0, false), (5, 0x2424, true)],
        ),
        (RR_RAW[1], &[(0, 0xaa0, false), (1, 0xd70, true)]),
        (RR_RAW[2], &[(0, 0x15a4, false), (1, 0x187c, true)]),
        (RR_RAW[3], &[(0, 0xba8, false)]),
        (RR_RAW[4], &[(5, 0x2e9c, false), (8, 0x3fe8, false)]),
        (RESOLVE, &[(0, 0x1fec, false), (1, 0x205c, false)]),
        (0x6338_1c32_50b2_87fa, &[]),
    ];
    with_static_view_promo(true, || {
        for &(item, expected) in sites {
            let Some(raw_bytes) = corpus(item) else {
                return;
            };
            let parse_result = velo_shader::Container::parse(&raw_bytes).unwrap();
            let native = velo_shader::native_programs(
                parse_result.part(velo_shader::FourCC::DXIL).unwrap().data,
            )
            .unwrap();
            let stores: Vec<_> = velo_shader::gfx10::decode(&native[0].patched_code())
                .unwrap()
                .into_iter()
                .filter(|this_item| this_item.text(true).starts_with("image_store "))
                .map(|this_item| this_item.offset)
                .collect();
            for &(ordinal, displacement, _) in expected {
                assert_eq!(stores[ordinal], displacement, "{item:016x}");
            }
            let output = translate_rr_raw(&raw_bytes, RrRaw::default()).unwrap();
            let Some(ll) = disassemble(&output, item) else {
                return;
            };
            let actual = packed_stores(&ll);
            let required = expected
                .iter()
                .map(|&(this_item, _, ones)| (this_item, ones))
                .collect::<Vec<_>>();
            assert_eq!(actual, required, "{item:016x} {expected:x?}");
            if !required.is_empty() {
                let converted = ll.replace("bitcast i32 ", "uitofp i32 ");
                assert_ne!(packed_stores(&converted), required, "{item:016x}");
            }
        }
    });
}
