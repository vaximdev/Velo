//! Compiles `locales/*.json` into the tables of `src/i18n.rs`, and fails on anything wrong in them.

#[path = "build/json.rs"]
mod json;

use std::collections::BTreeMap;
use std::fmt;
use std::fmt::Write;
use std::path::{Path, PathBuf};
use std::result;
use std::{env, fs};

use json::Value;

type Result<T> = result::Result<T, String>;

struct Locale {
    file: PathBuf,
    tag: String,
    name: String,
    aliases: Vec<String>,
    messages: BTreeMap<String, String>,
}

fn main() {
    if let Err(error) = compile(Path::new("../../locales")) {
        panic!("{error}");
    }
}

fn compile(folder: &Path) -> Result<()> {
    println!("cargo:rerun-if-changed={}", folder.display());
    let mut files = Vec::new();
    for record in fs::read_dir(folder).map_err(|error| at(folder, error))? {
        let file = record.map_err(|error| at(folder, error))?.path();
        if file
            .extension()
            .is_some_and(|extension| extension == "json")
        {
            println!("cargo:rerun-if-changed={}", file.display());
            files.push(file);
        }
    }
    files.sort();
    let locales = files
        .into_iter()
        .map(Locale::read)
        .collect::<Result<Vec<_>>>()?;
    let english = locales
        .iter()
        .position(|locale| locale.tag == "en")
        .ok_or("missing English catalog")?;
    for (index, locale) in locales.iter().enumerate() {
        locale
            .check(&locales[..index], &locales[english])
            .map_err(|error| at(&locale.file, error))?;
    }
    let path_buffer = PathBuf::from(env::var_os("OUT_DIR").ok_or("OUT_DIR is not set")?);
    let file = path_buffer.join("locales.rs");
    fs::write(&file, source(&locales, english)).map_err(|error| at(&file, error))
}

impl Locale {
    fn read(file: PathBuf) -> Result<Self> {
        let contents = fs::read_to_string(&file).map_err(|error| at(&file, error))?;
        Self::parse(&contents, file.clone()).map_err(|error| at(&file, error))
    }

    fn parse(contents: &str, file: PathBuf) -> Result<Self> {
        let (mut marker, mut name, mut aliases, mut messages) = (None, None, None, None);
        for (field, value) in json::parse(contents)?.table()? {
            match field.as_str() {
                "tag" => marker = Some(value.text()?),
                "name" => name = Some(value.text()?),
                "aliases" => aliases = Some(texts(value)?),
                "messages" => messages = Some(message_table(value)?),
                _ => return Err(format!("unknown top-level field {field:?}")),
            }
        }
        Ok(Self {
            file,
            tag: marker.ok_or("missing \"tag\"")?,
            name: name.ok_or("missing \"name\"")?,
            aliases: aliases.unwrap_or_default(),
            messages: messages.ok_or("missing \"messages\"")?,
        })
    }

    fn check(&self, earlier: &[Self], english: &Self) -> Result<()> {
        if self.tag.trim().is_empty() || self.name.trim().is_empty() {
            return Err("missing language tag or name".into());
        }
        if earlier
            .iter()
            .any(|another| another.tag.eq_ignore_ascii_case(&self.tag))
        {
            return Err(format!("duplicate language tag {:?}", self.tag));
        }
        for lookup_key in self.messages.keys() {
            if !is_message_key(lookup_key) {
                return Err(format!("invalid message key {lookup_key:?}"));
            }
            if !english.messages.contains_key(lookup_key) {
                return Err(format!("message key {lookup_key:?} has no English text"));
            }
        }
        Ok(())
    }
}

/// Two or more names joined by dots, in lower case, digits and underscores.
fn is_message_key(lookup_key: &str) -> bool {
    let is_name = |name: &str| {
        !name.is_empty()
            && name
                .bytes()
                .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'_'))
    };
    lookup_key.contains('.') && lookup_key.split('.').all(is_name)
}

fn texts(value: Value) -> Result<Vec<String>> {
    value.list()?.into_iter().map(Value::text).collect()
}

fn message_table(value: Value) -> Result<BTreeMap<String, String>> {
    let mut messages = BTreeMap::new();
    for (lookup_key, contents) in value.table()? {
        if messages.contains_key(&lookup_key) {
            return Err(format!("duplicate message key {lookup_key:?}"));
        }
        messages.insert(lookup_key, contents.text()?);
    }
    Ok(messages)
}

/// The Rust source that `src/i18n.rs` includes. The map has sorted the keys for its binary search.
fn source(locales: &[Locale], english: usize) -> String {
    let mut output =
        format!("const ENGLISH: usize = {english};\nstatic CATALOGS: &[Catalog] = &[\n");
    for locale in locales {
        let messages: Vec<_> = locale.messages.iter().collect();
        let _ = writeln!(
            output,
            "Catalog {{ tag: {:?}, name: {:?}, aliases: &{:?}, messages: &{messages:#?} }},",
            locale.tag, locale.name, locale.aliases
        );
    }
    output + "];\n"
}

fn at(file_path: &Path, error: impl fmt::Display) -> String {
    format!("{}: {error}", file_path.display())
}
