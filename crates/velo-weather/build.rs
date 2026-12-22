//! Compiles `src/guard.c`, the guarded calls into the game: Rust cannot catch a Windows structured
//! exception itself, so these few functions are C (MSVC `__try` / `__except`). Only a Windows
//! target runs the game.

use std::env;
fn main() {
    println!("cargo:rerun-if-changed=src/guard.c");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    cc::Build::new()
        .file("src/guard.c")
        .compile("velo_weather_guard");
}
