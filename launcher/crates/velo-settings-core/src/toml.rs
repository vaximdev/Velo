//! Lossless value and table handling for velo.toml, including legacy Notepad edits.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs::{self, OpenOptions};
use std::io::{self, Write as _};
use std::path::Path;
use std::process;
use std::sync::atomic::{AtomicU64, Ordering};

pub(crate) mod migration;
pub use migration::{MigrationReport, migrate_in_place};

#[derive(Clone, Debug, PartialEq)]
pub enum VeloValue {
    Bool(bool),
    Int(i64),
    Float(f64),
    Str(String),
    Array(Vec<VeloValue>),
    InlineTable(BTreeMap<String, VeloValue>),
    /// A local date, local time or date-time. Invalid literals serialize as strings.
    DateTime(String),
}

impl VeloValue {
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::Str(value) => Some(value),
            _ => None,
        }
    }

    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Self::Bool(value) => Some(*value),
            Self::Int(0) => Some(false),
            Self::Int(1) => Some(true),
            Self::Str(value) => parse_tolerant_bool(value),
            _ => None,
        }
    }

    pub fn scalar_text(&self) -> Option<String> {
        match self {
            Self::Bool(value) => Some(value.to_string()),
            Self::Int(value) => Some(value.to_string()),
            Self::Float(value) => Some(value.to_string()),
            Self::Str(value) => Some(value.clone()),
            _ => None,
        }
    }
}

impl From<&str> for VeloValue {
    fn from(value: &str) -> Self {
        Self::Str(value.into())
    }
}

pub fn parse_tolerant_bool(value: &str) -> Option<bool> {
    match value.trim().to_ascii_lowercase().as_str() {
        "true" | "on" | "1" | "yes" => Some(true),
        "false" | "off" | "0" | "no" => Some(false),
        _ => None,
    }
}

#[derive(Clone, Debug, PartialEq)]
enum Entry {
    Value(VeloValue),
    Table(Table),
    ArrayOfTables(Vec<Table>),
}

