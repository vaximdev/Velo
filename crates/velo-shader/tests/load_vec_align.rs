use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use velo_shader::{Container, DxilProgram, FourCC, ShaderKind, emit};

fn oracle_root() -> Option<PathBuf> {
    env::var_os("VELO_ORACLE_DIR").map(PathBuf::from)
}

fn programs_in(folder: &Path, extension: &str) -> Vec<(String, Vec<u8>)> {
    let mut located: Vec<(String, Vec<u8>)> = fs::read_dir(folder)
        .unwrap()
        .flatten()
        .map(|record| record.path())
        .filter(|file_path| file_path.extension().is_some_and(|x| x == extension))
        .map(|file_path| {
            (
                file_path
                    .file_name()
                    .unwrap()
                    .to_string_lossy()
                    .into_owned(),
                fs::read(&file_path).unwrap(),
            )
        })
        .collect();
    located.sort();
    located
}

fn assert_well_formed(dxil: &[u8], category: ShaderKind, name: &str) {
    assert_ne!(&dxil[4..20], &[0u8; 16], "{name}: non-zero DXBC digest");
    let container = Container::parse(dxil).unwrap();
    let program = DxilProgram::parse(container.part(FourCC::DXIL).unwrap().data).unwrap();
    assert_eq!(program.kind, category, "{name}");
    assert!(program.is_standard_layout(), "{name}");
}

fn changed_programs(
    programs: &[(String, Vec<u8>)],
    category: ShaderKind,
    untranslatable: &[&str],
) -> usize {
    let mut modified = 0;
    for (name, guest) in programs {
        let Ok(default) = emit::translate(guest) else {
            assert!(
                untranslatable.contains(&name.as_str()),
                "{name}: translation failed"
            );
            continue;
        };
        let off = emit::with_load_vectorize_align(false, || emit::translate(guest)).unwrap();
        let enabled = emit::with_load_vectorize_align(true, || emit::translate(guest)).unwrap();
        assert_eq!(default.dxil, enabled.dxil, "{name}: default vs explicit on");
        assert_well_formed(&enabled.dxil, category, name);
        if enabled.dxil != off.dxil {
            modified += 1;
        }
    }
    modified
}

#[test]
fn off_by_default_and_on_translates_the_scarlett_and_mesh_oracles() {
    assert!(!emit::load_vectorize_align_enabled());
    let Some(root) = oracle_root() else {
        println!("W4-LOAD-VECTORIZE-ALIGN oracles: not checked, VELO_ORACLE_DIR is unset");
        return;
    };
    emit::set_host_max_wave(32);
    emit::set_view_heap_limit(999999);
    emit::set_view_title_limit(606782);
    let scarlett = programs_in(&root.join("shaders"), "bin");
    assert_eq!(scarlett.len(), 5);
    changed_programs(&scarlett, ShaderKind::Compute, &["inline_rayquery.bin"]);
    let mesh = programs_in(&root.join("mesh-shaders"), "dxbc");
    assert!(mesh.len() >= 10, "{} mesh oracles", mesh.len());
    assert!(
        changed_programs(&mesh, ShaderKind::Mesh, &[]) > 0,
        "W4-LOAD-VECTORIZE-ALIGN changes no mesh oracle"
    );
}
