use super::*;
use crate::launch;
use serde::{Deserialize, Serialize};
use std::cmp::Reverse;
use std::collections::BTreeSet;
use velo_settings::{store::Ini, velo_config::VeloConfig};
use velo_settings_core::toml::{VeloDoc, migrate_in_place};
const MAX_RECORDS: usize = 3;

fn allowed(path: &str) -> bool {
    matches!(path, "velo.toml" | "options.ini" | "env.ini")
        || path
            .strip_prefix("data/")
            .and_then(|tail| tail.strip_suffix("/settings.ini"))
            .is_some_and(discover::valid_title_id)
}

const LIMIT: u64 = 4 << 20;
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
struct Stamp {
    hash: String,
    identity: String,
}
#[derive(Serialize, Deserialize, Clone, Debug)]
struct Record {
    path: String,
    old: Option<Stamp>,
    new: String,
    #[serde(default)]
    remove: bool,
}
#[derive(Serialize, Deserialize)]
struct Journal {
    id: String,
    records: Vec<Record>,
    written: usize,
    #[serde(default)]
    created_at: Option<i64>,
    #[serde(default)]
    summary: Option<String>,
}
pub struct Edit {
    record: Record,
    before: Vec<u8>,
    after: Vec<u8>,
}

/// Human-readable snapshot entry for the Restore History UI.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotInfo {
    pub id: String,
    pub timestamp_utc: Option<i64>,
    pub display_time: String,
    pub summary: String,
    pub pinned: bool,
}

fn format_timestamp_utc(unix_seconds: i64) -> String {
    let Ok(dt) = time::OffsetDateTime::from_unix_timestamp(unix_seconds) else {
        return "Unknown time".into();
    };
    let Ok(fmt) = time::format_description::parse_borrowed::<2>(
        "[year]-[month]-[day] [hour]:[minute]:[second] UTC",
    ) else {
        return unix_seconds.to_string();
    };
    dt.format(&fmt).unwrap_or_else(|_| unix_seconds.to_string())
}

fn timestamp_from_id(contents: &str) -> Option<i64> {
    let nanos = contents.split('-').next_back()?.parse::<u128>().ok()?;
    let seconds = (nanos / 1_000_000_000) as i64;
    (seconds > 1_500_000_000).then_some(seconds)
}

fn snapshot(file_path: &Path) -> Result<(Option<Stamp>, Vec<u8>)> {
    clean(file_path)?;
    if !file_path.try_exists()? {
        return Ok((None, vec![]));
    }
    let md = file_path.metadata()?;
    #[cfg(unix)]
    let identity = {
        use std::os::unix::fs::MetadataExt;
        ensure!(md.nlink() == 1);
        format!("{}:{}:{:?}", md.dev(), md.ino(), md.modified()?)
    };
    #[cfg(windows)]
    let identity = format!("{:?}:{:?}", md.created()?, md.modified()?);
    let read_result = read(file_path, LIMIT)?;
    Ok((
        Some(Stamp {
            hash: digest(&read_result),
            identity,
        }),
        read_result,
    ))
}

fn validate_payload(file_path: &str, raw_bytes: &[u8]) -> Result<()> {
    if file_path == "velo.toml" {
        if !raw_bytes.is_empty() {
            let contents =
                std::str::from_utf8(raw_bytes).context("velo.toml must be valid UTF-8")?;
            parse_velo(contents)?;
        }
    } else {
        Ini::decode(raw_bytes)?;
    }
    Ok(())
}

fn parse_velo(contents: &str) -> Result<VeloDoc> {
    let (document, issues) = VeloDoc::parse_with_issues(contents);
    if let Some(issue) = issues
        .iter()
        .find(|issue| issue.message != "Duplicate key (last value used)")
    {
        bail!("velo.toml:{}: {}", issue.line, issue.message);
    }
    Ok(document)
}

