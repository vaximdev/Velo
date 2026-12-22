//! Independent OFF invariance, inter-stage signature linkage, DXV validation,
//! and W6-MESH-F16-INTRINSIC-SRAM composition checks for `W4-MESH-FP16-IO`.

use std::env;
use std::fs;
use std::path::PathBuf;
use std::process;
use std::process::Command;
use velo_shader::{Container, FourCC, emit};

#[derive(Debug, Clone, PartialEq, Eq)]
struct SigRow {
    name: String,
    index: u32,
    sysval: u32,
    comp: u32,
    reg: u32,
    mask: u8,
}

fn parse_sig(dxil: &[u8], fourcc: FourCC) -> Vec<SigRow> {
    let parse_result = Container::parse(dxil).expect("valid container");
    assert_ne!(
        &dxil[4..20],
        &[0u8; 16],
        "container digest must be non-zero"
    );
    assert_eq!(
        &dxil[4..20],
        &emit::container_digest(dxil),
        "container digest must match"
    );
    let Some(piece) = parse_result.part(fourcc) else {
        return Vec::new();
    };
    let this_data = piece.data;
    let u32_at =
        |location: usize| u32::from_le_bytes(this_data[location..location + 4].try_into().unwrap());
    let total = u32_at(0) as usize;
    let base = u32_at(4) as usize;
    let mut table_rows = Vec::with_capacity(total);
    for this_index in 0..total {
        let location = base + 32 * this_index;
        let name_at = u32_at(location + 4) as usize;
        let finish = this_data[name_at..]
            .iter()
            .position(|&item| item == 0)
            .unwrap();
        let name = std::str::from_utf8(&this_data[name_at..name_at + finish])
            .unwrap()
            .to_owned();
        table_rows.push(SigRow {
            name,
            index: u32_at(location + 8),
            sysval: u32_at(location + 12),
            comp: u32_at(location + 16),
            reg: u32_at(location + 20),
            mask: this_data[location + 24],
        });
    }
    table_rows
}

fn parse_sfi0(dxil: &[u8]) -> u64 {
    let parse_result = Container::parse(dxil).expect("valid container");
    let this_data = parse_result.part(FourCC::SFI0).expect("SFI0").data;
    u64::from_le_bytes(this_data[0..8].try_into().unwrap())
}