type Table = BTreeMap<String, Entry>;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct VeloDoc {
    root: Table,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParseIssue {
    pub line: usize,
    pub message: &'static str,
}

impl VeloDoc {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn parse(contents: &str) -> Self {
        Self::parse_with_issues(contents).0
    }

    /// Returns all recoverable records and identifies records that could not be parsed.
    pub fn parse_with_issues(contents: &str) -> (Self, Vec<ParseIssue>) {
        let mut input = Input::new(contents.strip_prefix('\u{feff}').unwrap_or(contents));
        let mut document = Self::new();
        let mut issues = Vec::new();
        let mut section = Vec::new();
        loop {
            input.trivia(true);
            if input.peek().is_none() {
                break;
            }
            let text_line = input.line;
            let result = if input.take("[") {
                let array = input.take("[");
                let header = input.key_path().and_then(|file_path| {
                    input
                        .take(if array { "]]" } else { "]" })
                        .then_some(file_path)
                });
                match header {
                    Some(file_path) if input.end_of_record() => {
                        section = file_path;
                        document.open_section(&section, array)
                    }
                    _ => {
                        section.clear();
                        Err("Invalid table header")
                    }
                }
            } else {
                match input.assignment(0) {
                    Some((file_path, value)) if input.end_of_record() => {
                        document.insert_value(&section, &file_path, value)
                    }
                    _ => Err("Invalid key or value"),
                }
            };
            if let Err(notice) = result {
                issues.push(ParseIssue {
                    line: text_line,
                    message: notice,
                });
                input.skip_line();
            }
        }
        (document, issues)
    }

    pub fn get(&self, section: &str, lookup_key: &str) -> Option<&VeloValue> {
        match read_section(&self.root, section)?.get(lookup_key)? {
            Entry::Value(value) => Some(value),
            _ => None,
        }
    }

    pub fn set(&mut self, section: &str, key: &str, value: impl Into<VeloValue>) {
        let file_path = section_path(section);
        if let Some(table) = open_table(&mut self.root, &file_path)
            && matches!(table.get(key), None | Some(Entry::Value(_)))
        {
            table.insert(key.into(), Entry::Value(value.into()));
        }
    }

    pub fn remove(&mut self, section: &str, key: &str) -> Option<VeloValue> {
        let table = if simple_section(section) {
            lookup_table_mut(
                &mut self.root,
                section.split('.').filter(|piece| !piece.is_empty()),
            )
        } else {
            lookup_table_mut(
                &mut self.root,
                section_path(section).iter().map(String::as_str),
            )
        }?;
        if !matches!(table.get(key), Some(Entry::Value(_))) {
            return None;
        }
        match table.remove(key)? {
            Entry::Value(value) => Some(value),
            _ => unreachable!("entry type checked before removal"),
        }
    }

    pub(crate) fn remove_empty_section(&mut self, section: &str) {
        let file_path = section_path(section);
        if let Some((key, ancestors)) = file_path.split_last()
            && let Some(parent) =
                lookup_table_mut(&mut self.root, ancestors.iter().map(String::as_str))
            && matches!(parent.get(key), Some(Entry::Table(table)) if table.is_empty())
        {
            parent.remove(key);
        }
    }

    pub fn section(&self, section: &str) -> impl Iterator<Item = (&str, &VeloValue)> {
        read_section(&self.root, section)
            .into_iter()
            .flatten()
            .filter_map(|(lookup_key, record)| match record {
                Entry::Value(value) => Some((lookup_key.as_str(), value)),
                _ => None,
            })
    }

    pub(crate) fn entries(&self) -> Vec<(Vec<String>, &str, &VeloValue)> {
        fn walk<'a>(
            table: &'a Table,
            file_path: &mut Vec<String>,
            entries: &mut Vec<(Vec<String>, &'a str, &'a VeloValue)>,
        ) {
            for (lookup_key, record) in table {
                match record {
                    Entry::Value(value) => entries.push((file_path.clone(), lookup_key, value)),
                    Entry::Table(child) => {
                        file_path.push(lookup_key.clone());
                        walk(child, file_path, entries);
                        file_path.pop();
                    }
                    Entry::ArrayOfTables(table_rows) => {
                        // Array headers are deliberately not eligible setting locations.
                        file_path.push(format!("[{lookup_key}]"));
                        for table_row in table_rows {
                            walk(table_row, file_path, entries);
                        }
                        file_path.pop();
                    }
                }
            }
        }
        let mut entries = Vec::new();
        walk(&self.root, &mut Vec::new(), &mut entries);
        entries
    }

    pub fn to_toml(&self) -> String {
        let mut output = String::new();
        let mut canonical = self.clone();
        migrate_in_place(&mut canonical);
        write_table(&canonical.root, &mut Vec::new(), &mut output);
        output
    }

    fn open_section(&mut self, file_path: &[String], array: bool) -> Result<(), &'static str> {
        if !array {
            return open_table(&mut self.root, file_path)
                .map(|_| ())
                .ok_or("Table conflicts with a value");
        }
        let (lookup_key, ancestors) = file_path.split_last().ok_or("Missing array table name")?;
        let table = open_table(&mut self.root, ancestors).ok_or("Table conflicts with a value")?;
        match table
            .entry(lookup_key.clone())
            .or_insert_with(|| Entry::ArrayOfTables(Vec::new()))
        {
            Entry::ArrayOfTables(table_rows) => {
                table_rows.push(Table::new());
                Ok(())
            }
            _ => Err("Array table conflicts with another entry"),
        }
    }

    fn insert_value(
        &mut self,
        section: &[String],
        file_path: &[String],
        value: VeloValue,
    ) -> Result<(), &'static str> {
        let (lookup_key, ancestors) = file_path.split_last().ok_or("Missing key")?;
        let table = open_table(&mut self.root, section).ok_or("Table conflicts with a value")?;
        let table = open_table(table, ancestors).ok_or("Dotted key conflicts with a value")?;
        match table.get(lookup_key) {
            Some(Entry::Value(_)) => {
                table.insert(lookup_key.clone(), Entry::Value(value));
                Err("Duplicate key (last value used)")
            }
            Some(_) => Err("Value conflicts with a table"),
            None => {
                table.insert(lookup_key.clone(), Entry::Value(value));
                Ok(())
            }
        }
    }
}

fn section_path(section: &str) -> Vec<String> {
    if section.is_empty() {
        return Vec::new();
    }
    let mut input = Input::new(section);
    input
        .key_path()
        .filter(|_| input.peek().is_none())
        .unwrap_or_else(|| vec![section.into()])
}

