//! Portable marker for the process that owns settings writes.

use std::path::{Path, PathBuf};

pub const LOCK_SUFFIX: &str = ".running";

pub fn lock_path(config_path: &Path) -> PathBuf {
    let mut file_path = config_path.as_os_str().to_os_string();
    file_path.push(LOCK_SUFFIX);
    PathBuf::from(file_path)
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct LockMarker {
    pub pid: u32,
    pub started_unix: u64,
    pub image_hint: String,
}

pub fn format_marker(marker: &LockMarker) -> String {
    format!(
        "pid = {}\nstarted_unix = {}\nimage_hint = {}\n",
        marker.pid, marker.started_unix, marker.image_hint
    )
}

pub fn parse_marker(contents: &str) -> Option<LockMarker> {
    let mut fields = contents.splitn(3, '\n');
    let pid = fields.next()?.strip_prefix("pid = ")?.trim().parse().ok()?;
    if pid == 0 {
        return None;
    }
    let started_unix = fields
        .next()?
        .strip_prefix("started_unix = ")?
        .trim()
        .parse()
        .ok()?;
    // Legacy writers omitted the image hint. The current format keeps it last
    // so its contents can be preserved verbatim.
    let image_hint = match fields.next() {
        None | Some("") => String::new(),
        Some(field) => {
            let value = field.strip_prefix("image_hint = ")?;
            value.strip_suffix('\n').unwrap_or(value).to_owned()
        }
    };
    Some(LockMarker {
        pid,
        started_unix,
        image_hint,
    })
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum LockProbe {
    /// The caller found no marker file.
    Free,
    Held(LockMarker),
    /// A malformed marker has no owner and carries a default payload.
    Stale(LockMarker),
}

pub fn classify_marker<F>(contents: &str, is_live_velo_pid: F) -> LockProbe
where
    F: FnOnce(u32, u64) -> bool,
{
    let Some(marker) = parse_marker(contents) else {
        return LockProbe::Stale(LockMarker::default());
    };
    if is_live_velo_pid(marker.pid, marker.started_unix) {
        LockProbe::Held(marker)
    } else {
        LockProbe::Stale(marker)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn marker() -> LockMarker {
        LockMarker {
            pid: 123,
            started_unix: 1_700_000_000,
            image_hint: r"C:\Velo\bin\velo.exe".into(),
        }
    }

    #[test]
    fn marker_round_trips_and_legacy_markers_parse() {
        assert_eq!(
            lock_path(Path::new("config/velo.toml")),
            Path::new("config/velo.toml.running")
        );
        let marker = marker();
        assert_eq!(parse_marker(&format_marker(&marker)), Some(marker.clone()));
        assert_eq!(
            parse_marker("pid = 123\nstarted_unix = 1700000000\n"),
            Some(LockMarker {
                image_hint: String::new(),
                ..marker
            })
        );
    }

    #[test]
    fn live_owner_is_held() {
        let marker = marker();
        assert_eq!(
            classify_marker(&format_marker(&marker), |pid, started| {
                (pid, started) == (marker.pid, marker.started_unix)
            }),
            LockProbe::Held(marker)
        );
    }

    #[test]
    fn dead_pid_is_stale() {
        let marker = marker();
        assert_eq!(
            classify_marker(&format_marker(&marker), |_, _| false),
            LockProbe::Stale(marker)
        );
    }

    #[test]
    fn reused_pid_is_stale() {
        let marker = marker();
        let reused_start = marker.started_unix + 1;
        assert_eq!(
            classify_marker(&format_marker(&marker), |pid, started| {
                assert_eq!(pid, marker.pid);
                started == reused_start
            }),
            LockProbe::Stale(marker)
        );
    }

    #[test]
    fn empty_or_corrupt_markers_are_stale() {
        for contents in [
            "",
            "incomplete",
            "pid = 123\nstarted_unix = yesterday",
            "pid = 123\n",
        ] {
            assert_eq!(
                classify_marker(contents, |_, _| panic!("malformed marker has no owner")),
                LockProbe::Stale(LockMarker::default())
            );
        }
    }
}
