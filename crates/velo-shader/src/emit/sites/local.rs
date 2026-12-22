//! Entries of the sites table read from files on this computer (`VELO_SITES_LOCAL`): what the
//! site finder (`derive`, `VELO_SITES_WRITE`) wrote for a program of the user's own dump. A file
//! is the text of one table entry, as `sites/table/<hash>.rs` holds it and as the finder prints
//! it; nothing in it is code. An entry read here is held to everything a listed entry is: the
//! checker (`check_all`) proves it against the program before a walk is replaced, and a program
//! whose entry it refuses is translated with its walks.

use super::ACCEPT_FIRST_HIT_AND_END_SEARCH;
use super::CULL_BACK_FACING_TRIANGLES;
use super::CULL_FRONT_FACING_TRIANGLES;
use super::CULL_NON_OPAQUE;
use super::FORCE_NON_OPAQUE;
use super::FORCE_OPAQUE;
use super::HEAP_VIEW;
use super::MASK_SGPR;
use super::RAY_SGPR;
use super::SKIP_PROCEDURAL_PRIMITIVES;
use super::heap;
use super::mask_s;
use super::ray_s;
use super::{Body, Commit, Entry, Field, Meaning, Site, Tmin};
use std::env;
use std::fs;
use std::mem;
use std::path::Path;
use std::path::PathBuf;

/// Entries read from files at most (the table's places past the listed programs: a program's
/// place is an index other crates size arrays by, [`super::PROGRAMS`]).
pub(super) const MAX: usize = 64;

/// Whether only the files' entries are used (`VELO_SITES_LOCAL_ONLY=1`: the listed table set
/// aside, to try the finder's entries for programs the table lists).
pub(super) fn only() -> bool {
    env::var_os("VELO_SITES_LOCAL").is_some_and(|value| !value.is_empty())
        && env::var("VELO_SITES_LOCAL_ONLY").is_ok_and(|value| value.trim() == "1")
}

fn leak<T>(v: Vec<T>) -> &'static [T] {
    Box::leak(v.into_boxed_slice())
}

/// A number as an entry's text may write it: decimal or `0x`, with `_`; one of the names the
/// table's files use (the ray flags, `RAY_SGPR`, `MASK_SGPR`, `HEAP_VIEW`, `u32::MAX`, and
/// `heap(n)`, `mask_s(n)`, `ray_s(n)`);
/// `a << b`; and any of those joined by `|`.
fn number(contents: &str) -> Result<u64, String> {
    fn one(contents: &str) -> Result<u64, String> {
        let trim_result = contents.trim();
        if let Some((left, right)) = trim_result.split_once("<<") {
            return Ok(one(left)? << one(right)?);
        }
        // (the table's shorthands: a view at a heap slot, a mask or a ray part in a scalar)
        for (name, f) in [("heap", 0), ("mask_s", 1), ("ray_s", 2)] {
            if let Some(x) = trim_result
                .strip_prefix(name)
                .and_then(|x| x.strip_prefix('('))
                .and_then(|x| x.strip_suffix(')'))
            {
                let one_result = one(x)?;
                return Ok(match f {
                    1 => u64::from(mask_s(one_result as u8)),
                    2 => u64::from(ray_s(one_result as u8)),
                    _ => heap(one_result as usize) as u64,
                });
            }
        }
        Ok(match trim_result {
            "FORCE_OPAQUE" => u64::from(FORCE_OPAQUE),
            "FORCE_NON_OPAQUE" => u64::from(FORCE_NON_OPAQUE),
            "ACCEPT_FIRST_HIT_AND_END_SEARCH" => u64::from(ACCEPT_FIRST_HIT_AND_END_SEARCH),
            "CULL_BACK_FACING_TRIANGLES" => u64::from(CULL_BACK_FACING_TRIANGLES),
            "CULL_FRONT_FACING_TRIANGLES" => u64::from(CULL_FRONT_FACING_TRIANGLES),
            "CULL_NON_OPAQUE" => u64::from(CULL_NON_OPAQUE),
            "SKIP_PROCEDURAL_PRIMITIVES" => u64::from(SKIP_PROCEDURAL_PRIMITIVES),
            "RAY_SGPR" => u64::from(RAY_SGPR),
            "MASK_SGPR" => u64::from(MASK_SGPR),
            "HEAP_VIEW" => HEAP_VIEW as u64,
            "u32::MAX" => u64::from(u32::MAX),
            _ => {
                let replace_result = trim_result.replace('_', "");
                let r = match replace_result.strip_prefix("0x") {
                    Some(h) => u64::from_str_radix(h, 16),
                    None => replace_result.parse::<u64>(),
                };
                r.map_err(|_| format!("not a number: {contents:?}"))?
            }
        })
    }
    contents
        .split('|')
        .map(one)
        .try_fold(0, |everything, n| Ok(everything | n?))
}

