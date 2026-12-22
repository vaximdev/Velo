//! Test title for tools/play-fixture.sh. Never included in the launcher.
use std::env;
use std::fs;
use std::path::Path;
use std::process;
use std::thread;
use std::time::Duration;
fn main() {
    let arguments: Vec<_> = env::args().skip(1).collect();
    assert_eq!(arguments[0], "run");
    assert_eq!(arguments[2], "--execute");
    assert_eq!(env::var("VELO_FRAME_RATE").unwrap(), "144");
    assert_eq!(env::var("VELO_TEST_KEEP").unwrap(), "x=y");
    assert!(env::var_os("VELO_TEST_REMOVE").is_none());
    assert!(env::var_os("VELO_UNKNOWN_PARENT").is_none());
    let cwd = env::current_dir().unwrap();
    assert!(!cwd.to_string_lossy().starts_with(r"\\?\"));
    assert_eq!(env::var("VELO_SHADER_REPLACE").unwrap(), "off");
    let bias = env::var("VELO_TEXTURE_BIAS").unwrap();
    assert!(!cwd.join("bin/shader-replace").exists());
    let mut paths = format!("cwd={}\nbias={bias}\n", cwd.display());
    if let Ok(cores) = env::var("VELO_CORES") {
        paths.push_str(&format!("cores={cores}\n"));
    }
    for (lookup_key, relative) in [("VELO_DATA_DIR", "data"), ("VELO_CACHE_DIR", "cache")] {
        let value = env::var(lookup_key).unwrap();
        assert!(!value.starts_with(r"\\?\"), "{lookup_key}");
        assert_eq!(Path::new(&value), cwd.join(relative), "{lookup_key}");
        paths.push_str(&format!("{lookup_key}={value}\n"));
    }
    fs::write("logs/child-started", paths).unwrap();
    thread::sleep(Duration::from_millis(5000));
    process::exit(37)
}
