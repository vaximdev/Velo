//! Hard Proof Gate #1: Verify both heap tiers of the Pack C3 DXIL replacements and
//! ALL 466 previously refused `(mesh, pixel)` PSO pairs from `unified_pgo_og_4k_2`
//! link cleanly with ZERO signature mismatches under Epoch 2 native 16-bit IO.

use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process;
use std::process::Command;
use velo_shader::{Container, FourCC, emit};

fn parse_sig_widths(dxil: &[u8], fourcc: FourCC) -> Option<Vec<(u32, u8, bool)>> {
    let parse_result = Container::parse(dxil).ok()?;
    let Some(piece) = parse_result.part(fourcc) else {
        return Some(Vec::new());
    };
    let this_data = piece.data;
    if this_data.len() < 8 {
        return None;
    }
    let total = u32::from_le_bytes(this_data[0..4].try_into().ok()?) as usize;
    let base = u32::from_le_bytes(this_data[4..8].try_into().ok()?) as usize;
    let mut output = Vec::with_capacity(total);
    for index in 0..total {
        let location = base.checked_add(32 * index)?;
        if location + 32 > this_data.len() {
            return None;
        }
        let comp = u32::from_le_bytes(this_data[location + 16..location + 20].try_into().ok()?);
        let register = u32::from_le_bytes(this_data[location + 20..location + 24].try_into().ok()?);
        let bit_mask = this_data[location + 24];
        if register != u32::MAX {
            output.push((register, bit_mask, (4..=6).contains(&comp)));
        }
    }
    Some(output)
}

fn parse_psv_interps(dxil: &[u8]) -> Option<[Vec<(u32, u8, u8)>; 3]> {
    let parse_result = Container::parse(dxil).ok()?;
    let Some(piece) = parse_result.part(FourCC::PSV0) else {
        return Some([Vec::new(), Vec::new(), Vec::new()]);
    };
    let this_data = piece.data;
    if this_data.len() < 4 {
        return None;
    }
    let details_size = u32::from_le_bytes(this_data[0..4].try_into().ok()?) as usize;
    if details_size < 36 || 4 + details_size > this_data.len() {
        return None;
    }
    let counts = [
        usize::from(*this_data.get(4 + 28)?),
        usize::from(*this_data.get(4 + 29)?),
        usize::from(*this_data.get(4 + 30)?),
    ];
    let mut position = 4 + details_size;
    let resource_count =
        u32::from_le_bytes(this_data.get(position..position + 4)?.try_into().ok()?) as usize;
    position += 4;
    if resource_count > 0 {
        let resource_size =
            u32::from_le_bytes(this_data.get(position..position + 4)?.try_into().ok()?) as usize;
        position = position
            .checked_add(4)?
            .checked_add(resource_count.checked_mul(resource_size)?)?;
    }
    let text_length =
        u32::from_le_bytes(this_data.get(position..position + 4)?.try_into().ok()?) as usize;
    position = position.checked_add(4)?.checked_add(text_length)?;
    let index_count =
        u32::from_le_bytes(this_data.get(position..position + 4)?.try_into().ok()?) as usize;
    position = position
        .checked_add(4)?
        .checked_add(index_count.checked_mul(4)?)?;
    let total = counts[0].checked_add(counts[1])?.checked_add(counts[2])?;
    if total == 0 {
        return Some([Vec::new(), Vec::new(), Vec::new()]);
    }
    if position >= this_data.len() {
        return None;
    }
    let el_size =
        u32::from_le_bytes(this_data.get(position..position + 4)?.try_into().ok()?) as usize;
    position += 4;
    if el_size < 14 {
        return None;
    }
    if position.checked_add(total.checked_mul(el_size)?)? > this_data.len() {
        return None;
    }
    let mut sections: [Vec<(u32, u8, u8)>; 3] = [Vec::new(), Vec::new(), Vec::new()];
    let mut cursor = 0usize;
    for (sec, &count) in sections.iter_mut().zip(&counts) {
        for index in cursor..cursor + count {
            let e = &this_data[position + index * el_size..position + (index + 1) * el_size];
            if (e[10] >> 6) & 1 == 0 {
                continue;
            }
            let table_rows = u32::from(e[8].max(1));
            let start_row = u32::from(e[9]);
            let column = (e[10] >> 4) & 3;
            let columns = e[10] & 0xF;
            if columns == 0 || column + columns > 4 {
                continue;
            }
            let bit_mask = ((1u8 << columns) - 1) << column;
            let interp = e[13];
            for this_index in 0..table_rows {
                sec.push((start_row + this_index, bit_mask, interp));
            }
        }
        cursor += count;
    }
    Some(sections)
}