fn simple_section(section: &str) -> bool {
    section.is_empty()
        || section
            .split('.')
            .all(|piece| !piece.is_empty() && piece.bytes().all(bare))
}

fn read_section<'a>(table: &'a Table, section: &str) -> Option<&'a Table> {
    if simple_section(section) {
        lookup_table(table, section.split('.').filter(|piece| !piece.is_empty()))
    } else {
        lookup_table(table, section_path(section).iter().map(String::as_str))
    }
}

fn lookup_table<'a, 'b>(
    mut table: &'a Table,
    file_path: impl Iterator<Item = &'b str>,
) -> Option<&'a Table> {
    for lookup_key in file_path {
        table = match table.get(lookup_key)? {
            Entry::Table(child) => child,
            Entry::ArrayOfTables(table_rows) => table_rows.last()?,
            Entry::Value(_) => return None,
        };
    }
    Some(table)
}

fn lookup_table_mut<'a, 'b>(
    mut table: &'a mut Table,
    file_path: impl Iterator<Item = &'b str>,
) -> Option<&'a mut Table> {
    for lookup_key in file_path {
        table = match table.get_mut(lookup_key)? {
            Entry::Table(child) => child,
            Entry::ArrayOfTables(table_rows) => table_rows.last_mut()?,
            Entry::Value(_) => return None,
        };
    }
    Some(table)
}

fn open_table<'a>(mut table: &'a mut Table, file_path: &[String]) -> Option<&'a mut Table> {
    for lookup_key in file_path {
        table = match table
            .entry(lookup_key.clone())
            .or_insert_with(|| Entry::Table(Table::new()))
        {
            Entry::Table(child) => child,
            Entry::ArrayOfTables(table_rows) => table_rows.last_mut()?,
            Entry::Value(_) => return None,
        };
    }
    Some(table)
}

const MAX_DEPTH: usize = 64;

struct Input<'a> {
    rest: &'a str,
    line: usize,
}

impl<'a> Input<'a> {
    fn new(contents: &'a str) -> Self {
        Self {
            rest: contents,
            line: 1,
        }
    }

    fn peek(&self) -> Option<char> {
        self.rest.chars().next()
    }

    fn bump(&mut self) -> Option<char> {
        let character = self.peek()?;
        self.rest = &self.rest[character.len_utf8()..];
        self.line += usize::from(character == '\n');
        Some(character)
    }

    fn take(&mut self, prefix: &str) -> bool {
        if let Some(tail) = self.rest.strip_prefix(prefix) {
            self.rest = tail;
            self.line += prefix.bytes().filter(|&byte| byte == b'\n').count();
            true
        } else {
            false
        }
    }

    fn skip_line(&mut self) {
        while let Some(character) = self.bump() {
            if character == '\n' {
                break;
            }
        }
    }

    fn spaces(&mut self) {
        while matches!(self.peek(), Some(' ' | '\t' | '\r')) {
            self.bump();
        }
    }

    fn trivia(&mut self, multiline: bool) {
        loop {
            self.spaces();
            if multiline && matches!(self.peek(), Some('#' | ';')) {
                self.skip_line();
            } else if !multiline || !self.take("\n") {
                return;
            }
        }
    }

    fn end_of_record(&mut self) -> bool {
        self.spaces();
        matches!(self.peek(), None | Some('\n' | '#' | ';'))
    }

    fn key_path(&mut self) -> Option<Vec<String>> {
        let mut file_path = Vec::new();
        loop {
            self.spaces();
            let piece = if matches!(self.peek(), Some('"' | '\'')) {
                self.quoted(false)?
            } else {
                let length = self.rest.bytes().take_while(|byte| bare(*byte)).count();
                if length == 0 {
                    return None;
                }
                let (piece, remainder) = self.rest.split_at(length);
                self.rest = remainder;
                piece.to_owned()
            };
            file_path.push(piece);
            self.spaces();
            if !self.take(".") {
                return Some(file_path);
            }
            if file_path.len() >= MAX_DEPTH {
                return None;
            }
        }
    }

