use crate::uber_guard;
use std::collections::{BTreeMap, HashMap};
use std::env;
use std::fs;
use std::path::Path;
use std::sync::Once;
use std::sync::OnceLock;

use crate::uber_guard::{ConstAssumption, ConstAssumptions, ConstKind};

pub(crate) const SPEC_ENV: &str = "VELO_UBER_CONSTS_SPEC";
pub(crate) const MIN_DRAWS_ENV: &str = "VELO_UBER_CONSTS_MIN_DRAWS";
pub(crate) const SINGLE_WORD_ONLY_ENV: &str = "VELO_UBER_SINGLE_WORD_ONLY";
pub(crate) const MAX_WORDS_PER_HASH_ENV: &str = "VELO_UBER_MAX_WORDS_PER_HASH";
pub(crate) const DEFAULT_MIN_DRAWS: u64 = 10;
pub(crate) const MAX_ASSUMPTIONS_PER_HASH: usize = 8;
const DOMINANT_PERCENT: u64 = 95;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Record {
    pub(crate) hash: String,
    pub(crate) stage: String,
    pub(crate) kind: ConstKind,
    pub(crate) slot: u8,
    pub(crate) ud_index: u8,
    pub(crate) entry_idx: u16,
    pub(crate) cbv_byte_off: u32,
    pub(crate) total_draws: u64,
    pub(crate) gpu_written_skipped: u64,
    pub(crate) unmapped_or_oob: u64,
    pub(crate) values: Vec<(u32, u64)>,
    pub(crate) overflow_draws: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Json {
    Str(String),
    Num(u64),
    List(Vec<Json>),
}

struct Cursor<'a> {
    s: &'a [u8],
    at: usize,
}

impl Cursor<'_> {
    fn skip_ws(&mut self) {
        while self.at < self.s.len() && self.s[self.at].is_ascii_whitespace() {
            self.at += 1;
        }
    }

    fn eat(&mut self, number: u8) -> Result<(), String> {
        self.skip_ws();
        if self.s.get(self.at) == Some(&number) {
            self.at += 1;
            Ok(())
        } else {
            Err(format!("expected `{}` at byte {}", number as char, self.at))
        }
    }

    fn peek(&mut self) -> Option<u8> {
        self.skip_ws();
        self.s.get(self.at).copied()
    }

    fn string(&mut self) -> Result<String, String> {
        self.eat(b'"')?;
        let begin = self.at;
        while self.at < self.s.len() && self.s[self.at] != b'"' {
            if self.s[self.at] == b'\\' {
                return Err(format!("escape at byte {}", self.at));
            }
            self.at += 1;
        }
        let contents = std::str::from_utf8(&self.s[begin..self.at])
            .map_err(|error| error.to_string())?
            .to_owned();
        self.eat(b'"')?;
        Ok(contents)
    }

    fn value(&mut self) -> Result<Json, String> {
        match self.peek() {
            Some(b'"') => self.string().map(Json::Str),
            Some(b'[') => {
                self.at += 1;
                let mut items = Vec::new();
                if self.peek() == Some(b']') {
                    self.at += 1;
                    return Ok(Json::List(items));
                }
                loop {
                    items.push(self.value()?);
                    match self.peek() {
                        Some(b',') => self.at += 1,
                        Some(b']') => {
                            self.at += 1;
                            return Ok(Json::List(items));
                        }
                        _ => return Err(format!("expected `,` or `]` at byte {}", self.at)),
                    }
                }
            }
            Some(c) if c.is_ascii_digit() => {
                let begin = self.at;
                while self.at < self.s.len() && self.s[self.at].is_ascii_digit() {
                    self.at += 1;
                }
                std::str::from_utf8(&self.s[begin..self.at])
                    .ok()
                    .and_then(|this_value| this_value.parse().ok())
                    .map(Json::Num)
                    .ok_or_else(|| format!("number out of range at byte {begin}"))
            }
            _ => Err(format!("unexpected value at byte {}", self.at)),
        }
    }

    fn object(&mut self) -> Result<BTreeMap<String, Json>, String> {
        self.eat(b'{')?;
        let mut fields = BTreeMap::new();
        if self.peek() == Some(b'}') {
            self.at += 1;
            return Ok(fields);
        }
        loop {
            let lookup_key = self.string()?;
            self.eat(b':')?;
            let value = self.value()?;
            if fields.insert(lookup_key.clone(), value).is_some() {
                return Err(format!("duplicate key `{lookup_key}`"));
            }
            match self.peek() {
                Some(b',') => self.at += 1,
                Some(b'}') => {
                    self.at += 1;
                    break;
                }
                _ => return Err(format!("expected `,` or `}}` at byte {}", self.at)),
            }
        }
        self.skip_ws();
        if self.at != self.s.len() {
            return Err(format!("trailing bytes at {}", self.at));
        }
        Ok(fields)
    }
}