/// The text as one field a line: comments taken away, and a field written over several lines
/// (a list an item a line, flags joined by `|`) put on one. A field ends at the `,` that
/// closes it; the lines that open or close an entry, a site or a body stand alone.
fn lines_of(contents: &str) -> Vec<String> {
    let mut texts: Vec<String> = Vec::new();
    let mut retained = String::new();
    for raw_value in contents.lines() {
        let line = raw_value.split("//").next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        let alone = matches!(
            line,
            "Entry {" | "Site {" | "sites: &[" | "body: Some(Body {" | "&["
        ) || line.starts_with('}')
            || line.starts_with(']');
        if retained.is_empty() && alone {
            texts.push(line.to_string());
            continue;
        }
        if !retained.is_empty() {
            retained.push(' ');
        }
        retained.push_str(line);
        let depth = retained.chars().fold(0i32, |d, c| match c {
            '(' | '[' | '{' => d + 1,
            ')' | ']' | '}' => d - 1,
            _ => d,
        });
        if depth <= 0 && retained.ends_with(',') {
            texts.push(mem::take(&mut retained));
        }
    }
    if !retained.is_empty() {
        texts.push(retained);
    }
    texts
}

/// `&[a, b]` or `[a, b]`: its numbers.
fn list(contents: &str) -> Result<Vec<u64>, String> {
    let nested = contents
        .trim()
        .trim_start_matches('&')
        .strip_prefix('[')
        .and_then(|x| x.strip_suffix(']'))
        .ok_or_else(|| format!("not a list: {contents:?}"))?;
    nested
        .split(',')
        .map(str::trim)
        .filter(|item| !item.is_empty())
        .map(number)
        .collect()
}

/// `&[(a, X), (b, Y(k))]`: each pair's two parts as text.
fn pairs(contents: &str) -> Result<Vec<(String, String)>, String> {
    let nested = contents
        .trim()
        .trim_start_matches('&')
        .strip_prefix('[')
        .and_then(|x| x.strip_suffix(']'))
        .ok_or_else(|| format!("not a list: {contents:?}"))?;
    let mut output = Vec::new();
    let (mut depth, mut begin) = (0usize, 0usize);
    for (i, c) in nested.char_indices() {
        match c {
            '(' => {
                if depth == 0 {
                    begin = i + 1;
                }
                depth += 1;
            }
            ')' => {
                depth = depth
                    .checked_sub(1)
                    .ok_or_else(|| format!("a stray ')' in {contents:?}"))?;
                if depth == 0 {
                    let (left, right) = nested[begin..i]
                        .split_once(',')
                        .ok_or_else(|| format!("not a pair: {:?}", &nested[begin..i]))?;
                    output.push((left.trim().to_string(), right.trim().to_string()));
                }
            }
            _ => {}
        }
    }
    if depth != 0 {
        return Err(format!("an open '(' in {contents:?}"));
    }
    Ok(output)
}