    fn quoted(&mut self, allow_multiline: bool) -> Option<String> {
        let delim = self.bump()?;
        let triple = if delim == '"' { "\"\"" } else { "''" };
        let multiline = allow_multiline && self.take(triple);
        if multiline && !self.take("\r\n") {
            self.take("\n");
        }
        let mut raw_value = String::new();
        loop {
            let ch = self.peek()?;
            if ch == '\n' && !multiline {
                return None;
            }
            self.bump();
            if ch == delim {
                if !multiline {
                    break;
                }
                if self.take(triple) {
                    for _ in 0..2 {
                        if self.peek() == Some(delim) {
                            raw_value.push(self.bump()?);
                        }
                    }
                    break;
                }
            } else if ch == '\\' && delim == '"' {
                // Keep escapes intact until the string's Windows path style is determined.
                raw_value.push(ch);
                if !multiline
                    && unescaped_windows_path(&raw_value)
                    && self.rest.strip_prefix('"').is_some_and(|tail| {
                        tail.trim_start_matches([' ', '\t', '\r'])
                            .chars()
                            .next()
                            .is_none_or(|ch| matches!(ch, '\n' | '#' | ';' | ',' | ']' | '}'))
                    })
                {
                    self.bump();
                    break;
                }
                if self.peek() == Some('\n') && !multiline {
                    return None;
                }
                raw_value.push(self.bump()?);
                continue;
            }
            raw_value.push(ch);
        }
        if delim == '\'' {
            return Some(raw_value.replace("\r\n", "\n"));
        }
        Some(decode_string(&raw_value, multiline))
    }

    fn assignment(&mut self, depth: usize) -> Option<(Vec<String>, VeloValue)> {
        let lookup_key = self.key_path()?;
        self.take("=").then_some(())?;
        self.spaces();
        Some((lookup_key, self.value(depth)?))
    }

    fn value(&mut self, depth: usize) -> Option<VeloValue> {
        if depth >= MAX_DEPTH {
            return None;
        }
        match self.peek()? {
            '"' | '\'' => self.quoted(true).map(VeloValue::Str),
            '[' => self.array(depth + 1),
            '{' => self.inline_table(depth + 1),
            _ => {
                let finish = self
                    .rest
                    .find([',', ']', '}', '#', ';', '\n'])
                    .unwrap_or(self.rest.len());
                let (literal, remainder) = self.rest.split_at(finish);
                self.rest = remainder;
                let literal = literal.trim();
                if literal.is_empty() {
                    return None;
                }
                Some(scalar(literal))
            }
        }
    }

    fn array(&mut self, depth: usize) -> Option<VeloValue> {
        self.take("[");
        let mut values = Vec::new();
        loop {
            self.trivia(true);
            if self.take("]") {
                break;
            }
            values.push(self.value(depth)?);
            self.trivia(true);
            if self.take("]") {
                break;
            }
            self.take(",").then_some(())?;
        }
        Some(VeloValue::Array(values))
    }

    fn inline_table(&mut self, depth: usize) -> Option<VeloValue> {
        self.take("{");
        let mut fields = BTreeMap::new();
        loop {
            self.spaces();
            if self.take("}") {
                break;
            }
            let (file_path, value) = self.assignment(depth)?;
            insert_inline(&mut fields, &file_path, value)?;
            self.spaces();
            if self.take("}") {
                break;
            }
            self.take(",").then_some(())?;
        }
        Some(VeloValue::InlineTable(fields))
    }
}

fn insert_inline(
    fields: &mut BTreeMap<String, VeloValue>,
    file_path: &[String],
    value: VeloValue,
) -> Option<()> {
    let (lookup_key, ancestors) = file_path.split_last()?;
    let mut fields = fields;
    for lookup_key in ancestors {
        match fields
            .entry(lookup_key.clone())
            .or_insert_with(|| VeloValue::InlineTable(BTreeMap::new()))
        {
            VeloValue::InlineTable(child) => fields = child,
            _ => return None,
        }
    }
    fields.insert(lookup_key.clone(), value);
    Some(())
}