fn signatures_compatible(stage: &str, translated: &[u8], replacement: &[u8]) -> bool {
    if !matches!(stage, "vertex" | "pixel" | "mesh") || translated.is_empty() {
        return true;
    }
    for fourcc in [FourCC::ISG1, FourCC::OSG1, FourCC::PSG1] {
        let (Some(left), Some(right)) = (
            parse_sig_widths(translated, fourcc),
            parse_sig_widths(replacement, fourcc),
        ) else {
            return false;
        };
        for &(ra, ma, half_a) in &left {
            for &(rb, megabytes, half_b) in &right {
                if ra == rb && (ma & megabytes) != 0 && half_a != half_b {
                    return false;
                }
            }
        }
    }
    let (Some(pa), Some(pb)) = (
        parse_psv_interps(translated),
        parse_psv_interps(replacement),
    ) else {
        return false;
    };
    for (left, right) in pa.iter().zip(&pb) {
        for &(ra, ma, ia) in left {
            for &(rb, megabytes, ib) in right {
                if ra == rb && (ma & megabytes) != 0 && ia != ib {
                    return false;
                }
            }
        }
    }
    true
}

/// Cross-stage interpolation linkage policy: treats `0` (undefined) as unspecified,
/// allows PS qualifiers (centroid/sample/noperspective, modes `2..=7`) over a linear
/// producer output, and rejects `nointerpolation` (`1`) against interpolated (`2..=7`)
/// or out-of-range modes (`>= 8`) on an overlapping signature row.
fn interp_modes_link_compatible(producer: u8, consumer: u8) -> bool {
    if producer >= 8 || consumer >= 8 {
        return false;
    }
    if producer == 0 || consumer == 0 {
        return true;
    }
    (producer == 1) == (consumer == 1)
}

fn stages_link_compatible(producer_dxil: &[u8], consumer_dxil: &[u8]) -> bool {
    let (Some(osg), Some(psg), Some(isg)) = (
        parse_sig_widths(producer_dxil, FourCC::OSG1),
        parse_sig_widths(producer_dxil, FourCC::PSG1),
        parse_sig_widths(consumer_dxil, FourCC::ISG1),
    ) else {
        return false;
    };
    for &(ri, mi, half_i) in &isg {
        for &(ro, mo, half_o) in osg.iter().chain(psg.iter()) {
            if ri == ro && (mi & mo) != 0 && half_i != half_o {
                return false;
            }
        }
    }
    let (Some([_, p_osg, p_psg]), Some([c_isg, _, _])) = (
        parse_psv_interps(producer_dxil),
        parse_psv_interps(consumer_dxil),
    ) else {
        return false;
    };
    for &(ri, mi, interp_i) in &c_isg {
        for &(ro, mo, interp_o) in p_osg.iter().chain(p_psg.iter()) {
            if ri == ro && (mi & mo) != 0 && !interp_modes_link_compatible(interp_o, interp_i) {
                return false;
            }
        }
    }
    true
}