fn read_velo(root: &Path) -> Result<Option<(Vec<u8>, VeloDoc)>> {
    let file_path = inside(root, Path::new("velo.toml"))?;
    if !file_path.try_exists()? {
        return Ok(None);
    }
    let raw_bytes = read(&file_path, LIMIT)?;
    let contents = std::str::from_utf8(&raw_bytes).context("velo.toml is not valid UTF-8")?;
    let document = parse_velo(contents)?;
    Ok(Some((raw_bytes, document)))
}

/// Read settings while the game may own writes.
pub fn load_velo(root: &Path) -> Result<VeloConfig> {
    Ok(
        read_velo(root)?.map_or_else(VeloConfig::default, |(_, document)| {
            VeloConfig::from_document(document)
        }),
    )
}

fn canonical_velo_locked(root: &Path) -> Result<Option<(VeloDoc, bool)>> {
    let Some((raw_bytes, initial)) = read_velo(root)? else {
        return Ok(None);
    };
    let mut document = initial.clone();
    migrate_in_place(&mut document);
    let modified = document != initial;
    if modified {
        let backup = inside(root, Path::new("velo.toml.bak"))?;
        if !backup.try_exists()? {
            atomic(&backup, &raw_bytes)?;
        }
    }
    Ok(Some((document, modified)))
}

/// Reload after the engine releases the settings file. A legacy file written
/// by an older engine is migrated under the same guard as a normal save.
pub fn reload_after_game(root: &Path) -> Result<VeloConfig> {
    let _lock = lock(root, ".launcher-start.lock")?;
    launch::ensure_idle(root)?;
    recover_locked(root)?;
    migrate_velo_locked(root)
}

pub(crate) fn migrate_velo_locked(root: &Path) -> Result<VeloConfig> {
    let Some((document, modified)) = canonical_velo_locked(root)? else {
        return Ok(VeloConfig::default());
    };
    if modified {
        atomic(
            &inside(root, Path::new("velo.toml"))?,
            document.to_toml().as_bytes(),
        )?;
    }
    Ok(VeloConfig::from_document(document))
}

/// Prepare an atomic journaled edit for `velo.toml`.
pub fn preview_velo(root: &Path, config: &VeloConfig) -> Result<Option<Edit>> {
    let file_path = "velo.toml";
    let (previous, earlier) = snapshot(&inside(root, Path::new(file_path))?)?;
    let serialized = config.document().to_toml();
    // Round-trip sanity check before writing.
    parse_velo(&serialized)?;
    let later = serialized.into_bytes();
    ensure!(later.len() as u64 <= LIMIT);
    Ok((previous.is_none() || earlier != later).then(|| Edit {
        record: Record {
            path: file_path.into(),
            old: previous,
            new: digest(&later),
            remove: false,
        },
        before: earlier,
        after: later,
    }))
}

/// Atomically save `velo.toml` through the crash-safe journal with a human-readable summary.
pub fn save_velo(root: &Path, config: &VeloConfig, summary: &str) -> Result<Option<String>> {
    save_velo_checked(root, config, summary, || Ok(()))
}

pub fn save_velo_checked(
    root: &Path,
    config: &VeloConfig,
    summary: &str,
    check: impl FnOnce() -> Result<()>,
) -> Result<Option<String>> {
    let _lock = lock(root, ".launcher-start.lock")?;
    launch::ensure_idle(root)?;
    recover_locked(root)?;
    check()?;
    let previous = canonical_velo_locked(root)?;
    let summary = if summary.trim().is_empty() {
        let prev = previous.map_or_else(VeloConfig::default, |(document, _)| {
            VeloConfig::from_document(document)
        });
        config.diff_summary(&prev)
    } else {
        summary.trim().to_string()
    };
    let Some(edit) = preview_velo(root, config)? else {
        return Ok(None);
    };
    save_locked_with_summary(root, &[edit], Some(summary))
}