fn unescaped_windows_path(contents: &str) -> bool {
    let drive = contents
        .as_bytes()
        .get(0..3)
        .is_some_and(|begin| begin[0].is_ascii_alphabetic() && begin[1..] == *b":\\");
    let unc = contents
        .strip_prefix("\\\\")
        .and_then(|raw_value| raw_value.split_once('\\'))
        .is_some_and(|(host, share)| {
            !host.is_empty()
                && host.bytes().all(|byte| bare(byte) || byte == b'.')
                && !share.starts_with(['\\', '"'])
                && !share.is_empty()
        });
    (drive
        && !contents
            .as_bytes()
            .get(3)
            .is_some_and(|&byte| byte == b'\\'))
        || unc
}

fn decode_string(contents: &str, multiline: bool) -> String {
    if unescaped_windows_path(contents) {
        return contents.to_owned();
    }

    let mut decoded = String::new();
    let mut chars = contents.chars().peekable();
    while let Some(character) = chars.next() {
        match character {
            '\r' if chars.peek() == Some(&'\n') => {}
            '\\' => match chars.next() {
                Some('n') => decoded.push('\n'),
                Some('r') => decoded.push('\r'),
                Some('t') => decoded.push('\t'),
                Some('b') => decoded.push('\u{8}'),
                Some('f') => decoded.push('\u{c}'),
                Some('"') => decoded.push('"'),
                Some('\\') => decoded.push('\\'),
                Some(escape @ ('u' | 'U')) => {
                    let total = if escape == 'u' { 4 } else { 8 };
                    let option: String = chars.clone().take(total).collect();
                    if option.len() == total
                        && option.bytes().all(|byte| byte.is_ascii_hexdigit())
                        && let Ok(number) = u32::from_str_radix(&option, 16)
                        && let Some(value) = char::from_u32(number)
                    {
                        for _ in 0..total {
                            chars.next();
                        }
                        decoded.push(value);
                    } else {
                        decoded.push('\\');
                        decoded.push(escape);
                    }
                }
                Some(space @ (' ' | '\t' | '\r' | '\n')) if multiline => {
                    let mut tail = chars.clone();
                    while matches!(tail.peek(), Some(' ' | '\t' | '\r')) {
                        tail.next();
                    }
                    if space == '\n' || tail.peek() == Some(&'\n') {
                        while chars
                            .peek()
                            .is_some_and(|following| following.is_ascii_whitespace())
                        {
                            chars.next();
                        }
                    } else {
                        decoded.push('\\');
                        decoded.push(space);
                    }
                }
                Some(another) => {
                    decoded.push('\\');
                    decoded.push(another);
                }
                None => decoded.push('\\'),
            },
            _ => decoded.push(character),
        }
    }
    decoded
}

fn scalar(literal: &str) -> VeloValue {
    match literal {
        "true" => return VeloValue::Bool(true),
        "false" => return VeloValue::Bool(false),
        "nan" | "+nan" | "-nan" => return VeloValue::Float(f64::NAN),
        "inf" | "+inf" => return VeloValue::Float(f64::INFINITY),
        "-inf" => return VeloValue::Float(f64::NEG_INFINITY),
        _ => {}
    }
    if datetime(literal) {
        return VeloValue::DateTime(literal.into());
    }
    if let Some(number) = number(literal) {
        return number;
    }
    VeloValue::Str(literal.into())
}

fn number(literal: &str) -> Option<VeloValue> {
    for (prefix, base) in [("0x", 16), ("0o", 8), ("0b", 2)] {
        if let Some(digits) = literal.strip_prefix(prefix) {
            let valid = |character: u8| char::from(character).is_digit(base);
            if digits.is_empty() || !separators(digits, valid) {
                return None;
            }
            return i64::from_str_radix(&digits.replace('_', ""), base)
                .ok()
                .map(VeloValue::Int);
        }
    }
    if !separators(literal, |character| character.is_ascii_digit()) {
        return None;
    }
    let number = literal.replace('_', "");
    let unsigned = number.trim_start_matches(['+', '-']);
    if unsigned.starts_with('0') && unsigned.as_bytes().get(1).is_some_and(u8::is_ascii_digit) {
        return None;
    }
    if let Ok(integer) = number.parse() {
        return Some(VeloValue::Int(integer));
    }
    let has_float_marker = number.contains(['.', 'e', 'E']);
    if !has_float_marker {
        return None;
    }
    if let Some((earlier, later)) = number.split_once('.')
        && (!earlier.as_bytes().last().is_some_and(u8::is_ascii_digit)
            || !later.as_bytes().first().is_some_and(u8::is_ascii_digit))
    {
        return None;
    }
    number
        .parse::<f64>()
        .ok()
        .filter(|value| value.is_finite())
        .map(VeloValue::Float)
}

