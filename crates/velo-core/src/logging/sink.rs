//! Where finished lines end up: stderr, and the file of `VELO_LOG_FILE` if there is one.

use crate::ensure_outside_repo;
use std::borrow::Cow;
use std::fs::File;
use std::io::{self, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock, PoisonError};

pub(super) static SINK: Sink = Sink::new();

pub(super) struct Sink {
    /// Whether stderr is a terminal, which shows colors. Redirected, it gets plain text.
    colors: AtomicBool,
    file: OnceLock<Mutex<File>>,
}

impl Sink {
    const fn new() -> Self {
        Self {
            colors: AtomicBool::new(false),
            file: OnceLock::new(),
        }
    }

    pub(super) fn set_colors(&self, colors: bool) {
        self.colors.store(colors, Relaxed);
    }

    /// Also writes to a new file at `path` from here on. The first file stays if there is one.
    pub(super) fn mirror_to(&self, file_path: &Path) -> Result<(), String> {
        if self.file.get().is_none() {
            let _ = self.file.set(Mutex::new(create(file_path)?));
        }
        Ok(())
    }

    pub(super) fn write(&self, text_line: &[u8]) {
        self.write_to(&mut io::stderr(), text_line);
    }

    /// A log that cannot be written has nowhere to say so: errors are ignored.
    fn write_to(&self, stderr: &mut impl Write, text_line: &[u8]) {
        let plain = without_colors(text_line);
        let displayed = if self.colors.load(Relaxed) {
            text_line
        } else {
            &plain
        };
        let _ = stderr.write_all(displayed);
        self.with_file(|file| file.write_all(&plain));
    }

    pub(super) fn flush_file(&self) {
        self.with_file(File::flush);
    }

    fn with_file(&self, action: impl FnOnce(&mut File) -> io::Result<()>) {
        if let Some(file) = self.file.get() {
            let _ = action(&mut file.lock().unwrap_or_else(PoisonError::into_inner));
        }
    }
}

fn create(file_path: &Path) -> Result<File, String> {
    if !file_path.is_absolute() {
        return Err("expected an absolute log path".into());
    }
    ensure_outside_repo(file_path).map_err(|error| error.to_string())?;
    File::create(file_path).map_err(|error| error.to_string())
}

/// `line` without its ANSI control sequences: `ESC [`, parameters, and a final byte from `@` to
/// `~`. An escape that starts nothing of the kind stays.
fn without_colors(text_line: &[u8]) -> Cow<'_, [u8]> {
    const START: &[u8] = b"\x1b[";
    let following = |raw_bytes: &[u8]| {
        raw_bytes
            .windows(START.len())
            .position(|pair| pair == START)
    };
    let Some(mut location) = following(text_line) else {
        return text_line.into();
    };
    let mut plain = Vec::with_capacity(text_line.len());
    let mut remainder = text_line;
    loop {
        plain.extend_from_slice(&remainder[..location]);
        let sequence = &remainder[location + START.len()..];
        let finish = sequence
            .iter()
            .position(|byte| (b'@'..=b'~').contains(byte));
        remainder = finish.map_or(&[], |finish| &sequence[finish + 1..]);
        match following(remainder) {
            Some(located) => location = located,
            None => break,
        }
    }
    plain.extend_from_slice(remainder);
    plain.into()
}

#[cfg(test)]
mod tests {
    use super::*;

    const COLORED: &[u8] = b"\x1b[2m2026-12-18T12:00:00Z\x1b[0m \x1b[32m INFO\x1b[0m velo: line\n";
    const PLAIN: &[u8] = b"2026-12-18T12:00:00Z  INFO velo: line\n";

    #[test]
    fn color_sequences_are_cut_out_whole() {
        assert_eq!(*without_colors(COLORED), *PLAIN);
        assert!(matches!(without_colors(PLAIN), Cow::Borrowed(_)));
        assert_eq!(*without_colors(b"a\x1b[1;31"), *b"a", "cut short");
        assert_eq!(
            *without_colors(b"a\x1bb\x1b"),
            *b"a\x1bb\x1b",
            "no sequence"
        );
    }

    #[test]
    fn stderr_gets_colors_only_as_a_terminal() {
        let sink = Sink::new();
        let stored = |sink: &Sink| {
            let mut output = Vec::new();
            sink.write_to(&mut output, COLORED);
            output
        };
        assert_eq!(stored(&sink), PLAIN);
        sink.set_colors(true);
        assert_eq!(stored(&sink), COLORED);
    }

    #[test]
    fn the_file_starts_over_and_gets_plain_lines() {
        let folder = std::env::temp_dir().join(format!("velo-core-log-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let file_path = folder.join("run.log");
        std::fs::write(&file_path, "previous run\n").unwrap();

        let sink = Sink::new();
        sink.set_colors(true);
        assert!(sink.mirror_to(Path::new("relative.log")).is_err());
        sink.mirror_to(&file_path).unwrap();
        sink.write_to(&mut io::sink(), COLORED);
        sink.write_to(&mut io::sink(), b"second\n");
        drop(sink);
        let expected = [PLAIN, b"second\n"].concat();
        assert_eq!(std::fs::read(&file_path).unwrap(), expected);

        std::fs::write(folder.join(crate::policy::ROOT_MARKER), "").unwrap();
        assert!(
            Sink::new().mirror_to(&file_path).is_err(),
            "in a source tree"
        );
        let _ = std::fs::remove_dir_all(&folder);
    }
}