fn meaning(contents: &str) -> Result<Meaning, String> {
    Ok(match contents.trim_start_matches("Meaning::") {
        "Hit" => Meaning::Hit,
        "Instance" => Meaning::Instance,
        "Zero" => Meaning::Zero,
        "CommittedTOrEntry" => Meaning::CommittedTOrEntry,
        "T" => Meaning::T,
        "HitKind" => Meaning::HitKind,
        "Facing" => Meaning::Facing,
        "BaryI" => Meaning::BaryI,
        "BaryJ" => Meaning::BaryJ,
        "Offset" => Meaning::Offset,
        "Stack" => Meaning::Stack,
        another => return Err(format!("no such meaning: {another:?}")),
    })
}

fn field(contents: &str) -> Result<Field, String> {
    let call_result = contents.trim_start_matches("Field::");
    let (name, k) = match call_result.split_once('(') {
        Some((n, remainder)) => (n, Some(number(remainder.trim_end_matches(')'))? as u8)),
        None => (call_result, None),
    };
    Ok(match (name, k) {
        ("InstanceId", None) => Field::InstanceId,
        ("Contribution", None) => Field::Contribution,
        ("Base", None) => Field::Base,
        ("InstanceIndex", None) => Field::InstanceIndex,
        ("Geometry", None) => Field::Geometry,
        ("Primitive", None) => Field::Primitive,
        ("TriangleOrder", None) => Field::TriangleOrder,
        ("Scale", None) => Field::Scale,
        ("ObjectToWorld", Some(k)) => Field::ObjectToWorld(k),
        ("TriangleVertex", Some(k)) => Field::TriangleVertex(k),
        _ => return Err(format!("no such field: {contents:?}")),
    })
}

fn meanings(contents: &str) -> Result<&'static [(u8, Meaning)], String> {
    Ok(leak(
        pairs(contents)?
            .iter()
            .map(|(r, m)| Ok((number(r)? as u8, meaning(m)?)))
            .collect::<Result<Vec<_>, String>>()?,
    ))
}

fn fields(contents: &str) -> Result<&'static [(usize, Field)], String> {
    Ok(leak(
        pairs(contents)?
            .iter()
            .map(|(o, f)| Ok((number(o)? as usize, field(f)?)))
            .collect::<Result<Vec<_>, String>>()?,
    ))
}

fn option(contents: &str) -> Result<Option<u64>, String> {
    match contents.trim() {
        "None" => Ok(None),
        t => t
            .strip_prefix("Some(")
            .and_then(|x| x.strip_suffix(')'))
            .ok_or_else(|| format!("not an option: {contents:?}"))
            .and_then(number)
            .map(Some),
    }
}

fn inside<'a>(contents: &'a str, open: &str, close: &str) -> Result<&'a str, String> {
    contents
        .trim()
        .strip_prefix(open)
        .and_then(|x| x.strip_suffix(close))
        .ok_or_else(|| format!("expected {open}..{close}: {contents:?}"))
}