fn separators(contents: &str, digit: impl Fn(u8) -> bool) -> bool {
    let raw_bytes = contents.as_bytes();
    raw_bytes.iter().enumerate().all(|(index, &byte)| {
        byte != b'_'
            || (index > 0
                && index + 1 < raw_bytes.len()
                && digit(raw_bytes[index - 1])
                && digit(raw_bytes[index + 1]))
    })
}

fn datetime(contents: &str) -> bool {
    let bytes = contents.as_bytes();
    let digits = |piece: &[u8]| piece.iter().all(u8::is_ascii_digit);
    let two = |piece: &[u8]| u32::from(piece[0] - b'0') * 10 + u32::from(piece[1] - b'0');
    let clock = |piece: &[u8]| {
        piece.len() == 8
            && piece[2] == b':'
            && piece[5] == b':'
            && digits(&piece[..2])
            && digits(&piece[3..5])
            && digits(&piece[6..])
            && two(&piece[..2]) <= 23
            && two(&piece[3..5]) <= 59
            && two(&piece[6..]) <= 60
    };

    let mut tail = bytes;
    let date = bytes.len() >= 10
        && bytes[4] == b'-'
        && bytes[7] == b'-'
        && digits(&bytes[..4])
        && digits(&bytes[5..7])
        && digits(&bytes[8..10]);
    if date {
        let year = two(&bytes[..2]) * 100 + two(&bytes[2..4]);
        let month = two(&bytes[5..7]);
        let day = two(&bytes[8..10]);
        let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
        let maximum_day = match month {
            1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
            4 | 6 | 9 | 11 => 30,
            2 => {
                if leap {
                    29
                } else {
                    28
                }
            }
            _ => return false,
        };
        if day == 0 || day > maximum_day {
            return false;
        }
        if bytes.len() == 10 {
            return true;
        }
        if !matches!(bytes[10], b'T' | b't' | b' ') {
            return false;
        }
        tail = &bytes[11..];
    }
    if !tail.get(..8).is_some_and(clock) {
        return false;
    }
    tail = &tail[8..];
    if let Some(fraction) = tail.strip_prefix(b".") {
        let total = fraction
            .iter()
            .take_while(|digit| digit.is_ascii_digit())
            .count();
        if total == 0 {
            return false;
        }
        tail = &fraction[total..];
    }
    tail.is_empty()
        || (date
            && (matches!(tail, b"Z" | b"z")
                || (tail.len() == 6
                    && matches!(tail[0], b'+' | b'-')
                    && tail[3] == b':'
                    && digits(&tail[1..3])
                    && digits(&tail[4..6])
                    && two(&tail[1..3]) <= 23
                    && two(&tail[4..6]) <= 59)))
}

const SECTION_ORDER: &[&str] = &[
    "meta",
    "display",
    "graphics",
    "controls",
    "addons",
    "ui",
    "achievements",
    "updates",
    "raw_block",
    "overrides",
];

fn write_table(table: &Table, file_path: &mut Vec<String>, contents: &mut String) {
    for (lookup_key, record) in table {
        if let Entry::Value(value) = record {
            write_key(contents, lookup_key);
            contents.push_str(" = ");
            write_value(contents, value);
            contents.push('\n');
        }
    }
    let mut children: Vec<_> = table
        .iter()
        .filter(|(_, entry)| !matches!(entry, Entry::Value(_)))
        .collect();
    if file_path.is_empty() {
        children.sort_by_key(|(name, _)| {
            SECTION_ORDER
                .iter()
                .position(|section| section == name)
                .unwrap_or(SECTION_ORDER.len())
        });
    }
    for (lookup_key, record) in children {
        file_path.push(lookup_key.clone());
        match record {
            Entry::Table(child) => {
                write_header(contents, file_path, false);
                write_table(child, file_path, contents);
            }
            Entry::ArrayOfTables(table_rows) => {
                for table_row in table_rows {
                    write_header(contents, file_path, true);
                    write_table(table_row, file_path, contents);
                }
            }
            Entry::Value(_) => unreachable!("value entries already written"),
        }
        file_path.pop();
    }
}