pub fn preview(
    root: &Path,
    file_path: &str,
    change: impl FnOnce(&mut Ini) -> Result<()>,
) -> Result<Option<Edit>> {
    ensure!(allowed(file_path) && file_path != "velo.toml");
    let (previous, earlier) = snapshot(&inside(root, Path::new(file_path))?)?;
    let mut decode_result = Ini::decode(&earlier)?;
    change(&mut decode_result)?;
    let later = decode_result.encode();
    ensure!(later.len() as u64 <= LIMIT && Ini::decode(&later)?.encode() == later);
    Ok((earlier != later).then(|| Edit {
        record: Record {
            path: file_path.into(),
            old: previous,
            new: digest(&later),
            remove: false,
        },
        before: earlier,
        after: later,
    }))
}
pub fn archive_legacy(root: &Path) -> Result<Vec<Edit>> {
    let mut edits = vec![];
    for name in [
        "options.ini",
        "env.ini",
        &discover::settings_rel(&discover::title_id(root, None)),
    ] {
        if let Some(e) = preview(root, name, |i| {
            i.migrate();
            Ok(())
        })? {
            edits.push(e)
        }
    }
    Ok(edits)
}
fn journal(root: &Path) -> PathBuf {
    root.join("settings-backup/pending.json")
}
fn recover_locked(root: &Path) -> Result<()> {
    let file_path = inside(root, Path::new("settings-backup/pending.json"))?;
    clean(&file_path)?;
    if !file_path.try_exists()? {
        return Ok(());
    }
    let journal: Journal = parse(&read(&file_path, LIMIT)?)?;
    ensure!(
        !journal.id.is_empty()
            && journal
                .id
                .bytes()
                .all(|byte| byte.is_ascii_digit() || byte == b'-')
            && journal.records.len() <= MAX_RECORDS
    );
    let folder = inside(root, &Path::new("settings-backup").join(&journal.id))?;
    for (index, record) in journal.records.iter().enumerate().rev() {
        ensure!(allowed(&record.path));
        let inside_result = inside(root, Path::new(&record.path))?;
        let (current_time, _) = snapshot(&inside_result)?;
        let hash = current_time
            .as_ref()
            .map(|this_current_time| &this_current_time.hash);
        if hash == record.old.as_ref().map(|this_old| &this_old.hash) {
            continue;
        }
        ensure!(
            hash == if record.remove {
                None
            } else {
                Some(&record.new)
            },
            "external edit during recovery"
        );
        if let Some(previous) = &record.old {
            let read_result = read(&folder.join(format!("{index}.bak")), LIMIT)?;
            ensure!(digest(&read_result) == previous.hash);
            atomic(&inside_result, &read_result)?
        } else {
            fs::remove_file(&inside_result)?
        }
    }
    atomic(&folder.join("rolled-back.json"), &canonical(&journal)?)?;
    remove_pending(root)
}
fn remove_pending(root: &Path) -> Result<()> {
    fs::remove_file(journal(root))?;
    #[cfg(unix)]
    fs::File::open(root.join("settings-backup"))?.sync_all()?;
    Ok(())
}
pub(crate) fn recover_for_play(root: &Path) -> Result<()> {
    recover_locked(root)
}
pub fn apply(root: &Path, edits: &[Edit]) -> Result<()> {
    save(root, edits).map(|_| ())
}
pub fn save(root: &Path, edits: &[Edit]) -> Result<Option<String>> {
    save_with_summary(root, edits, None)
}
pub fn save_with_summary(
    root: &Path,
    edits: &[Edit],
    summary: Option<String>,
) -> Result<Option<String>> {
    let _lock = lock(root, ".launcher-start.lock")?;
    launch::ensure_idle(root)?;
    recover_locked(root)?;
    save_locked_with_summary(root, edits, summary)
}
pub(crate) fn save_locked(root: &Path, edits: &[Edit]) -> Result<Option<String>> {
    save_locked_with_summary(root, edits, None)
}
pub(crate) fn save_locked_with_summary(
    root: &Path,
    edits: &[Edit],
    summary: Option<String>,
) -> Result<Option<String>> {
    if edits.is_empty() {
        return Ok(None);
    }
    let result = commit_with_summary(root, edits, usize::MAX, summary);
    if result.is_err() {
        recover_locked(root)?
    }
    let identifier = result?;
    if let Err(error) = prune(root) {
        eprintln!("Backup cleanup: {error:#}");
    }
    Ok(Some(identifier))
}