/// One entry from its text.
pub(super) fn parse(contents: &str) -> Result<Entry, String> {
    let mut digest = None;
    let (mut unread, mut own_lanes, mut unrolled) = (None, None, None);
    let mut sites: Vec<Site> = Vec::new();
    // The site being read: its fields by name, and its body's.
    let mut site: Option<Vec<(String, String)>> = None;
    let mut content: Option<Vec<(String, String)>> = None;
    let mut done_body: Option<Option<Body>> = None;
    let get = |m: &[(String, String)], text: &str| {
        m.iter()
            .find(|item| item.0 == text)
            .map(|item| item.1.clone())
            .ok_or_else(|| format!("no {text}"))
    };
    for text_line in lines_of(contents) {
        let text_line = text_line.as_str();
        match text_line {
            "Entry {" | "sites: &[" | "]," | "}" => continue,
            "Site {" => {
                site = Some(Vec::new());
                done_body = None;
                continue;
            }
            "body: None," if site.is_some() => {
                done_body = Some(None);
                continue;
            }
            "body: Some(Body {" if site.is_some() => {
                content = Some(Vec::new());
                continue;
            }
            "})," if content.is_some() => {
                let b = content.take().unwrap_or_default();
                let commit = get(&b, "commit")?;
                let commit = match (
                    inside(&commit, "Commit::Eq(", ")"),
                    inside(&commit, "Commit::Ne(", ")"),
                ) {
                    (Ok(v), _) => Commit::Eq(number(v)? as u32),
                    (_, Ok(v)) => Commit::Ne(number(v)? as u32),
                    _ => return Err(format!("not a commit: {commit:?}")),
                };
                done_body = Some(Some(Body {
                    c: number(&get(&b, "c")?)? as usize,
                    j: number(&get(&b, "j")?)? as usize,
                    decision: number(&get(&b, "decision")?)? as u8,
                    commit,
                    candidates: meanings(&get(&b, "candidates")?)?,
                    loads: fields(&get(&b, "loads")?)?,
                    scalars: meanings(&get(&b, "scalars")?)?,
                }));
                continue;
            }
            "}," if site.is_some() => {
                let this_site = site.take().unwrap_or_default();
                let ray: [u16; 7] = list(&get(&this_site, "ray")?)?
                    .iter()
                    .map(|&r| r as u16)
                    .collect::<Vec<_>>()
                    .try_into()
                    .map_err(|_| "a ray is seven registers".to_string())?;
                let tmin = get(&this_site, "tmin")?;
                let tmin = if let Ok(c) = inside(&tmin, "Tmin::Const(", ")") {
                    Tmin::Const(
                        c.trim()
                            .parse::<f32>()
                            .map_err(|_| format!("not a number: {c:?}"))?,
                    )
                } else {
                    let r = inside(&tmin, "Tmin::Reg {", "}")?;
                    let piece = |text: &str| {
                        r.split(',')
                            .find_map(|item| item.trim().strip_prefix(text))
                            .ok_or_else(|| format!("no {text} in {tmin:?}"))
                            .and_then(number)
                    };
                    Tmin::Reg {
                        reg: piece("reg:")? as u8,
                        test: piece("test:")? as usize,
                    }
                };
                sites.push(Site {
                    entry: number(&get(&this_site, "entry")?)? as usize,
                    exit: number(&get(&this_site, "exit")?)? as usize,
                    test: number(&get(&this_site, "test")?)? as usize,
                    bottom: option(&get(&this_site, "bottom")?)?.map(|b| b as usize),
                    ray,
                    view: number(&get(&this_site, "view")?)? as usize,
                    roots: leak(
                        list(&get(&this_site, "roots")?)?
                            .iter()
                            .map(|&r| r as usize)
                            .collect(),
                    ),
                    flags: number(&get(&this_site, "flags")?)? as u32,
                    lane_flags: option(&get(&this_site, "lane_flags")?)?.map(|r| r as u8),
                    mask: number(&get(&this_site, "mask")?)? as u32,
                    tmin,
                    outputs: meanings(&get(&this_site, "outputs")?)?,
                    loads: fields(&get(&this_site, "loads")?)?,
                    body: done_body.take().ok_or("a site without its body line")?,
                    group: leak(
                        list(&get(&this_site, "group")?)?
                            .iter()
                            .map(|&g| g as usize)
                            .collect(),
                    ),
                });
                continue;
            }
            "}," => continue,
            _ => {}
        }
        let (lookup_key, value) = text_line
            .split_once(':')
            .ok_or_else(|| format!("not a field: {text_line:?}"))?;
        let value = value.trim().trim_end_matches(',').trim().to_string();
        if let Some(b) = content.as_mut() {
            b.push((lookup_key.to_string(), value));
        } else if let Some(this_site) = site.as_mut() {
            this_site.push((lookup_key.to_string(), value));
        } else {
            match lookup_key {
                "hash" => digest = Some(number(&value)?),
                "unread" => unread = Some(leak(list(&value)?.iter().map(|&r| r as u8).collect())),
                "own_lanes" => {
                    own_lanes = Some(leak(
                        list(&value)?.iter().map(|&item| item as usize).collect(),
                    ))
                }
                "unrolled" => {
                    unrolled = Some(leak(
                        list(&value)?.iter().map(|&item| item as usize).collect(),
                    ))
                }
                other => return Err(format!("no such field of an entry: {other:?}")),
            }
        }
    }
    if site.is_some() || content.is_some() {
        return Err("the text ends inside a site".into());
    }
    if sites.is_empty() {
        return Err("no sites".into());
    }
    for (index, this_site) in sites.iter().enumerate() {
        if this_site
            .group
            .iter()
            .any(|&g| g >= sites.len() || g == index)
        {
            return Err(format!(
                "site {index}: a group names a site that is not another of the entry's"
            ));
        }
    }
    Ok(Entry {
        hash: digest.ok_or("no hash")?,
        unread: unread.ok_or("no unread")?,
        own_lanes: own_lanes.ok_or("no own_lanes")?,
        unrolled: unrolled.ok_or("no unrolled")?,
        sites: leak(sites),
    })
}