fn write_header(contents: &mut String, file_path: &[String], array: bool) {
    if !contents.is_empty() {
        contents.push('\n');
    }
    contents.push_str(if array { "[[" } else { "[" });
    for (index, lookup_key) in file_path.iter().enumerate() {
        if index > 0 {
            contents.push('.');
        }
        write_key(contents, lookup_key);
    }
    contents.push_str(if array { "]]\n" } else { "]\n" });
}

fn bare(character: u8) -> bool {
    character.is_ascii_alphanumeric() || character == b'_' || character == b'-'
}

fn write_key(contents: &mut String, lookup_key: &str) {
    if !lookup_key.is_empty() && lookup_key.bytes().all(bare) {
        contents.push_str(lookup_key);
    } else {
        write_string(contents, lookup_key);
    }
}

fn write_string(output: &mut String, contents: &str) {
    output.push('"');
    for (index, character) in contents.char_indices() {
        match character {
            '\\' if index == 0 && !contents.starts_with("\\\\") => output.push_str("\\u005C"),
            ':' if index == 1
                && contents.as_bytes()[0].is_ascii_alphabetic()
                && contents[2..].starts_with(|character: char| {
                    character.is_ascii_control() || character == '"'
                }) =>
            {
                output.push_str("\\u003A")
            }
            '"' => output.push_str("\\\""),
            '\\' => output.push_str("\\\\"),
            '\n' => output.push_str("\\n"),
            '\r' => output.push_str("\\r"),
            '\t' => output.push_str("\\t"),
            '\u{8}' => output.push_str("\\b"),
            '\u{c}' => output.push_str("\\f"),
            '\u{0}'..='\u{1f}' | '\u{7f}' => {
                let _ = write!(output, "\\u{:04X}", u32::from(character));
            }
            _ => output.push(character),
        }
    }
    output.push('"');
}

fn write_value(contents: &mut String, value: &VeloValue) {
    match value {
        VeloValue::Bool(value) => {
            let _ = write!(contents, "{value}");
        }
        VeloValue::Int(value) => {
            let _ = write!(contents, "{value}");
        }
        VeloValue::Float(value) if value.is_nan() => contents.push_str("nan"),
        VeloValue::Float(value) if value.is_infinite() => {
            contents.push_str(if value.is_sign_negative() {
                "-inf"
            } else {
                "inf"
            });
        }
        VeloValue::Float(value) => {
            let _ = write!(contents, "{value:?}");
        }
        VeloValue::DateTime(value) if datetime(value) => contents.push_str(value),
        VeloValue::Str(value) | VeloValue::DateTime(value) => write_string(contents, value),
        VeloValue::Array(values) => {
            contents.push('[');
            for (index, value) in values.iter().enumerate() {
                if index > 0 {
                    contents.push_str(", ");
                }
                write_value(contents, value);
            }
            contents.push(']');
        }
        VeloValue::InlineTable(fields) => {
            contents.push('{');
            for (index, (lookup_key, value)) in fields.iter().enumerate() {
                if index > 0 {
                    contents.push_str(", ");
                }
                write_key(contents, lookup_key);
                contents.push_str(" = ");
                write_value(contents, value);
            }
            contents.push('}');
        }
    }
}

static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

/// Write in the destination directory, then atomically replace the existing file.
pub fn save_atomic(file_path: impl AsRef<Path>, document: &VeloDoc) -> io::Result<()> {
    let file_path = file_path.as_ref();
    let name = file_path
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "missing file name"))?;
    let contents = document.to_toml();
    loop {
        let nonce = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
        let mut temporary_name = name.to_os_string();
        temporary_name.push(format!(".{}.{}.tmp", process::id(), nonce));
        let temporary = file_path.with_file_name(temporary_name);
        let mut file = match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)
        {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        };
        let result = file
            .write_all(contents.as_bytes())
            .and_then(|()| file.sync_all());
        drop(file);
        let result = result.and_then(|()| fs::rename(&temporary, file_path));
        if result.is_err() {
            let _ = fs::remove_file(&temporary);
        }
        return result;
    }
}