fn validate_with_dxv(dxil: &[u8], label: &str) {
    let parse_result = Container::parse(dxil).expect(label);
    assert!(
        parse_result.part(FourCC::DXIL).is_some(),
        "{label}: missing DXIL"
    );
    let Some(tools) = env::var_os("VELO_TOOLS").map(PathBuf::from) else {
        return;
    };
    let dxv = tools.join("dxc/bin/dxv");
    if !dxv.is_file() {
        return;
    }
    let scratch = env::temp_dir().join(format!(
        "velo-fp16io-{}-{}.dxil",
        process::id(),
        &blake3::hash(dxil).to_hex()[..12]
    ));
    fs::write(&scratch, dxil).unwrap();
    let out = Command::new(dxv).arg(&scratch).output().unwrap();
    let _ = fs::remove_file(&scratch);
    assert!(
        out.status.success(),
        "{label}: dxv failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn mesh_fp16_io_default_off_linkage_and_w6_composition() {
    assert!(!emit::mesh_fp16_io_enabled());
    assert!(emit::mesh_f16_intrinsic_sram_enabled());

    let cases: &[(&str, &[u8])] = &[
        (
            "ms-fp16-pack2",
            include_bytes!("mesh-fp16-io/ms-fp16-pack2.bin"),
        ),
        (
            "vs-fp16-pack2",
            include_bytes!("mesh-fp16-io/vs-fp16-pack2.bin"),
        ),
        (
            "ps-fp16-pack2",
            include_bytes!("mesh-fp16-io/ps-fp16-pack2.bin"),
        ),
        (
            "ms-flat-mixed16",
            include_bytes!("mesh-fp16-io/ms-flat-mixed16.bin"),
        ),
        (
            "ps-flat-mixed16",
            include_bytes!("mesh-fp16-io/ps-flat-mixed16.bin"),
        ),
        (
            "ps-unread-fp16",
            include_bytes!("mesh-fp16-io/ps-unread-fp16.bin"),
        ),
    ];

    for &(name, guest) in cases {
        let definition = emit::translate(guest).unwrap();
        let enabled = emit::with_mesh_f16_intrinsic_sram(true, || emit::translate(guest).unwrap());
        assert_eq!(
            definition.dxil, enabled.dxil,
            "{name}: Epoch-2 default must equal W6-MESH-F16-INTRINSIC-SRAM=1"
        );

        let off_base =
            emit::with_mesh_f16_intrinsic_sram(false, || emit::translate(guest).unwrap());
        let off_explicit = emit::with_mesh_f16_intrinsic_sram(false, || {
            emit::with_mesh_fp16_io(false, || emit::translate(guest).unwrap())
        });
        assert_eq!(
            off_base.dxil, off_explicit.dxil,
            "{name}: W6=0 default vs W4=0"
        );

        let solo = emit::with_mesh_f16_intrinsic_sram(false, || {
            emit::with_mesh_fp16_io(true, || emit::translate(guest).unwrap())
        });
        validate_with_dxv(&solo.dxil, &format!("{name}+solo"));

        let w6 = emit::with_mesh_f16_intrinsic_sram(true, || emit::translate(guest).unwrap());
        let composed = emit::with_mesh_f16_intrinsic_sram(true, || {
            emit::with_mesh_fp16_io(true, || emit::translate(guest).unwrap())
        });
        assert_eq!(
            w6.dxil, composed.dxil,
            "{name}: W4-MESH-FP16-IO composed with W6-MESH-F16-INTRINSIC-SRAM must be consistent"
        );
        validate_with_dxv(&composed.dxil, &format!("{name}+w6"));
    }

    let millis = emit::with_mesh_fp16_io(true, || {
        emit::translate(include_bytes!("mesh-fp16-io/ms-fp16-pack2.bin")).unwrap()
    });
    let vs = emit::with_mesh_fp16_io(true, || {
        emit::translate(include_bytes!("mesh-fp16-io/vs-fp16-pack2.bin")).unwrap()
    });
    let ps = emit::with_mesh_fp16_io(true, || {
        emit::translate(include_bytes!("mesh-fp16-io/ps-fp16-pack2.bin")).unwrap()
    });
    let ps_unread = emit::with_mesh_fp16_io(true, || {
        emit::translate(include_bytes!("mesh-fp16-io/ps-unread-fp16.bin")).unwrap()
    });
    let gs_on = emit::with_mesh_fp16_io(true, || {
        emit::rect_list_gs(&vs.dxil, Some(&ps.dxil)).unwrap()
    });
    validate_with_dxv(&gs_on, "rect_list_gs+fp16_io");

    let millis_osg1 = parse_sig(&millis.dxil, FourCC::OSG1);
    let vs_osg1 = parse_sig(&vs.dxil, FourCC::OSG1);
    let gs_isg1 = parse_sig(&gs_on, FourCC::ISG1);
    let gs_osg1 = parse_sig(&gs_on, FourCC::OSG1);
    let ps_isg1 = parse_sig(&ps.dxil, FourCC::ISG1);
    let ps_unread_isg1 = parse_sig(&ps_unread.dxil, FourCC::ISG1);

    assert_eq!(millis_osg1, ps_isg1);
    assert_eq!(vs_osg1, ps_isg1);
    assert_eq!(gs_isg1, vs_osg1);
    assert_eq!(gs_osg1, ps_isg1);
    assert_eq!(millis_osg1, ps_unread_isg1);
    assert_eq!(
        [
            millis_osg1[0].comp,
            millis_osg1[1].comp,
            millis_osg1[2].comp,
            millis_osg1[3].comp
        ],
        [3, 6, 6, 3]
    );

    assert!(
        parse_sig(&vs.dxil, FourCC::ISG1)
            .iter()
            .all(|signature| signature.comp == 3)
    );
    assert!(
        parse_sig(&ps.dxil, FourCC::OSG1)
            .iter()
            .all(|signature| signature.comp == 3)
    );

    let millis_mix = emit::with_mesh_fp16_io(true, || {
        emit::translate(include_bytes!("mesh-fp16-io/ms-flat-mixed16.bin")).unwrap()
    });
    let ps_mix = emit::with_mesh_fp16_io(true, || {
        emit::translate(include_bytes!("mesh-fp16-io/ps-flat-mixed16.bin")).unwrap()
    });
    let mix_osg1 = parse_sig(&millis_mix.dxil, FourCC::OSG1);
    assert_eq!(mix_osg1, parse_sig(&ps_mix.dxil, FourCC::ISG1));
    assert_eq!(
        mix_osg1
            .iter()
            .map(|this_mix_osg1| this_mix_osg1.comp)
            .collect::<Vec<_>>(),
        vec![3, 4, 5, 6]
    );

    assert_ne!(parse_sfi0(&millis.dxil) & 0x4_0000, 0);
    assert_ne!(parse_sfi0(&vs.dxil) & 0x4_0000, 0);
    assert_ne!(parse_sfi0(&ps.dxil) & 0x4_0000, 0);
    assert_eq!(parse_sfi0(&ps_unread.dxil) & 0x4_0000, 0);

    let qm_millis = emit::with_mesh_fp16_io(true, || emit::quad_mask_ps(&millis.dxil).unwrap());
    let qm_vs = emit::with_mesh_fp16_io(true, || emit::quad_mask_ps(&vs.dxil).unwrap());
    validate_with_dxv(&qm_millis.dxil, "qm_ms+fp16_io");
    validate_with_dxv(&qm_vs.dxil, "qm_vs+fp16_io");
    assert_eq!(parse_sig(&qm_millis.dxil, FourCC::ISG1)[0].comp, 3);
    assert_eq!(parse_sig(&qm_vs.dxil, FourCC::ISG1)[0].comp, 3);

    if let Some(root) = env::var_os("VELO_ORACLE_DIR").map(PathBuf::from) {
        if let Ok(entries) = fs::read_dir(root.join("mesh-shaders")) {
            for record in entries.flatten() {
                let file_path = record.path();
                if file_path.extension().and_then(|value| value.to_str()) != Some("dxbc") {
                    continue;
                }
                let guest = fs::read(&file_path).unwrap();
                let solo = emit::with_mesh_fp16_io(true, || emit::translate(&guest).unwrap());
                validate_with_dxv(&solo.dxil, &format!("{}+fp16io", file_path.display()));
                let composed = emit::with_mesh_f16_intrinsic_sram(true, || {
                    emit::with_mesh_fp16_io(true, || emit::translate(&guest).unwrap())
                });
                validate_with_dxv(
                    &composed.dxil,
                    &format!("{}+w6+fp16io", file_path.display()),
                );
            }
        }
    }
}