fn num<T: TryFrom<u64>>(fields: &BTreeMap<String, Json>, lookup_key: &str) -> Result<T, String> {
    match fields.get(lookup_key) {
        Some(Json::Num(this_number)) => {
            T::try_from(*this_number).map_err(|_| format!("`{lookup_key}` out of range"))
        }
        Some(_) => Err(format!("`{lookup_key}` is not a number")),
        None => Err(format!("missing `{lookup_key}`")),
    }
}

fn text(fields: &BTreeMap<String, Json>, lookup_key: &str) -> Result<String, String> {
    match fields.get(lookup_key) {
        Some(Json::Str(this_text)) => Ok(this_text.clone()),
        Some(_) => Err(format!("`{lookup_key}` is not a string")),
        None => Err(format!("missing `{lookup_key}`")),
    }
}

pub(crate) fn parse_line(text_line: &str) -> Result<Record, String> {
    let fields = Cursor {
        s: text_line.trim().as_bytes(),
        at: 0,
    }
    .object()?;
    if fields.contains_key("schema") && text(&fields, "schema")? != "velo-w11-v1" {
        return Err("unsupported W11 profile schema".to_owned());
    }
    let digest = text(&fields, "hash")?;
    if digest.len() != 16 || !digest.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(format!("`hash` `{digest}` is not 16 hex digits"));
    }
    let category = match text(&fields, "source_kind")?.as_str() {
        "cbv" => ConstKind::Cbv,
        "ud" => ConstKind::Ud,
        another => return Err(format!("`source_kind` `{another}` is neither cbv nor ud")),
    };
    let values = match fields.get("unique_values_capped_8") {
        Some(Json::List(pairs)) => pairs
            .iter()
            .map(|pair| match pair {
                Json::List(list) => match list.as_slice() {
                    [Json::Num(v), Json::Num(c)] => Ok((
                        u32::try_from(*v).map_err(|_| "value out of range".to_owned())?,
                        *c,
                    )),
                    _ => Err("a value pair is not [value,count]".to_owned()),
                },
                _ => Err("a value pair is not a list".to_owned()),
            })
            .collect::<Result<Vec<_>, _>>()?,
        _ => return Err("missing `unique_values_capped_8`".to_owned()),
    };
    Ok(Record {
        hash: digest.to_ascii_lowercase(),
        stage: text(&fields, "stage")?,
        kind: category,
        slot: num(&fields, "slot")?,
        ud_index: num(&fields, "ud_index")?,
        entry_idx: num(&fields, "entry_idx")?,
        cbv_byte_off: num(&fields, "cbv_byte_off")?,
        total_draws: num(&fields, "total_draws")?,
        gpu_written_skipped: num(&fields, "gpu_written_skipped")?,
        unmapped_or_oob: num(&fields, "unmapped_or_oob")?,
        values,
        overflow_draws: num(&fields, "overflow_draws")?,
    })
}