/// The entries of the files in `VELO_SITES_LOCAL` (`<16 hex digits>.sites`, the program's hash),
/// in the order of their hashes: at most [`MAX`], none for a program `listed` already.
pub(super) fn load(listed: &dyn Fn(u64) -> bool) -> Vec<Entry> {
    let Some(dir) = env::var_os("VELO_SITES_LOCAL").filter(|item| !item.is_empty()) else {
        return Vec::new();
    };
    let Ok(read) = fs::read_dir(&dir) else {
        eprintln!(
            "RT-LOCAL: VELO_SITES_LOCAL: the folder {} cannot be read",
            Path::new(&dir).display()
        );
        return Vec::new();
    };
    let mut files: Vec<(u64, PathBuf)> = read
        .filter_map(Result::ok)
        .map(|item| item.path())
        .filter(|item| item.extension().is_some_and(|x| x == "sites"))
        .filter_map(|item| {
            let stem = item.file_stem()?.to_str()?.to_string();
            (stem.len() == 16)
                .then(|| u64::from_str_radix(&stem, 16).ok())
                .flatten()
                .map(|this_item| (this_item, item))
        })
        .collect();
    files.sort();
    let mut output: Vec<Entry> = Vec::new();
    for (h, file_path) in files {
        if listed(h) {
            eprintln!("RT-LOCAL {h:016x}: not read: the program is in the table");
            continue;
        }
        if output.len() == MAX {
            eprintln!("RT-LOCAL {h:016x}: not read: {MAX} entries from files already");
            continue;
        }
        match fs::read_to_string(&file_path)
            .map_err(|error| error.to_string())
            .and_then(|value| parse(&value))
        {
            Ok(e) if e.hash == h => {
                eprintln!(
                    "RT-LOCAL {h:016x}: {} sites read from {}",
                    e.sites.len(),
                    file_path.display()
                );
                output.push(e);
            }
            Ok(e) => eprintln!(
                "RT-LOCAL {h:016x}: not read: the file's entry is for {:016x}",
                e.hash
            ),
            Err(reason) => eprintln!("RT-LOCAL {h:016x}: not read: {reason}"),
        }
    }
    output
}

/// Writes an entry's text (the finder's, accepted by the checker) to `VELO_SITES_WRITE`, where
/// that names a folder: `<hash>.sites`.
pub(super) fn write(digest: u64, contents: &str, notes: &[String]) {
    let Some(folder) = env::var_os("VELO_SITES_WRITE").filter(|item| !item.is_empty()) else {
        return;
    };
    let folder = PathBuf::from(folder);
    let mut t = String::from(
        "// An entry of velo's sites table for one program, as the site finder read it from this\n// computer's own copy of the program (VELO_SITES_DERIVE=1, VELO_SITES_WRITE). Data only; the\n// translator checks it against the program before it uses it (VELO_SITES_LOCAL).\n",
    );
    for note in notes {
        t.push_str("// ");
        t.push_str(note);
        t.push('\n');
    }
    t.push_str(contents.trim_end().trim_end_matches(','));
    t.push('\n');
    let file_path = folder.join(format!("{digest:016x}.sites"));
    if let Err(error) = fs::create_dir_all(&folder).and_then(|()| fs::write(&file_path, t)) {
        eprintln!(
            "RT-LOCAL {digest:016x}: not written to {}: {error}",
            file_path.display()
        );
    }
    // (an earlier run's refusal no longer stands)
    let _ = fs::remove_file(folder.join(format!("{digest:016x}.refused.txt")));
}