// Delete only files we own. Never recurse into unexpected subdirectories.
fn prune(root: &Path) -> Result<()> {
    for identifier in snapshots(root)?.into_iter().skip(50) {
        let folder = inside(root, &Path::new("settings-backup").join(&identifier))?;
        if folder.join("pinned").try_exists()? || folder.join(".pinned").try_exists()? {
            continue;
        }
        let applied = folder.join("applied.json");
        let Ok(j) = read(&applied, LIMIT).and_then(|raw_bytes| parse::<Journal>(&raw_bytes)) else {
            continue;
        };
        if j.id != identifier || j.written != j.records.len() || j.written > MAX_RECORDS {
            continue;
        }
        for name in (0..j.written)
            .map(|index| format!("{index}.bak"))
            .chain(["journal.json".into(), "applied.json".into()])
        {
            let inside_result = inside(&folder, Path::new(&name))?;
            if inside_result.is_file() {
                fs::remove_file(inside_result)?;
            }
        }
        let _ = fs::remove_dir(&folder);
    }
    Ok(())
}

fn valid_id(contents: &str) -> bool {
    !contents.is_empty()
        && contents
            .bytes()
            .all(|byte| byte.is_ascii_digit() || byte == b'-')
}
pub fn snapshots(root: &Path) -> Result<Vec<String>> {
    let folder = inside(root, Path::new("settings-backup"))?;
    clean(&folder)?;
    let mut ids = vec![];
    if folder.try_exists()? {
        for item in fs::read_dir(folder)? {
            let item = item?;
            let owned = item.file_name().to_string_lossy().into_owned();
            if valid_id(&owned)
                && clean(&item.path()).is_ok()
                && item.path().join("applied.json").is_file()
            {
                ids.push(owned)
            }
        }
    }
    ids.sort_by_key(|identifier| {
        Reverse(
            identifier
                .split('-')
                .next_back()
                .and_then(|value| value.parse::<u128>().ok()),
        )
    });
    Ok(ids)
}

/// List snapshots with human-readable timestamps and change summaries (replacing raw nonce IDs).
pub fn list_snapshots(root: &Path) -> Result<Vec<SnapshotInfo>> {
    let mut output = Vec::new();
    for identifier in snapshots(root)? {
        let folder = inside(root, &Path::new("settings-backup").join(&identifier))?;
        let applied = folder.join("applied.json");
        let Ok(j) = read(&applied, LIMIT).and_then(|raw_bytes| parse::<Journal>(&raw_bytes)) else {
            continue;
        };
        let ts = j.created_at.or_else(|| timestamp_from_id(&identifier));
        let display_time = ts
            .map(format_timestamp_utc)
            .unwrap_or_else(|| "Earlier snapshot".into());
        let summary = j
            .summary
            .filter(|this_summary| !this_summary.trim().is_empty())
            .unwrap_or_else(|| {
                let names: Vec<&str> = j
                    .records
                    .iter()
                    .map(|record| record.path.as_str())
                    .collect();
                if names.is_empty() {
                    "Settings snapshot".into()
                } else {
                    format!("Updated {}", names.join(", "))
                }
            });
        let pinned = folder.join("pinned").try_exists().unwrap_or(false)
            || folder.join(".pinned").try_exists().unwrap_or(false);
        output.push(SnapshotInfo {
            id: identifier,
            timestamp_utc: ts,
            display_time,
            summary,
            pinned,
        });
    }
    Ok(output)
}

