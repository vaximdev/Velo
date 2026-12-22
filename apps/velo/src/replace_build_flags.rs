//! Extra dxc flags a replacement shader asks for on its first line (`build.rs`).
//!
//! A replacement compiles with the build's fixed flags. One whose first line is exactly
//! `// velo-build: -enable-16bit-types` also gets `-enable-16bit-types` (native 16-bit types:
//! `float16_t`, `half` as 16 bits). Every other file compiles exactly as before. Only that one
//! flag is known: the line is a switch, not a place for any dxc argument.
//!
//! Shared by the build script (`#[path]`) and the program's tests (`main.rs`), so the rule is
//! tested where `cargo test` runs.

/// The first line that turns on native 16-bit types.
pub(crate) const ENABLE_16BIT: &str = "// velo-build: -enable-16bit-types";

/// The extra dxc flags for a replacement whose source is `source`.
pub(crate) fn extra_flags(source: &str) -> &'static [&'static str] {
    match source.lines().next().map(str::trim_end) {
        Some(ENABLE_16BIT) => &["-enable-16bit-types"],
        _ => &[],
    }
}

#[cfg(test)]
mod tests {
    use super::extra_flags;

    #[test]
    fn only_the_first_line_switch_adds_16bit_types() {
        assert_eq!(
            extra_flags("// velo-build: -enable-16bit-types\n[numthreads(64,1,1)] void main() {}"),
            ["-enable-16bit-types"]
        );
        assert_eq!(
            extra_flags("// velo-build: -enable-16bit-types\r\nvoid main() {}"),
            ["-enable-16bit-types"],
            "CRLF"
        );
        let none: [&str; 0] = [];
        assert_eq!(
            extra_flags("// 2dc364df5d3278b8, compute: an ordinary replacement\nvoid main() {}"),
            none
        );
        assert_eq!(
            extra_flags("void main() {}\n// velo-build: -enable-16bit-types"),
            none,
            "not on the first line"
        );
        assert_eq!(
            extra_flags("// velo-build: -enable-16bit-types -O0\nvoid main() {}"),
            none,
            "no other arguments ride along"
        );
        assert_eq!(
            extra_flags(" // velo-build: -enable-16bit-types\n"),
            none,
            "the line starts the file"
        );
        assert_eq!(extra_flags(""), none);
    }
}