/// Where the finder's entry for a program is not accepted: why, to `<hash>.refused.txt` in
/// `VELO_SITES_WRITE` (the program is then translated with its walks; an entry an earlier run
/// wrote for it is taken away, since this run's finder no longer stands behind it).
pub(super) fn refused(digest: u64, reason: &[String]) {
    let Some(folder) = env::var_os("VELO_SITES_WRITE").filter(|item| !item.is_empty()) else {
        return;
    };
    let folder = PathBuf::from(folder);
    let mut t = format!(
        "The site finder's entry for program {digest:016x} was not accepted, so no entry was written and the\nprogram keeps its own traversal (translated with its walks).\n\n"
    );
    for item in reason {
        t.push_str(item);
        t.push('\n');
    }
    let _ = fs::create_dir_all(&folder)
        .and_then(|()| fs::write(folder.join(format!("{digest:016x}.refused.txt")), t));
    let _ = fs::remove_file(folder.join(format!("{digest:016x}.sites")));
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every listed entry, written as the finder writes an entry and read back, is the entry.
    #[test]
    fn listed_entries_round_trip() {
        for item in super::super::LISTED {
            let contents = super::super::derive::rust(item);
            let back =
                parse(&contents).unwrap_or_else(|reason| panic!("{:016x}: {reason}", item.hash));
            assert_eq!(back.hash, item.hash);
            assert_eq!(
                (back.unread, back.own_lanes, back.unrolled),
                (item.unread, item.own_lanes, item.unrolled),
                "{:016x}",
                item.hash
            );
            assert_eq!(
                format!("{:?}", back.sites),
                format!("{:?}", item.sites),
                "{:016x}",
                item.hash
            );
        }
    }

    /// The table's own files (flag names, lists an item a line, comments) read as the entries
    /// they are: a file of the table and a file `VELO_SITES_LOCAL` reads are one format.
    #[test]
    fn the_tables_files_read_as_their_entries() {
        let folder = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/emit/sites/table");
        let mut read = 0;
        for file in std::fs::read_dir(&folder)
            .unwrap()
            .map(|this_folder| this_folder.unwrap().path())
        {
            let contents = std::fs::read_to_string(&file).unwrap();
            let back =
                parse(&contents).unwrap_or_else(|reason| panic!("{}: {reason}", file.display()));
            let this_listed = super::super::LISTED
                .iter()
                .find(|this_listed| this_listed.hash == back.hash)
                .unwrap_or_else(|| panic!("{}: not listed", file.display()));
            assert_eq!(
                (back.unread, back.own_lanes, back.unrolled),
                (
                    this_listed.unread,
                    this_listed.own_lanes,
                    this_listed.unrolled
                ),
                "{}",
                file.display()
            );
            assert_eq!(
                format!("{:?}", back.sites),
                format!("{:?}", this_listed.sites),
                "{}",
                file.display()
            );
            read += 1;
        }
        assert_eq!(read, super::super::LISTED.len());
    }

    /// A text that is not an entry is refused with a reason, not read in part.
    #[test]
    fn broken_text_is_refused() {
        let contents = super::super::derive::rust(&super::super::LISTED[0]);
        assert!(parse("").is_err());
        assert!(parse(&contents.replace("Meaning::Hit", "Meaning::Hot")).is_err());
        assert!(parse(&contents[..contents.len() / 2]).is_err());
        let without_flags: String = contents
            .lines()
            .filter(|text_line| !text_line.trim_start().starts_with("flags:"))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(parse(&without_flags).is_err());
    }
}