fn admitted_with_count(record: &Record, minimum_draws: u64) -> Option<(u32, u64)> {
    if record.gpu_written_skipped != 0
        || record.total_draws < minimum_draws
        || record.total_draws == 0
    {
        return None;
    }
    if record.kind == ConstKind::Ud && record.entry_idx != 0 {
        return None;
    }
    let &(value, total) = record
        .values
        .iter()
        .max_by(|first, second| first.1.cmp(&second.1).then(second.0.cmp(&first.0)))?;
    let visited: u64 = record
        .values
        .iter()
        .map(|this_value| this_value.1)
        .sum::<u64>()
        .saturating_add(record.overflow_draws);
    if visited > record.total_draws {
        return None;
    }
    (u128::from(total) * 100 >= u128::from(record.total_draws) * u128::from(DOMINANT_PERCENT))
        .then_some((value, total))
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct UberProfile {
    pub(crate) by_hash: HashMap<String, ConstAssumptions>,
    pub(crate) records: usize,
    pub(crate) rejected: usize,
}

impl UberProfile {
    pub(crate) fn assumptions(&self, digest: &str) -> Option<&ConstAssumptions> {
        self.by_hash.get(digest)
    }
}

pub(crate) fn profile_of_capped(
    contents: &str,
    minimum_draws: u64,
    maximum_words_per_hash: usize,
) -> Result<UberProfile, String> {
    let limit = maximum_words_per_hash.clamp(1, MAX_ASSUMPTIONS_PER_HASH);
    let mut by_location: BTreeMap<(String, ConstKind, u8, u16, u32), (Option<u32>, u64, u8, u64)> =
        BTreeMap::new();
    let mut records = 0;
    let mut rejected = 0;
    for (index, text_line) in contents.lines().enumerate() {
        if text_line.trim().is_empty() {
            continue;
        }
        let map_error_result = parse_line(text_line)
            .map_err(|error| format!("{SPEC_ENV}: line {}: {error}", index + 1))?;
        records += 1;
        let admitted_value = admitted_with_count(&map_error_result, minimum_draws);
        let value = admitted_value.map(|(v, _)| v);
        let total = admitted_value.map_or(0, |(_, c)| c);
        if value.is_none() {
            rejected += 1;
        }
        let lookup_key = (
            map_error_result.hash.clone(),
            map_error_result.kind,
            map_error_result.slot,
            map_error_result.entry_idx,
            map_error_result.cbv_byte_off,
        );
        match by_location.get_mut(&lookup_key) {
            Some(visited) if visited.0 != value => visited.0 = None,
            Some(_) => {}
            None => {
                by_location.insert(
                    lookup_key,
                    (
                        value,
                        total,
                        map_error_result.ud_index,
                        map_error_result.total_draws,
                    ),
                );
            }
        }
    }
    let mut grouped: BTreeMap<String, Vec<(u64, u64, ConstAssumption)>> = BTreeMap::new();
    for ((digest, category, table_slot, entry_index, byte_off), (value, total, ud_index, draws)) in
        by_location
    {
        let Some(value) = value else { continue };
        grouped.entry(digest).or_default().push((
            total,
            draws,
            ConstAssumption {
                kind: category,
                table_slot,
                ud_index,
                entry_idx: entry_index,
                byte_off,
                value,
            },
        ));
    }
    let mut by_hash = HashMap::new();
    for (digest, mut list) in grouped {
        // Rank highest dominance ratio first (`count / draws`), then draw count DESC, then key ASC
        // so single-word caps always select the most stable (e.g. 100% invariant) guard per hash.
        list.sort_by(|first, second| {
            let lhs = u128::from(second.0) * u128::from(first.1);
            let rhs = u128::from(first.0) * u128::from(second.1);
            lhs.cmp(&rhs)
                .then(second.1.cmp(&first.1))
                .then(first.2.cmp(&second.2))
        });
        list.truncate(limit);
        let const_assumptions =
            ConstAssumptions::new(list.into_iter().map(|(_, _, first)| first).collect());
        if !const_assumptions.is_empty() {
            by_hash.insert(digest, const_assumptions);
        }
    }
    Ok(UberProfile {
        by_hash,
        records,
        rejected,
    })
}

fn min_draws_from(value: Option<&str>) -> Result<u64, String> {
    match value.map(str::trim) {
        None | Some("") => Ok(DEFAULT_MIN_DRAWS),
        Some(v) => v
            .parse()
            .map_err(|_| format!("{MIN_DRAWS_ENV}: `{v}` is not a draw count")),
    }
}

fn max_words_per_hash_from(
    single_only: Option<&str>,
    maximum_words: Option<&str>,
) -> Result<usize, String> {
    let parsed_maximum = match maximum_words.map(str::trim) {
        None | Some("") => None,
        Some(v) => {
            let map_error_result: usize = v
                .parse()
                .map_err(|_| format!("{MAX_WORDS_PER_HASH_ENV}: `{v}` is not a valid word cap"))?;
            if map_error_result == 0 || map_error_result > MAX_ASSUMPTIONS_PER_HASH {
                return Err(format!(
                    "{MAX_WORDS_PER_HASH_ENV}: `{v}` must be in 1..={MAX_ASSUMPTIONS_PER_HASH}"
                ));
            }
            Some(map_error_result)
        }
    };
    if uber_guard::parse_predicate_cbv_env(single_only) {
        return Ok(1);
    }
    Ok(parsed_maximum.unwrap_or(MAX_ASSUMPTIONS_PER_HASH))
}

static PROFILE: OnceLock<Result<Option<UberProfile>, String>> = OnceLock::new();

pub(crate) fn open() -> Result<Option<&'static UberProfile>, String> {
    PROFILE
        .get_or_init(|| {
            let Some(file_path) = env::var_os(SPEC_ENV) else {
                return Ok(None);
            };
            let min_draws = min_draws_from(env::var(MIN_DRAWS_ENV).ok().as_deref())?;
            let max_words_per_hash = max_words_per_hash_from(
                env::var(SINGLE_WORD_ONLY_ENV).ok().as_deref(),
                env::var(MAX_WORDS_PER_HASH_ENV).ok().as_deref(),
            )?;
            let contents = fs::read_to_string(&file_path).map_err(|error| {
                format!("{SPEC_ENV}: {}: {error}", Path::new(&file_path).display())
            })?;
            let profile = profile_of_capped(&contents, min_draws, max_words_per_hash)?;
            tracing::info!(
                records = profile.records,
                rejected = profile.rejected,
                hashes = profile.by_hash.len(),
                min_draws,
                max_words_per_hash,
                "uber const fold: profile admitted"
            );
            Ok(Some(profile))
        })
        .as_ref()
        .map(Option::as_ref)
        .map_err(Clone::clone)
}

pub(crate) fn profile() -> Option<&'static UberProfile> {
    match open() {
        Ok(profile) => profile,
        Err(error) => {
            static SAID: Once = Once::new();
            SAID.call_once(|| tracing::warn!(%error, "W11 profile refused"));
            None
        }
    }
}
