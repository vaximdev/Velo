use std::env;
use std::path::PathBuf;

use super::bitcode::cbuffer_rows::CbufferRow;
use super::shader::{
    FINISHED_CBUFFER_ROWS, FLAT_TABLE_SPACE, PROMO_CBV_SPACE, ROOT_CBV_SPACE, USER_DATA_SPACE,
};
use super::{HostShader, USER_ZERO, lower};
use crate::native::{HwStage, RootType};

const ROOT_BOUND_SPACES: [u32; 4] = [
    USER_DATA_SPACE,
    ROOT_CBV_SPACE,
    PROMO_CBV_SPACE,
    FLAT_TABLE_SPACE,
];

const FIRST_STAGE: &[u8] = include_bytes!("../../tests/mesh-fp16-io/vs-fp16-pack2.bin");

fn finished_rows<R>(callback: impl FnOnce() -> R) -> (R, Vec<CbufferRow>) {
    FINISHED_CBUFFER_ROWS.set(Some(Vec::new()));
    let created = callback();
    let table_rows = FINISHED_CBUFFER_ROWS.take().unwrap_or_default().concat();
    (created, table_rows)
}

fn user_zero_row(shader: &HostShader) -> Option<u32> {
    shader
        .user_data
        .iter()
        .find(|this_user_data| this_user_data.root == RootType::Other(USER_ZERO))
        .map(|this_user_data| this_user_data.index / 4)
}

fn unguarded_literal_rows(
    stage: HwStage,
    zero_row: Option<u32>,
    table_rows: &[CbufferRow],
) -> Vec<CbufferRow> {
    if stage == HwStage::Cs {
        return Vec::new();
    }
    table_rows
        .iter()
        .copied()
        .filter(|table_row| table_row.literal.is_some())
        .filter(|table_row| match table_row.space {
            Some(USER_DATA_SPACE) => !(table_row.feeds_a_row && table_row.literal == zero_row),
            Some(space) => ROOT_BOUND_SPACES.contains(&space),
            None => false,
        })
        .collect()
}

#[test]
fn every_graphics_stage_flags_a_literal_root_bound_row_and_compute_does_not() {
    let flat = CbufferRow {
        space: Some(FLAT_TABLE_SPACE),
        literal: Some(9),
        feeds_a_row: false,
    };
    let promo = CbufferRow {
        space: Some(PROMO_CBV_SPACE),
        literal: Some(4),
        feeds_a_row: false,
    };
    let stray_user = CbufferRow {
        space: Some(USER_DATA_SPACE),
        literal: Some(2),
        feeds_a_row: true,
    };
    let zero = CbufferRow {
        space: Some(USER_DATA_SPACE),
        literal: Some(1),
        feeds_a_row: true,
    };
    let computed = CbufferRow {
        space: Some(FLAT_TABLE_SPACE),
        literal: None,
        feeds_a_row: false,
    };
    let heap = CbufferRow {
        space: None,
        literal: Some(9),
        feeds_a_row: false,
    };
    let layer = CbufferRow {
        space: Some(50),
        literal: Some(3),
        feeds_a_row: false,
    };
    let table_rows = [flat, promo, stray_user, zero, computed, heap, layer];
    for stage in [
        HwStage::Ls,
        HwStage::Hs,
        HwStage::Es,
        HwStage::Gs,
        HwStage::Vs,
        HwStage::Ps,
        HwStage::Ms,
    ] {
        assert_eq!(
            unguarded_literal_rows(stage, Some(1), &table_rows),
            [flat, promo, stray_user],
            "{stage:?}"
        );
    }
    assert_eq!(
        unguarded_literal_rows(HwStage::Cs, Some(1), &table_rows),
        []
    );
}

#[test]
fn the_quad_mask_pixel_stage_reads_its_mask_past_the_user_zero_dword_on_nvidia() {
    for nvidia in [true, false] {
        let was = lower::TEST_HOST_NVIDIA.replace(Some(nvidia));
        let (shader, table_rows) =
            finished_rows(|| super::quad_mask_ps(FIRST_STAGE).expect("quad mask stage"));
        lower::TEST_HOST_NVIDIA.set(was);
        let bit_mask = CbufferRow {
            space: Some(USER_DATA_SPACE),
            literal: Some(0),
            feeds_a_row: nvidia,
        };
        assert_eq!(
            table_rows
                .iter()
                .filter(|table_row| table_row.literal.is_some())
                .copied()
                .collect::<Vec<_>>(),
            [bit_mask],
            "nvidia={nvidia}"
        );
        assert_eq!(
            user_zero_row(&shader),
            nvidia.then_some(0),
            "nvidia={nvidia}"
        );
        if nvidia {
            assert_eq!(table_rows.len(), 2, "{table_rows:?}");
            assert_eq!(
                unguarded_literal_rows(shader.stage, user_zero_row(&shader), &table_rows),
                []
            );
        }
    }
}

fn corpus_dir() -> Option<PathBuf> {
    if let Some(folder) = env::var_os("VELO_CORPUS_DXBC_DIR") {
        return Some(PathBuf::from(folder));
    }
    let default_cq = PathBuf::from("./shader-corpus");
    default_cq.is_dir().then_some(default_cq)
}

const FLAT_TABLE_PROGRAMS: [(&str, HwStage); 3] = [
    ("2372f66e8b65736f", HwStage::Vs),
    ("82ba5eae46a856a4", HwStage::Ps),
    ("db875f50a166bd91", HwStage::Ms),
];

#[test]
fn graphics_flat_table_rows_on_nvidia_all_pass_the_user_zero_dword() {
    let Some(folder) = corpus_dir() else {
        eprintln!(
            "NOTICE: skipping graphics_flat_table_rows_on_nvidia_all_pass_the_user_zero_dword (no corpus; set VELO_CORPUS_DXBC_DIR to enforce)"
        );
        return;
    };
    for (digest, stage) in FLAT_TABLE_PROGRAMS {
        let raw_bytes = std::fs::read(folder.join(format!("{digest}.dxbc")))
            .unwrap_or_else(|error| panic!("{digest}: {error}"));
        let (shader, table_rows) = std::thread::Builder::new()
            .stack_size(256 << 20)
            .spawn(move || {
                lower::TEST_HOST_NVIDIA.set(Some(true));
                super::with_flat_table_uldc(true, || {
                    finished_rows(|| super::translate(&raw_bytes).expect("translate"))
                })
            })
            .expect("spawn")
            .join()
            .expect("join");
        assert_eq!(shader.stage, stage, "{digest}");
        assert_eq!(
            unguarded_literal_rows(stage, user_zero_row(&shader), &table_rows),
            [],
            "{digest}"
        );
        let guarded_flat = table_rows
            .iter()
            .filter(|table_row| {
                table_row.space == Some(FLAT_TABLE_SPACE) && table_row.literal.is_none()
            })
            .count();
        assert!(
            guarded_flat > 0,
            "{digest}: no flat-table row reached the module ({table_rows:?})"
        );
    }
}