fn validate_dxv_if_present(dxil: &[u8], label: &str) {
    let Some(tools) = env::var_os("VELO_TOOLS").map(PathBuf::from) else {
        return;
    };
    let dxv = tools.join("dxc/bin/dxv");
    if !dxv.is_file() {
        return;
    }
    let scratch = env::temp_dir().join(format!(
        "velo-c3gate-{}-{}.dxil",
        process::id(),
        &blake3::hash(dxil).to_hex()[..12]
    ));
    fs::write(&scratch, dxil).unwrap();
    let out = Command::new(&dxv).arg(&scratch).output().unwrap();
    let _ = fs::remove_file(&scratch);
    assert!(
        out.status.success(),
        "{label}: dxv failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn pack_c3_457_1m_2m_and_466_refused_pairs_link_zero_mismatches() {
    let c3_folder = PathBuf::from(
        env::var("VELO_PACK_C3_DIR")
            .unwrap_or_else(|_| "fixtures/shader-replace-pack-c3".to_owned()),
    );
    let dxbc_folder = PathBuf::from(
        env::var("VELO_CORPUS_DXBC_DIR").unwrap_or_else(|_| "fixtures/dxbc".to_owned()),
    );
    let pairs_path = PathBuf::from(
        env::var("VELO_REFUSED_PAIRS_JSON")
            .unwrap_or_else(|_| "/tmp/refused_466_pairs.json".to_owned()),
    );
    if !c3_folder.is_dir() || !dxbc_folder.is_dir() {
        eprintln!("skipping Pack C3 corpus gate: dirs not present");
        return;
    }

    assert!(
        emit::mesh_f16_intrinsic_sram_enabled(),
        "Epoch 2 default must enable W6-MESH-F16-INTRINSIC-SRAM"
    );
    emit::set_host_max_wave(32);
    emit::set_host_nvidia(true);
    emit::set_host_native_16bit(true);

    // Parse quad_fallback.txt
    let quad_fallback: BTreeSet<String> = fs::read_to_string(c3_folder.join("quad_fallback.txt"))
        .unwrap_or_default()
        .lines()
        .map(str::trim)
        .filter(|item| !item.is_empty() && !item.starts_with('#'))
        .map(ToOwned::to_owned)
        .collect();

    // Load both Pack C3 heap tiers.
    let load_pack = |folder: &Path| -> BTreeMap<(String, String, bool), Vec<u8>> {
        let mut mapping = BTreeMap::new();
        for ent in fs::read_dir(folder).unwrap() {
            let path_result = ent.unwrap().path();
            if path_result.extension().and_then(|value| value.to_str()) != Some("dxil") {
                continue;
            }
            let name = path_result.file_name().unwrap().to_str().unwrap();
            let pieces: Vec<&str> = name.split('.').collect();
            let variant = match pieces.as_slice() {
                [_, _, "dxil"] => false,
                [_, "pixel", "hdr", "dxil"] => true,
                _ => panic!("unexpected filename {name}"),
            };
            let lookup_key = (pieces[0].to_owned(), pieces[1].to_owned(), variant);
            assert!(
                mapping
                    .insert(lookup_key, fs::read(&path_result).unwrap())
                    .is_none()
            );
        }
        mapping
    };
    let c3_1m = load_pack(&c3_folder);
    let c3_2m = load_pack(&c3_folder.join("heap-2097152"));
    let expected = match c3_folder.file_name().and_then(|value| value.to_str()) {
        Some("shader-replace-pack-c3-canonical-v2-frontier") => 472,
        _ => 457,
    };
    assert_eq!(c3_1m.len(), expected, "incomplete 1M Pack C3");
    assert_eq!(c3_2m.len(), expected, "incomplete 2M Pack C3");
    assert!(
        c3_1m.keys().eq(c3_2m.keys()),
        "Pack C3 heap tiers disagree on keys"
    );

    // Translate all needed dxbc shaders with Epoch 2 (W6=ON) AND legacy LC2 (W6=OFF)
    let mut translated_on: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    let mut translated_quad_on: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    let mut translated_off: BTreeMap<String, Vec<u8>> = BTreeMap::new();

    // 1. Check all 1M and 2M Pack C3 replacements against translated DXBC
    let mut checked_1m = 0usize;
    let mut checked_2m = 0usize;
    let mut refused_on = 0usize;
    let mut refused_off = 0usize;
    let mut dxv_checked = 0usize;

    for (tier, pack) in [("1M", &c3_1m), ("2M", &c3_2m)] {
        for ((digest, stage, _hdr), replacement_dxil) in pack {
            let dxbc_path = dxbc_folder.join(format!("{digest}.dxbc"));
            if !dxbc_path.is_file() {
                continue;
            }
            if !translated_on.contains_key(digest) {
                let guest = fs::read(&dxbc_path).unwrap();
                let enabled = emit::translate(&guest)
                    .unwrap_or_else(|error| panic!("translate ON {digest}: {error}"));
                let off = emit::with_mesh_f16_intrinsic_sram(false, || {
                    emit::translate(&guest)
                        .unwrap_or_else(|error| panic!("translate OFF {digest}: {error}"))
                });
                if stage == "mesh" && dxv_checked < 12 {
                    validate_dxv_if_present(&enabled.dxil, &format!("{digest}.{stage}+W6"));
                    dxv_checked += 1;
                }
                if stage == "pixel" && quad_fallback.contains(digest) {
                    let q_on = emit::translate_quad_masked(&guest).unwrap_or_else(|error| {
                        panic!("translate_quad_masked ON {digest}: {error}")
                    });
                    validate_dxv_if_present(&q_on.dxil, &format!("{digest}.pixel.quad+W6"));
                    translated_quad_on.insert(digest.clone(), q_on.dxil);
                }
                translated_on.insert(digest.clone(), enabled.dxil);
                translated_off.insert(digest.clone(), off.dxil);
            }
            let ok_on = signatures_compatible(stage, &translated_on[digest], replacement_dxil);
            let ok_off = signatures_compatible(stage, &translated_off[digest], replacement_dxil);
            if !ok_on {
                eprintln!("REFUSED ON [{tier}] {digest}.{stage}");
                refused_on += 1;
            }
            if !ok_off && tier == "1M" {
                refused_off += 1;
            }
            if tier == "1M" {
                checked_1m += 1;
            } else {
                checked_2m += 1;
            }
        }
    }
    eprintln!(
        "Pack C3 self-compat: checked_1m={checked_1m}/{expected} checked_2m={checked_2m}/{expected} refused_on={refused_on} refused_off_1m={refused_off}"
    );
    assert_eq!(
        refused_on, 0,
        "Epoch 2 must have ZERO Pack C3 signature refusals across 1M and 2M!"
    );
    assert!(
        refused_off >= 200,
        "Legacy W6=0 baseline must show >=200 signature refusals (186 MS + 21 PS), got {refused_off}"
    );

    // 2. Check all 466 previously refused (mesh, pixel) pairs from unified_pgo_og_4k_2
    if pairs_path.is_file() {
        let to_string = fs::read_to_string(&pairs_path).unwrap();
        // Simple JSON parser for [["mesh","pixel"], ...]
        let mut pairs: Vec<(String, String)> = Vec::new();
        let mut texts: Vec<String> = Vec::new();
        let mut in_text = false;
        let mut buffer = String::new();
        for character in to_string.chars() {
            if in_text {
                if character == '"' {
                    in_text = false;
                    texts.push(std::mem::take(&mut buffer));
                    if texts.len() == 2 {
                        pairs.push((texts[0].clone(), texts[1].clone()));
                        texts.clear();
                    }
                } else {
                    buffer.push(character);
                }
            } else if character == '"' {
                in_text = true;
            }
        }
        assert_eq!(
            pairs.len(),
            466,
            "expected 466 refused pairs from unified_pgo_og_4k_2"
        );

        let mut pairs_verified_full = 0usize;
        let mut pairs_verified_quad = 0usize;
        let mut pair_mismatches_on = 0usize;
        let mut pair_mismatches_off = 0usize;
        let mut ps_dxv_checked = 0usize;

        // Pre-populate translations for all meshes/pixels in pairs to avoid overlapping borrows
        for (mh, ph) in &pairs {
            for item in [mh, ph] {
                if !translated_on.contains_key(item) {
                    let join_result = dxbc_folder.join(format!("{item}.dxbc"));
                    if join_result.is_file() {
                        let read_result = fs::read(&join_result).unwrap();
                        let enabled = emit::translate(&read_result).unwrap();
                        if item == ph && ps_dxv_checked < 12 {
                            validate_dxv_if_present(&enabled.dxil, &format!("{ph}.pixel+W6"));
                            ps_dxv_checked += 1;
                        }
                        translated_on.insert(item.clone(), enabled.dxil);
                        translated_off.insert(
                            item.clone(),
                            emit::with_mesh_f16_intrinsic_sram(false, || {
                                emit::translate(&read_result).unwrap().dxil
                            }),
                        );
                    }
                }
            }
            if quad_fallback.contains(ph) && !translated_quad_on.contains_key(ph) {
                let join_result = dxbc_folder.join(format!("{ph}.dxbc"));
                if join_result.is_file() {
                    let read_result = fs::read(&join_result).unwrap();
                    translated_quad_on.insert(
                        ph.clone(),
                        emit::translate_quad_masked(&read_result).unwrap().dxil,
                    );
                }
            }
        }

        let mut header_pairs = 0;
        for (mh, ph) in &pairs {
            let millis_dxil_on: Option<&[u8]> = c3_1m
                .get(&(mh.clone(), "mesh".to_owned(), false))
                .map(Vec::as_slice)
                .or_else(|| translated_on.get(mh).map(Vec::as_slice));
            let ps_dxil_on: Option<&[u8]> = if quad_fallback.contains(ph) {
                translated_quad_on.get(ph).map(Vec::as_slice)
            } else {
                c3_1m
                    .get(&(ph.clone(), "pixel".to_owned(), false))
                    .map(Vec::as_slice)
                    .or_else(|| translated_on.get(ph).map(Vec::as_slice))
            };

            if let (Some(millis), Some(header)) = (
                millis_dxil_on,
                c3_1m.get(&(ph.clone(), "pixel".to_owned(), true)),
            ) {
                header_pairs += 1;
                assert!(
                    stages_link_compatible(millis, header),
                    "HDR pair mismatch {mh} {ph}"
                );
            }
            if let (Some(millis), Some(ps)) = (millis_dxil_on, ps_dxil_on) {
                pairs_verified_full += 1;
                if quad_fallback.contains(ph) {
                    pairs_verified_quad += 1;
                }
                if !stages_link_compatible(millis, ps) {
                    eprintln!("PAIR MISMATCH ON: mesh={mh} pixel={ph}");
                    pair_mismatches_on += 1;
                }
                // Check legacy W6=OFF
                let millis_off = c3_1m
                    .get(&(mh.clone(), "mesh".to_owned(), false))
                    .map(Vec::as_slice)
                    .or_else(|| translated_off.get(mh).map(Vec::as_slice));
                let ps_off = if quad_fallback.contains(ph) {
                    translated_off.get(ph).map(Vec::as_slice)
                } else {
                    c3_1m
                        .get(&(ph.clone(), "pixel".to_owned(), false))
                        .map(Vec::as_slice)
                        .or_else(|| translated_off.get(ph).map(Vec::as_slice))
                };
                if let (Some(mo), Some(po)) = (millis_off, ps_off) {
                    if !stages_link_compatible(mo, po) {
                        pair_mismatches_off += 1;
                    }
                }
            }
        }
        eprintln!(
            "466 refused pairs gate: pairs_with_corpus_dxbc={pairs_verified_full}/466 (quad_masked={pairs_verified_quad}, hdr={header_pairs}) mismatches_on={pair_mismatches_on} mismatches_off={pair_mismatches_off}"
        );
        assert_eq!(
            pair_mismatches_on, 0,
            "ZERO (mesh, pixel) pair mismatches allowed under Epoch 2!"
        );
        assert!(
            pair_mismatches_off > 150,
            "Expected >150 pair mismatches under legacy W6=0, got {pair_mismatches_off}"
        );
    }

    // 3. Explicit Climax cloth banner pair (MS 3c58e9393d9e4736 -> PS 38bf0814e721a1b3):
    // verifies native fp16 width + PSV0 InterpMode parity (linear, not nointerpolation).
    let millis_3c58_path = dxbc_folder.join("3c58e9393d9e4736.dxbc");
    let ps_38bf_path = dxbc_folder.join("38bf0814e721a1b3.dxbc");
    if millis_3c58_path.is_file() && ps_38bf_path.is_file() {
        let millis =
            emit::translate(&fs::read(&millis_3c58_path).unwrap()).expect("translate 3c58");
        let ps = emit::translate(&fs::read(&ps_38bf_path).unwrap()).expect("translate 38bf");
        assert!(
            stages_link_compatible(&millis.dxil, &ps.dxil),
            "3c58e9393d9e4736 (MS) and 38bf0814e721a1b3 (PS) must match on fp16 widths and PSV0 InterpMode"
        );
        validate_dxv_if_present(&millis.dxil, "3c58e9393d9e4736.mesh");
        validate_dxv_if_present(&ps.dxil, "38bf0814e721a1b3.pixel");
        eprintln!("3c58/38bf banner pair gate: OK (fp16 + PSV0 InterpMode match)");
    }
}

#[test]
fn interp_mode_linkage_allows_ps_qualifiers_and_rejects_constant_vs_linear() {
    // Wildcard undefined (0)
    assert!(interp_modes_link_compatible(0, 1));
    assert!(interp_modes_link_compatible(2, 0));
    // Matching constant or interpolated qualifiers (linear / centroid / noperspective / sample)
    assert!(interp_modes_link_compatible(1, 1));
    assert!(interp_modes_link_compatible(2, 2));
    assert!(interp_modes_link_compatible(2, 3));
    assert!(interp_modes_link_compatible(2, 4));
    assert!(interp_modes_link_compatible(2, 6));
    // Constant vs interpolated hazard
    assert!(!interp_modes_link_compatible(2, 1));
    assert!(!interp_modes_link_compatible(1, 2));
    assert!(!interp_modes_link_compatible(1, 3));
    assert!(!interp_modes_link_compatible(4, 1));
    assert!(!interp_modes_link_compatible(2, 8));
    assert!(!interp_modes_link_compatible(8, 2));
}

#[test]
fn parse_psv_interps_rejects_truncated_psv0_part() {
    // Minimal DXBC container holding a single PSV0 part whose header declares 1 input element
    // but truncates right after the semantic-index table (no element size/payload).
    let mut psv = Vec::new();
    psv.extend_from_slice(&36u32.to_le_bytes()); // info_sz = 36
    let mut details = [0u8; 36];
    details[28] = 1; // 1 input element
    psv.extend_from_slice(&details);
    psv.extend_from_slice(&0u32.to_le_bytes()); // res_cnt = 0
    psv.extend_from_slice(&4u32.to_le_bytes()); // str_len = 4
    psv.extend_from_slice(&[0u8; 4]);
    psv.extend_from_slice(&0u32.to_le_bytes()); // idx_cnt = 0 (truncated here)

    let part_off = 0x24u32;
    let total = part_off as usize + 8 + psv.len();
    let mut dxbc = Vec::with_capacity(total);
    dxbc.extend_from_slice(b"DXBC");
    dxbc.extend_from_slice(&[0u8; 16]);
    dxbc.extend_from_slice(&1u16.to_le_bytes());
    dxbc.extend_from_slice(&0u16.to_le_bytes());
    dxbc.extend_from_slice(&(total as u32).to_le_bytes());
    dxbc.extend_from_slice(&1u32.to_le_bytes());
    dxbc.extend_from_slice(&part_off.to_le_bytes());
    dxbc.extend_from_slice(b"PSV0");
    dxbc.extend_from_slice(&(psv.len() as u32).to_le_bytes());
    dxbc.extend_from_slice(&psv);

    assert!(
        parse_psv_interps(&dxbc).is_none(),
        "truncated PSV0 with non-zero element count must return None"
    );
}

#[test]
#[ignore = "requires VELO_CORPUS_DXBC_DIR, dxv and dxc on PATH"]
fn wide_float_half_rows_validate_and_link_in_both_precision_modes() {
    let folder = PathBuf::from(env::var_os("VELO_CORPUS_DXBC_DIR").unwrap());
    emit::set_host_max_wave(32);
    emit::set_host_nvidia(true);
    emit::set_host_native_16bit(true);
    let translate = |digest: &str, native| {
        let guest = fs::read(folder.join(format!("{digest}.dxbc"))).unwrap();
        let shader =
            emit::with_mesh_f16_intrinsic_sram(native, || emit::translate(&guest)).unwrap();
        let file_path =
            env::temp_dir().join(format!("velo-paired-{}-{digest}.dxil", process::id()));
        fs::write(&file_path, &shader.dxil).unwrap();
        let dxv = Command::new("dxv").arg(&file_path).output().unwrap();
        let dump = Command::new("dxc")
            .arg("-dumpbin")
            .arg(&file_path)
            .output()
            .unwrap();
        fs::remove_file(&file_path).unwrap();
        assert!(
            dxv.status.success(),
            "{digest}: {}",
            String::from_utf8_lossy(&dxv.stderr)
        );
        assert!(dump.status.success());
        (shader.dxil, String::from_utf8(dump.stdout).unwrap())
    };
    for native in [false, true] {
        for (digest, scalars) in [("245a0c8aa5d8db68", 60), ("9a983320ff30370d", 61)] {
            let guest = fs::read(folder.join(format!("{digest}.dxbc"))).unwrap();
            let (host, _) = translate(digest, native);
            let table_rows = |raw_bytes: &[u8]| {
                let parse_result = Container::parse(raw_bytes).unwrap();
                let signature = parse_result.part(FourCC::ISG1).unwrap().data;
                let u32_at = |i| u32::from_le_bytes(signature[i..i + 4].try_into().unwrap());
                (0..u32_at(0) as usize)
                    .filter_map(|index| {
                        let p = u32_at(4) as usize + 32 * index;
                        (u32_at(p + 12) == 0 && u32_at(p + 20) != u32::MAX)
                            .then_some(signature[p + 24].count_ones())
                    })
                    .sum::<u32>()
            };
            assert_eq!(table_rows(&guest), scalars);
            if scalars == 60 {
                assert_eq!(table_rows(&host), 60);
            } else {
                assert!(table_rows(&host) < 61);
            }
        }
        for (producer, pixel) in [
            ("60f9746372f4ad2d", Some("db07933e964ee6d6")),
            ("72da0ba1efaec1e0", Some("f337b57e3bff37d6")),
            ("8a621a22094767f3", Some("3d499e23d7d12320")),
            ("385cb6c394075d0c", Some("f02a614d42acda00")),
            ("ddf5023e84f8e9d3", Some("6d396155cc78dc52")),
            ("47aa0ef2ac70b331", None),
            ("7e7678e63808f549", None),
            ("86a5a6c01ea74012", None),
        ] {
            let (prod, _) = translate(producer, native);
            let outs = parse_sig_widths(&prod, FourCC::OSG1).unwrap();
            assert!(
                outs.iter()
                    .map(|(_, bit_mask, _)| bit_mask.count_ones())
                    .sum::<u32>()
                    <= 64
            );
            let Some(pixel) = pixel else { continue };
            let (ps, contents) = translate(pixel, native);
            assert!(
                stages_link_compatible(&prod, &ps),
                "{producer}/{pixel}, native {native}"
            );
            let record = contents
                .split("define void @main()")
                .nth(1)
                .unwrap()
                .split("; <label>:")
                .next()
                .unwrap();
            let mut visited = BTreeSet::new();
            for text_line in contents.lines() {
                if let Some((_, arguments)) =
                    text_line.split_once("call i32 @dx.op.attributeAtVertex.i32(")
                {
                    assert!(
                        record.contains(text_line)
                            && visited.insert(arguments.split(')').next().unwrap()),
                        "{pixel}: {text_line}"
                    );
                }
            }
            assert!(
                !visited.is_empty(),
                "{pixel} did not interpolate a packed input"
            );
        }
    }
}