pub fn restore(root: &Path, contents: &str, undo: bool) -> Result<Option<String>> {
    ensure!(valid_id(contents));
    let folder = inside(root, &Path::new("settings-backup").join(contents))?;
    let journal: Journal = parse(&read(&folder.join("applied.json"), LIMIT)?)?;
    ensure!(
        journal.id == contents
            && journal.records.len() == journal.written
            && journal.written <= MAX_RECORDS
    );
    let mut edits = vec![];
    for (index, this_record) in journal.records.iter().enumerate() {
        ensure!(allowed(&this_record.path));
        let (previous, earlier) = snapshot(&inside(root, Path::new(&this_record.path))?)?;
        if undo {
            ensure!(
                previous.as_ref().map(|this_previous| &this_previous.hash)
                    == if this_record.remove {
                        None
                    } else {
                        Some(&this_record.new)
                    },
                "Settings changed since save"
            );
        }
        let later = read(&folder.join(format!("{index}.bak")), LIMIT)?;
        let updated = digest(&later);
        ensure!(
            this_record
                .old
                .as_ref()
                .map_or(later.is_empty(), |this_old| this_old.hash == updated)
        );
        validate_payload(&this_record.path, &later)?;
        if earlier != later || previous.is_some() != this_record.old.is_some() {
            edits.push(Edit {
                record: Record {
                    path: this_record.path.clone(),
                    old: previous,
                    new: updated,
                    remove: this_record.old.is_none(),
                },
                before: earlier,
                after: later,
            });
        }
    }
    save_with_summary(root, &edits, Some(format!("Restored snapshot {contents}")))
}

#[cfg(test)]
fn commit(root: &Path, edits: &[Edit], interrupt_at: usize) -> Result<String> {
    commit_with_summary(root, edits, interrupt_at, None)
}

fn commit_with_summary(
    root: &Path,
    edits: &[Edit],
    interrupt_at: usize,
    summary: Option<String>,
) -> Result<String> {
    let mut this_journal = Journal {
        id: nonce(),
        records: edits.iter().map(|edit| edit.record.clone()).collect(),
        written: 0,
        created_at: Some(time::OffsetDateTime::now_utc().unix_timestamp()),
        summary,
    };
    let folder = inside(root, &Path::new("settings-backup").join(&this_journal.id))?;
    clean(&folder)?;
    fs::create_dir_all(&folder)?;
    let mut paths = BTreeSet::new();
    for (index, edit) in edits.iter().enumerate() {
        let inside_result = inside(root, Path::new(&edit.record.path))?;
        ensure!(
            paths.insert(inside_result.clone()) && snapshot(&inside_result)?.0 == edit.record.old,
            "stale edit"
        );
        atomic(&folder.join(format!("{index}.bak")), &edit.before)?
    }
    atomic(&folder.join("journal.json"), &canonical(&this_journal)?)?;
    atomic(&journal(root), &canonical(&this_journal)?)?;
    for (index, edit) in edits.iter().enumerate() {
        let inside_result = inside(root, Path::new(&edit.record.path))?;
        ensure!(
            snapshot(&inside_result)?.0 == edit.record.old,
            "changed since preview"
        );
        fs::create_dir_all(inside_result.parent().unwrap())?;
        if edit.record.remove {
            fs::remove_file(&inside_result)?
        } else {
            atomic(&inside_result, &edit.after)?;
        }
        ensure!(index != interrupt_at, "interrupt");
        if !edit.record.remove {
            let stored = read(&inside_result, LIMIT)?;
            if edit.record.path == "velo.toml" {
                validate_payload(&edit.record.path, &stored)?;
                ensure!(stored == edit.after);
            } else {
                ensure!(Ini::decode(&stored)?.encode() == edit.after);
            }
        }
        this_journal.written += 1;
        atomic(&journal(root), &canonical(&this_journal)?)?
    }
    atomic(&folder.join("applied.json"), &canonical(&this_journal)?)?;
    remove_pending(root)?;
    Ok(this_journal.id)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn crash_recover_and_retry() {
        let tempdir_result = tempfile::tempdir().unwrap();
        let root = tempdir_result.path();
        let initial = b"frame_cap=auto\r\n; keep\r\n";
        fs::write(root.join("options.ini"), initial).unwrap();
        fs::write(root.join("env.ini"), b"VELO_FRAME_PACING=1").unwrap();
        for index in 0..2 {
            let edits = archive_legacy(root).unwrap();
            assert!(commit(root, &edits, index).is_err());
            recover_locked(root).unwrap();
            assert_eq!(fs::read(root.join("options.ini")).unwrap(), initial)
        }
        apply(root, &archive_legacy(root).unwrap()).unwrap();
        assert!(archive_legacy(root).unwrap().is_empty());
    }
    #[test]
    fn changed_and_excluded() {
        let tempdir_result = tempfile::tempdir().unwrap();
        let root = tempdir_result.path();
        assert!(preview(root, "saves/config", |_| Ok(())).is_err());
        let edit = preview(root, "options.ini", |i| i.set("", "vsync", "off"))
            .unwrap()
            .unwrap();
        fs::write(root.join("options.ini"), "external").unwrap();
        assert!(apply(root, &[edit]).is_err());
        assert_eq!(fs::read(root.join("options.ini")).unwrap(), b"external")
    }
    #[test]
    fn velo_atomic_save_and_human_readable_snapshots() -> Result<()> {
        let tempdir_result = tempfile::tempdir()?;
        let root = tempdir_result.path();
        let mut config = VeloConfig::default();
        config.meta.profile = "ps5-pro".into();
        config.display.hdr = true;
        let id1 = save_velo(root, &config, "Applied PS5 Pro")?.unwrap();
        assert_eq!(
            load_velo(root)?.document().to_toml(),
            config.document().to_toml()
        );

        config.display.resolution = "3840x2160".into();
        let _id2 = save_velo(root, &config, "")?.unwrap();
        let list = list_snapshots(root)?;
        assert_eq!(list.len(), 2);
        assert!(list[0].display_time.contains("UTC"));
        assert!(list[0].summary.contains("resolution -> 3840x2160"));
        assert_eq!(list[1].summary, "Applied PS5 Pro");

        restore(root, &id1, false)?;
        assert!(!root.join("velo.toml").exists());
        Ok(())
    }
}

