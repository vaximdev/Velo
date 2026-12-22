use super::*;
use art::SLOTS;
use std::collections::BTreeSet;
use std::process::Command;
use std::thread;
use std::time::Duration;
use std::time::Instant;
use std::time::SystemTime;
use std::time::UNIX_EPOCH;
const MAX: u64 = 16 << 20;
const NAME: &str = "Velo Launcher";
#[derive(Clone, Debug, PartialEq)]
enum Data {
    Object(Vec<Node>),
    Raw(u8, Vec<u8>),
}
#[derive(Clone, Debug, PartialEq)]
struct Node {
    key: Vec<u8>,
    value: Data,
}
fn take<'a>(raw_bytes: &mut &'a [u8], number: usize) -> Result<&'a [u8]> {
    let (left, right) = raw_bytes
        .split_at_checked(number)
        .context("truncated KV1")?;
    *raw_bytes = right;
    Ok(left)
}
fn cstr<'a>(raw_bytes: &mut &'a [u8]) -> Result<&'a [u8]> {
    let context_result = raw_bytes
        .iter()
        .position(|&byte| byte == 0)
        .context("missing NUL")?;
    Ok(&take(raw_bytes, context_result + 1)?[..context_result])
}
fn object(raw_bytes: &mut &[u8], depth: u8, total: &mut usize) -> Result<Vec<Node>> {
    ensure!(depth <= 32);
    let mut output = vec![];
    loop {
        let t = take(raw_bytes, 1)?[0];
        if t == 8 {
            return Ok(output);
        }
        *total += 1;
        ensure!(*total <= 200000);
        let lookup_key = cstr(raw_bytes)?.to_owned();
        let value = match t {
            0 => Data::Object(object(raw_bytes, depth + 1, total)?),
            1 => Data::Raw(t, cstr(raw_bytes)?.into()),
            2 | 3 | 4 | 6 | 7 => Data::Raw(t, take(raw_bytes, if t == 7 { 8 } else { 4 })?.into()),
            _ => bail!("unsupported KV1 type {t}"),
        };
        output.push(Node {
            key: lookup_key,
            value,
        })
    }
}
fn write(nodes: &[Node], raw_bytes: &mut Vec<u8>) {
    for node in nodes {
        raw_bytes.push(match &node.value {
            Data::Object(_) => 0,
            Data::Raw(t, _) => *t,
        });
        raw_bytes.extend(&node.key);
        raw_bytes.push(0);
        match &node.value {
            Data::Object(object) => write(object, raw_bytes),
            Data::Raw(t, v) => {
                raw_bytes.extend(v);
                if *t == 1 {
                    raw_bytes.push(0)
                }
            }
        }
    }
    raw_bytes.push(8)
}
fn strval(contents: &str) -> Data {
    Data::Raw(1, contents.as_bytes().into())
}
fn int(number: u32) -> Data {
    Data::Raw(2, number.to_le_bytes().into())
}
fn get<'a>(nodes: &'a [Node], contents: &str) -> Result<Option<&'a Data>> {
    let mut matches = nodes
        .iter()
        .filter(|node| node.key.eq_ignore_ascii_case(contents.as_bytes()));
    let next_result = matches.next();
    ensure!(matches.next().is_none(), "ambiguous {contents}");
    Ok(next_result.map(|item| &item.value))
}
fn put(nodes: &mut Vec<Node>, contents: &str, payload: Data) {
    if let Some(this_nodes) = nodes
        .iter_mut()
        .find(|node| node.key.eq_ignore_ascii_case(contents.as_bytes()))
    {
        this_nodes.value = payload
    } else {
        nodes.push(Node {
            key: contents.as_bytes().into(),
            value: payload,
        })
    }
}
pub struct VdfDoc {
    nodes: Vec<Node>,
}
impl VdfDoc {
    pub fn parse(mut raw_bytes: &[u8]) -> Result<Self> {
        ensure!(raw_bytes.len() <= MAX as usize);
        let nodes = object(&mut raw_bytes, 1, &mut 0)?;
        ensure!(
            raw_bytes.is_empty()
                && nodes.len() == 1
                && nodes[0].key.eq_ignore_ascii_case(b"shortcuts")
        );
        let Data::Object(entries) = &nodes[0].value else {
            bail!("shortcuts root")
        };
        let mut visited = BTreeSet::new();
        for e in entries {
            ensure!(
                matches!(e.value, Data::Object(_))
                    && visited.insert(std::str::from_utf8(&e.key)?.parse::<u32>()?)
            )
        }
        Ok(Self { nodes })
    }
    pub fn encode(&self) -> Vec<u8> {
        let mut v = vec![];
        write(&self.nodes, &mut v);
        v
    }
    fn upsert(&mut self, executable: &Path, grid: &Path, proton: bool) -> Result<u32> {
        ensure!(
            executable.is_absolute()
                && executable
                    .extension()
                    .and_then(|this_value| this_value.to_str())
                    .is_some_and(|this_value| this_value.eq_ignore_ascii_case("exe"))
        );
        let file_path = executable.to_str().context("path")?;
        ensure!(!file_path.contains(['"', '\0', '\n']));
        let quoted = format!("\"{file_path}\"");
        let begin = format!("\"{}\"", executable.parent().unwrap().display());
        let mut identifier = crc32fast::hash(format!("{quoted}{NAME}").as_bytes()) | 0x80000000;
        let Data::Object(entries) = &mut self.nodes[0].value else {
            unreachable!()
        };
        let mut located = None;
        let mut ids = BTreeSet::new();
        let mut keys = BTreeSet::new();
        for (index, record) in entries.iter().enumerate() {
            keys.insert(std::str::from_utf8(&record.key)?.parse::<u32>()?);
            let Data::Object(object) = &record.value else {
                unreachable!()
            };
            let app = match get(object, "appid")? {
                Some(Data::Raw(2, second)) => {
                    Some(u32::from_le_bytes(second.as_slice().try_into()?))
                }
                None => None,
                _ => bail!("appid type"),
            };
            if let Some(this_app) = app {
                ensure!(ids.insert(this_app), "duplicate Steam id")
            }
            let same = match get(object, "Exe")? {
                Some(Data::Raw(1, second)) => {
                    if cfg!(windows) {
                        second.eq_ignore_ascii_case(quoted.as_bytes())
                    } else {
                        second == quoted.as_bytes()
                    }
                }
                _ => false,
            };
            if same {
                ensure!(located.is_none(), "multiple entries");
                located = Some((index, app))
            } else {
                ensure!(
                    get(object, "AppName")? != Some(&strval(NAME)),
                    "old shortcut requires adoption"
                )
            }
        }
        let nodes = match located {
            Some((idx, first)) => {
                if let Some(first) = first {
                    identifier = first
                } else {
                    ensure!(!ids.contains(&identifier))
                }
                let Data::Object(object) = &mut entries[idx].value else {
                    unreachable!()
                };
                object
            }
            None => {
                ensure!(!ids.contains(&identifier), "appid collision");
                let lookup_key = (0u32..)
                    .find(|this_index| !keys.contains(this_index))
                    .unwrap();
                entries.push(Node {
                    key: lookup_key.to_string().into_bytes(),
                    value: Data::Object(vec![]),
                });
                let Data::Object(object) = &mut entries.last_mut().unwrap().value else {
                    unreachable!()
                };
                object
            }
        };
        let switch = if proton {
            "WAYLAND_DISPLAY= %command% --play"
        } else {
            "--play"
        };
        if let Some(previous) = get(nodes, "LaunchOptions")? {
            ensure!(
                *previous == strval(switch) || *previous == strval(""),
                "custom options require review"
            )
        }
        for (k, v) in [
            ("appid", int(identifier)),
            ("AppName", strval(NAME)),
            ("Exe", strval(&quoted)),
            ("StartDir", strval(&begin)),
            ("LaunchOptions", strval(switch)),
            ("AllowOverlay", int(1)),
            ("AllowDesktopConfig", int(1)),
            ("IsHidden", int(0)),
            (
                "icon",
                strval(
                    &grid
                        .join(format!("{identifier}_icon.png"))
                        .to_string_lossy(),
                ),
            ),
            ("tags", Data::Object(vec![])),
            ("LastPlayTime", int(0)),
            ("ShortcutPath", strval("")),
        ] {
            if get(nodes, k)?.is_none() || matches!(k, "LaunchOptions" | "StartDir" | "Exe") {
                put(nodes, k, v)
            }
        }
        Ok(identifier)
    }
}
pub fn accounts(root: &Path) -> Result<Vec<u32>> {
    let join_result = root.join("userdata");
    clean(&join_result)?;
    let mut v = vec![];
    for record in fs::read_dir(join_result)? {
        let this_record = record?;
        if this_record.file_type()?.is_dir()
            && let Ok(n) = this_record.file_name().to_string_lossy().parse::<u32>()
        {
            v.push(n)
        }
    }
    v.sort();
    Ok(v)
}
fn client() -> Vec<PathBuf> {
    let mut sys = sysinfo::System::new();
    sys.refresh_processes(sysinfo::ProcessesToUpdate::All, true);
    sys.processes()
        .values()
        .filter(|p| {
            matches!(
                p.name().to_string_lossy().to_lowercase().as_str(),
                "steam" | "steam.exe"
            )
        })
        .map(|item| item.exe().unwrap_or(Path::new("")).to_owned())
        .collect()
}
pub fn graceful_exit(root: &Path, consent: bool) -> Result<()> {
    let running = client();
    if running.is_empty() {
        return Ok(());
    }
    ensure!(consent, "Close Steam and continue");
    let executable = root
        .join(if cfg!(windows) { "steam.exe" } else { "steam" })
        .canonicalize()?;
    ensure!(
        running
            .iter()
            .any(|this_running| this_running.canonicalize().ok().as_ref() == Some(&executable))
    );
    Command::new(executable).arg("-shutdown").spawn()?;
    let begin = Instant::now();
    while !client().is_empty() {
        ensure!(begin.elapsed().as_secs() < 30, "Steam still running");
        thread::sleep(Duration::from_millis(500))
    }
    Ok(())
}
pub struct Install<'a> {
    pub steam: &'a Path,
    pub account: u32,
    pub exe: &'a Path,
    pub art: &'a [PathBuf],
    pub proton: bool,
}
pub fn installed(steam: &Path, account: u32, executable: &Path) -> Result<bool> {
    let document = VdfDoc::parse(&load(
        &steam.join(format!("userdata/{account}/config/shortcuts.vdf")),
    )?)?;
    let quoted = format!("\"{}\"", executable.display());
    if let Data::Object(entries) = &document.nodes[0].value {
        for record in entries {
            if let Data::Object(v) = &record.value
                && matches!(get(v,"Exe")?,Some(Data::Raw(1,b)) if b.eq_ignore_ascii_case(quoted.as_bytes()))
                && matches!(get(v,"LaunchOptions")?,Some(Data::Raw(1,b)) if b==b"--play")
            {
                return Ok(true);
            }
        }
    }
    Ok(false)
}
pub fn apply(chosen_plan: Install<'_>) -> Result<u32> {
    apply_with_consent(chosen_plan, false)
}
pub fn apply_with_consent(chosen_plan: Install<'_>, consent: bool) -> Result<u32> {
    graceful_exit(chosen_plan.steam, consent)?;
    ensure!(accounts(chosen_plan.steam)?.contains(&chosen_plan.account));
    apply_at(chosen_plan, ensure_closed)
}
fn ensure_closed() -> Result<()> {
    ensure!(client().is_empty(), "Steam reopened");
    Ok(())
}
const EMPTY: &[u8] = b"\0shortcuts\0\x08\x08";
fn load(file_path: &Path) -> Result<Vec<u8>> {
    clean(file_path)?;
    if file_path.try_exists()? {
        read(file_path, MAX)
    } else {
        Ok(EMPTY.into())
    }
}
#[derive(serde::Serialize, serde::Deserialize)]
struct Journal {
    id: u32,
    old: String,
    new: String,
    art: Map<String>,
}
fn recover(file_path: &Path, grid: &Path, journal: &Path) -> Result<()> {
    clean(journal)?;
    if !journal.try_exists()? {
        return Ok(());
    }
    let this_journal: Journal = parse(&read(journal, 8192)?)?;
    let hash = digest(&load(file_path)?);
    if hash == this_journal.old {
        for (_, suffix, _, _) in SLOTS {
            let name = format!("{}{suffix}.png", this_journal.id);
            if let Some(h) = this_journal.art.get(&name) {
                let target = grid.join(name);
                clean(&target)?;
                if target.try_exists()? && digest(&read(&target, 32 << 20)?) == *h {
                    fs::remove_file(target)?
                }
            }
        }
    } else {
        ensure!(hash == this_journal.new, "Steam changed during recovery")
    }
    fs::remove_file(journal)?;
    Ok(())
}
fn backup(folder: &Path, raw_bytes: &[u8]) -> Result<()> {
    let mut backups = vec![];
    for ent in fs::read_dir(folder)? {
        let this_ent = ent?;
        let name = this_ent.file_name();
        let name = name.to_string_lossy();
        if let Some(ts) = name
            .strip_prefix("shortcuts.vdf.velo-")
            .and_then(|value| value.strip_suffix(".bak"))
            .and_then(|value| value.parse::<u64>().ok())
            && this_ent.file_type()?.is_file()
        {
            backups.push((ts, this_ent.path()))
        }
    }
    backups.sort();
    let ts = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs().max(
        backups
            .last()
            .map_or(0, |this_backup| this_backup.0.saturating_add(1)),
    );
    let mut temporary = tempfile::NamedTempFile::new_in(folder)?;
    temporary.write_all(raw_bytes)?;
    temporary.as_file().sync_all()?;
    temporary.persist_noclobber(folder.join(format!("shortcuts.vdf.velo-{ts}.bak")))?;
    for (_, file_path) in backups.iter().rev().skip(2) {
        fs::remove_file(file_path)?
    }
    Ok(())
}
fn apply_at(chosen_plan: Install<'_>, lock_guard: impl Fn() -> Result<()>) -> Result<u32> {
    let current_state = state_dir()?
        .join("steam")
        .join(chosen_plan.account.to_string());
    apply_with_state(chosen_plan, lock_guard, &current_state)
}
fn apply_with_state(
    chosen_plan: Install<'_>,
    lock_guard: impl Fn() -> Result<()>,
    current_state: &Path,
) -> Result<u32> {
    let config = chosen_plan
        .steam
        .join("userdata")
        .join(chosen_plan.account.to_string())
        .join("config");
    let grid = config.join("grid");
    let join_result = config.join("shortcuts.vdf");
    let journal = current_state.join(".launcher-pending.json");
    clean(&grid)?;
    lock_guard()?;
    fs::create_dir_all(&grid)?;
    clean(current_state)?;
    fs::create_dir_all(current_state)?;
    let _lock = lock(current_state, ".launcher.lock")?;
    recover(&join_result, &grid, &journal)?;
    let load_result = load(&join_result)?;
    let mut document = VdfDoc::parse(&load_result)?;
    ensure!(document.encode() == load_result);
    let identifier = document.upsert(chosen_plan.exe, &grid, chosen_plan.proton)?;
    let following = document.encode();
    let mut round = VdfDoc::parse(&following)?;
    ensure!(
        round.upsert(chosen_plan.exe, &grid, chosen_plan.proton)? == identifier
            && round.encode() == following
    );
    let mut art = Map::new();
    for (name, suffix, w, h) in SLOTS {
        let file = format!("{identifier}{suffix}.png");
        let target = grid.join(&file);
        clean(&target)?;
        if target.try_exists()? {
            continue;
        }
        let raw_bytes = art::render(chosen_plan.art, name, w, h)?;
        ensure!(image::load_from_memory(&raw_bytes)?.width() == w);
        art.insert(file, raw_bytes);
    }
    if load_result == following && art.is_empty() {
        return Ok(identifier);
    }
    lock_guard()?;
    ensure!(load(&join_result)? == load_result, "external edit");
    if join_result.try_exists()? && following != load_result {
        backup(current_state, &load_result)?
    }
    let record = Journal {
        id: identifier,
        old: digest(&load_result),
        new: digest(&following),
        art: art.iter().map(|(k, v)| (k.clone(), digest(v))).collect(),
    };
    atomic(&journal, &canonical(&record)?)?;
    let result = (|| -> Result<()> {
        for (name, raw_bytes) in art {
            let target = grid.join(name);
            let mut scratch = tempfile::NamedTempFile::new_in(&grid)?;
            scratch.write_all(&raw_bytes)?;
            scratch.as_file().sync_all()?;
            scratch.persist_noclobber(target)?;
        }
        lock_guard()?;
        ensure!(load(&join_result)? == load_result);
        if following != load_result {
            atomic(&join_result, &following)?
        }
        ensure!(load(&join_result)? == following);
        atomic(
            &current_state.join(format!(".launcher-{identifier}.json")),
            &canonical(&record)?,
        )?;
        Ok(())
    })();
    if result.is_ok() {
        fs::remove_file(&journal)?
    } else {
        recover(&join_result, &grid, &journal)?
    }
    result?;
    Ok(identifier)
}
pub fn smoke_install(chosen_plan: Install<'_>) -> Result<u32> {
    ensure!(
        chosen_plan
            .steam
            .file_name()
            .is_some_and(|value| value == "fake-steam")
            && chosen_plan.account == 42
    );
    let current_state = chosen_plan.steam.join("test-state");
    apply_with_state(chosen_plan, ensure_closed, &current_state)
}
pub fn fixture(root: &Path) -> Result<u32> {
    ensure!(root.file_name().is_some_and(|value| value == "fake-steam"));
    clean(root)?;
    let executable = root.join("Ärt Pack/velo-launcher.exe");
    let config = root.join("userdata/42/config");
    let join_result = config.join("shortcuts.vdf");
    clean(&join_result)?;
    fs::create_dir_all(&config)?;
    let run = || {
        apply_with_state(
            Install {
                steam: root,
                account: 42,
                exe: &executable,
                art: &[],
                proton: false,
            },
            || Ok(()),
            &root.join("test-state"),
        )
    };
    let identifier = run()?;
    let read_result = read(&join_result, MAX)?;
    ensure!(read_result.windows(7).any(|pair| pair == b"--play\0"));
    ensure!(run()? == identifier && read(&join_result, MAX)? == read_result);
    for (_, suffix, w, h) in SLOTS {
        let join_result = config.join(format!("grid/{identifier}{suffix}.png"));
        ensure!(image::image_dimensions(join_result)? == (w, h))
    }
    Ok(identifier)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn supports_renamed_launcher_exe() {
        let mut parse_result = VdfDoc::parse(EMPTY).unwrap();
        let current_folder_result = std::env::current_dir().unwrap();
        let executable = current_folder_result.join("Play GTA VI.exe");
        let identifier = parse_result
            .upsert(&executable, &current_folder_result, false)
            .unwrap();
        assert!(identifier & 0x80000000 != 0);
    }
    #[test]
    fn five_slots() {
        let tempdir_result = tempfile::tempdir().unwrap();
        fixture(&tempdir_result.path().join("fake-steam")).unwrap();
    }
    #[test]
    fn raw_roundtrip() {
        let mut b = EMPTY[..11].to_vec();
        b.extend_from_slice(b"\x000\0");
        for item in [1, 2, 3, 4, 6, 7] {
            b.extend([item, b'x', 0]);
            b.extend(vec![255; if item == 7 { 8 } else { 4 }]);
            if item == 1 {
                b.push(0)
            }
        }
        b.extend([8, 8, 8]);
        assert_eq!(VdfDoc::parse(&b).unwrap().encode(), b);
        for index in 0..b.len() {
            assert!(VdfDoc::parse(&b[..index]).is_err())
        }
        b[14] = 5;
        assert!(VdfDoc::parse(&b).is_err())
    }
    #[test]
    fn refuse() {
        let tempdir_result = tempfile::tempdir().unwrap();
        assert!(
            apply_at(
                Install {
                    steam: tempdir_result.path(),
                    account: 7,
                    exe: tempdir_result.path(),
                    art: &[],
                    proton: false
                },
                || bail!("Steam running")
            )
            .is_err()
        );
        assert!(!tempdir_result.path().join("userdata").exists())
    }
    #[test]
    fn id_and_preservation() {
        let mut parse_result = VdfDoc::parse(EMPTY).unwrap();
        let current_folder_result = std::env::current_dir().unwrap();
        let executable = current_folder_result.join("Ä A/velo-launcher.exe");
        let identifier = parse_result
            .upsert(&executable, &current_folder_result, false)
            .unwrap();
        assert_eq!(
            identifier,
            crc32fast::hash(format!("\"{}\"{NAME}", executable.display()).as_bytes()) | 0x80000000
        );
        let Data::Object(object) = &mut parse_result.nodes[0].value else {
            panic!()
        };
        let Data::Object(this_object) = &mut object[0].value else {
            panic!()
        };
        put(this_object, "AppName", strval("mine"));
        put(this_object, "appid", int(42));
        put(this_object, "unknown", int(33));
        let encode_result = parse_result.encode();
        assert_eq!(
            parse_result
                .upsert(&executable, &current_folder_result, false)
                .unwrap(),
            42
        );
        assert_eq!(encode_result, parse_result.encode())
    }
    #[test]
    fn user_art_and_backup() {
        let tempdir_result = tempfile::tempdir().unwrap();
        let root = tempdir_result.path();
        let config = root.join("userdata/42/config");
        let grid = config.join("grid");
        fs::create_dir_all(&grid).unwrap();
        let executable = root.join("velo-launcher.exe");
        let identifier = VdfDoc::parse(EMPTY)
            .unwrap()
            .upsert(&executable, &grid, false)
            .unwrap();
        let file = grid.join(format!("{identifier}_icon.png"));
        fs::write(&file, "custom").unwrap();
        let vdf = config.join("shortcuts.vdf");
        fs::write(&vdf, EMPTY).unwrap();
        let chosen_plan = || Install {
            steam: root,
            exe: &executable,
            account: 42,
            art: &[],
            proton: false,
        };
        let private = root.join("state");
        fs::write(config.join("shortcuts.vdf.bak"), "mine").unwrap();
        let apply_at = |chosen_plan, lock_guard: &dyn Fn() -> Result<()>| {
            apply_with_state(chosen_plan, lock_guard, &private)
        };
        let mut_count = std::cell::Cell::new(0);
        assert!(
            apply_at(chosen_plan(), &|| {
                mut_count.set(mut_count.get() + 1);
                ensure!(mut_count.get() < 3, "Steam reopened");
                Ok(())
            })
            .is_err()
        );
        assert_eq!(fs::read(&vdf).unwrap(), EMPTY);
        assert_eq!(fs::read_dir(&grid).unwrap().count(), 1);
        apply_at(chosen_plan(), &|| Ok(())).unwrap();
        assert_eq!(fs::read(config.join("shortcuts.vdf.bak")).unwrap(), b"mine");
        for index in 0..5 {
            backup(&private, &[index]).unwrap()
        }
        assert_eq!(
            fs::read_dir(&private)
                .unwrap()
                .flatten()
                .filter(|item| item.path().extension().is_some_and(|value| value == "bak"))
                .count(),
            3
        );
        let file_path = grid.join(format!("{identifier}p.png"));
        fs::remove_file(&file_path).unwrap();
        mut_count.set(0);
        assert!(
            apply_at(chosen_plan(), &|| {
                mut_count.set(mut_count.get() + 1);
                ensure!(mut_count.get() < 3);
                Ok(())
            })
            .is_err()
        );
        assert!(!file_path.exists());
        assert_eq!(fs::read_dir(&config).unwrap().count(), 3);
        assert_eq!(fs::read(&file).unwrap(), b"custom");
    }
}