#[test]
fn bounded_history_preserves_pins() -> Result<()> {
    let tempdir_result = tempfile::tempdir()?;
    for index in 0..54 {
        let folder = tempdir_result
            .path()
            .join(format!("settings-backup/1-{index}"));
        fs::create_dir_all(&folder)?;
        let journal = Journal {
            id: format!("1-{index}"),
            records: vec![],
            written: 0,
            created_at: None,
            summary: None,
        };
        fs::write(folder.join("applied.json"), canonical(&journal)?)?;
        if index == 1 {
            fs::write(folder.join("pinned"), [])?;
        }
    }
    prune(tempdir_result.path())?;
    let left = snapshots(tempdir_result.path())?;
    ensure!(left.len() == 51 && left.contains(&"1-1".into()) && left[0] == "1-53");
    Ok(())
}

#[test]
fn journal_accepts_only_canonical_settings_paths() -> Result<()> {
    let folder = tempfile::tempdir()?;
    let root = folder.path();
    let valid = "data/1234ABCD/settings.ini";
    fs::create_dir_all(root.join("data/1234ABCD"))?;
    let edit = preview(root, valid, |i| i.set_game("frame_rate", "60"))?.unwrap();
    let identifier = save(root, &[edit])?.unwrap();
    assert!(root.join(valid).is_file());
    restore(root, &identifier, true)?;
    assert!(!root.join(valid).exists());
    for name in [
        "data/../settings.ini",
        "data/ZZZZZZZZ/settings.ini",
        "data/1234ABCD/../settings.ini",
        "data/1234567/settings.ini",
        "data/123456789/settings.ini",
        "data/1234ABCD/settings.ini.bak",
        "controls.ini",
    ] {
        assert!(preview(root, name, |_| Ok(())).is_err());
    }
    Ok(())
}
