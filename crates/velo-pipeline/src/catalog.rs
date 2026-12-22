//! Merges pipeline recipe catalogs into a sanitized `VICPSOS2` file and sorted
//! key lists. Every state field is parsed, range-checked and re-encoded, so
//! the output holds no shader bytes and no stray bytes from title memory.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs;
use std::fs::File;
use std::io::Read;
use std::ops::RangeInclusive;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail, ensure};

pub const RECIPES_FILE: &str = "created-pipelines.bin";
pub const DRAWN_FILE: &str = "drawn-pipelines.txt";
pub const QUADS_FILE: &str = "quad-pipelines.txt";
pub const MASTER_FILE: &str = "master-recipes.vicpsos2";

pub const SEMANTICS: [&str; 7] = [
    "COLOR",
    "POSITION",
    "TEXCOORD",
    "NORMAL",
    "TANGENT",
    "BLENDWEIGHT",
    "BLENDINDICES",
];
pub const SUBOBJECT_KINDS: [u32; 9] = [8, 9, 10, 12, 14, 15, 16, 17, 21];

pub const TIER_COMPUTE: u8 = 1;
pub const TIER_MESH: u8 = 2;

const RECIPES_TAG: &[u8; 8] = b"VICPSOS1";
const MASTER_TAG: &[u8; 8] = b"VICPSOS2";
const FORBIDDEN_TAGS: [&[u8]; 4] = [b"VICPSHD1", b"VICBLOB1", b"VSH2", b"DXBC"];

const STAGES: u8 = 8;
const COMPUTE: u8 = 5;
const MESH: u8 = 7;
const NO_STATE: u16 = u16::MAX;
const KEY_LEN: usize = 32;
const LEVEL: i32 = 9;

const BLEND: u32 = 8;
const SAMPLE_MASK: u32 = 9;
const RASTERIZER: u32 = 10;
const INPUT_LAYOUT: u32 = 12;
const TOPOLOGY: u32 = 14;
const TARGETS: u32 = 15;
const DEPTH_FORMAT: u32 = 16;
const SAMPLES: u32 = 17;
const DEPTH_STENCIL1: u32 = 21;

const MAX_FORMAT: u32 = 255;
const BLEND_FACTORS: [u32; 19] = [
    1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 14, 15, 16, 17, 18, 19, 20, 21,
];
const FORCED_SAMPLE_COUNTS: [u32; 6] = [0, 1, 2, 4, 8, 16];
const TOPOLOGY_TYPES: [u32; 7] = [0, 1, 2, 3, 4, 19, 32];
const DEPTH_FORMATS: [u32; 6] = [0, 20, 40, 45, 55, 118];
const RENDER_TARGETS: u32 = 8;
const MAX_ELEMENTS: u32 = 32;
const MAX_SEMANTIC_INDEX: u32 = 31;
const MAX_SLOT: u32 = 31;
const MAX_SAMPLES: u32 = 32;
const STANDARD_PATTERNS: [u32; 2] = [0xffff_fffe, 0xffff_ffff];

pub const MAX_INPUT_BYTES: u64 = 256 << 20;
pub const MAX_PAYLOAD_BYTES: usize = 64 << 20;
pub const MAX_STATE_BYTES: usize = 16 << 10;
pub const MAX_RECIPES: u32 = 1 << 20;
pub const MAX_DECODED_STATE_BYTES: usize = 512 << 20;

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Recipe {
    pub shaders: Vec<(u8, u64)>,
    pub state: Option<Vec<u8>>,
}

impl Recipe {
    pub fn tier_flags(&self) -> u8 {
        let has = |stage| self.shaders.iter().any(|&(item, _)| item == stage);
        (if has(COMPUTE) { TIER_COMPUTE } else { 0 }) | (if has(MESH) { TIER_MESH } else { 0 })
    }

    fn body(&self) -> Vec<u8> {
        let mut content = vec![self.shaders.len() as u8];
        for &(stage, digest) in &self.shaders {
            content.push(stage);
            content.extend(digest.to_le_bytes());
        }
        content.push(u8::from(self.state.is_some()));
        content.extend(self.state.as_deref().unwrap_or_default());
        content
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Merged {
    pub recipes: BTreeSet<Recipe>,
    pub drawn: BTreeSet<String>,
    pub quads: BTreeSet<String>,
    pub recipes_read: u64,
    pub torn_bytes: u64,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Stats {
    pub inputs: usize,
    pub recipes_read: u64,
    pub recipes: usize,
    pub compute: usize,
    pub states: usize,
    pub drawn: usize,
    pub quads: usize,
    pub torn_bytes: u64,
    pub raw_bytes: usize,
    pub master_bytes: usize,
}

impl fmt::Display for Stats {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(formatter, "inputs           {}", self.inputs)?;
        writeln!(formatter, "recipes read     {}", self.recipes_read)?;
        writeln!(formatter, "recipes merged   {}", self.recipes)?;
        writeln!(formatter, "compute recipes  {}", self.compute)?;
        writeln!(formatter, "graphics states  {}", self.states)?;
        writeln!(formatter, "drawn keys       {}", self.drawn)?;
        writeln!(formatter, "quad keys        {}", self.quads)?;
        writeln!(formatter, "torn bytes       {}", self.torn_bytes)?;
        writeln!(formatter, "vicpsos2 raw     {}", self.raw_bytes)?;
        write!(formatter, "vicpsos2 zlib    {}", self.master_bytes)
    }
}

/// Reads every input directory's recipe and key files, then writes the
/// sorted key lists and the `VICPSOS2` catalog into `out`.
pub fn merge(inputs: &[PathBuf], file_path: &Path) -> Result<Stats> {
    ensure!(!inputs.is_empty(), "no input directories");
    let mut merged = Merged::default();
    for folder in inputs {
        merge_dir(&mut merged, folder).with_context(|| format!("input {}", folder.display()))?;
    }
    let (master, raw_bytes) = encode(&merged.recipes)?;
    ensure!(
        decode(&master)? == merged.recipes,
        "the encoded catalog does not decode to the merged recipes"
    );
    fs::create_dir_all(file_path).with_context(|| format!("creating {}", file_path.display()))?;
    fs::write(file_path.join(DRAWN_FILE), key_lines(&merged.drawn))?;
    fs::write(file_path.join(QUADS_FILE), key_lines(&merged.quads))?;
    fs::write(file_path.join(MASTER_FILE), &master)?;
    Ok(Stats {
        inputs: inputs.len(),
        recipes_read: merged.recipes_read,
        recipes: merged.recipes.len(),
        compute: merged
            .recipes
            .iter()
            .filter(|recipe| recipe.state.is_none())
            .count(),
        states: merged
            .recipes
            .iter()
            .filter_map(|recipe| recipe.state.as_ref())
            .collect::<BTreeSet<_>>()
            .len(),
        drawn: merged.drawn.len(),
        quads: merged.quads.len(),
        torn_bytes: merged.torn_bytes,
        raw_bytes,
        master_bytes: master.len(),
    })
}

pub fn merge_dir(merged: &mut Merged, folder: &Path) -> Result<()> {
    ensure!(folder.is_dir(), "not a directory");
    let read = |name: &str| -> Result<Option<Vec<u8>>> {
        let file_path = folder.join(name);
        if !file_path.is_file() {
            return Ok(None);
        }
        let raw_bytes = read_capped(&file_path, MAX_INPUT_BYTES)
            .with_context(|| format!("reading {}", file_path.display()))?;
        refuse_forbidden(&raw_bytes).with_context(|| name.to_owned())?;
        Ok(Some(raw_bytes))
    };
    let (recipes, drawn, quads) = (read(RECIPES_FILE)?, read(DRAWN_FILE)?, read(QUADS_FILE)?);
    ensure!(
        recipes.is_some() || drawn.is_some() || quads.is_some(),
        "none of {RECIPES_FILE}, {DRAWN_FILE} or {QUADS_FILE}"
    );
    if let Some(raw_bytes) = recipes {
        let (read, torn) = parse_recipes(&raw_bytes, |recipe| {
            merged.recipes.insert(recipe);
        })
        .context(RECIPES_FILE)?;
        merged.recipes_read += read;
        merged.torn_bytes += torn;
    }
    if let Some(raw_bytes) = drawn {
        merged
            .drawn
            .extend(parse_keys(&raw_bytes).context(DRAWN_FILE)?);
    }
    if let Some(raw_bytes) = quads {
        merged
            .quads
            .extend(parse_keys(&raw_bytes).context(QUADS_FILE)?);
    }
    Ok(())
}

/// The whole file at `path`, refused when it is longer than `limit` bytes.
pub fn read_capped(file_path: &Path, limit: u64) -> Result<Vec<u8>> {
    let file = File::open(file_path)?;
    let length = file.metadata()?.len();
    ensure!(
        length <= limit,
        "{length} bytes, over the {limit} byte limit"
    );
    let mut raw_bytes = Vec::new();
    raw_bytes.try_reserve_exact(length as usize)?;
    file.take(limit + 1).read_to_end(&mut raw_bytes)?;
    ensure!(
        raw_bytes.len() as u64 <= limit,
        "grew past the {limit} byte limit"
    );
    Ok(raw_bytes)
}

pub fn refuse_forbidden(raw_bytes: &[u8]) -> Result<()> {
    if let Some(marker) = FORBIDDEN_TAGS
        .iter()
        .find(|marker| raw_bytes.starts_with(marker))
    {
        bail!("refused: {} data", String::from_utf8_lossy(marker));
    }
    Ok(())
}

/// The keys of a drawn or quad list, one 32-digit lowercase hex key per
/// line. A short hex tail without its line feed is a torn write and is
/// dropped; any other line is refused.
pub fn parse_keys(raw_bytes: &[u8]) -> Result<BTreeSet<String>> {
    let mut keys = BTreeSet::new();
    let mut lines = raw_bytes.split(|&second| second == b'\n').peekable();
    let mut line_no = 0;
    while let Some(text_line) = lines.next() {
        line_no += 1;
        let latest = lines.peek().is_none();
        if text_line.is_empty() && latest {
            break;
        }
        if is_key(text_line) {
            keys.insert(String::from_utf8(text_line.to_vec())?);
        } else if !(latest
            && text_line.len() < KEY_LEN
            && text_line.iter().all(u8::is_ascii_hexdigit))
        {
            bail!("line {line_no} is not a 32-digit lowercase hex key");
        }
    }
    Ok(keys)
}

pub fn is_key(text_line: &[u8]) -> bool {
    text_line.len() == KEY_LEN
        && text_line
            .iter()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn key_lines(keys: &BTreeSet<String>) -> String {
    keys.iter()
        .flat_map(|lookup_key| [lookup_key.as_str(), "\n"])
        .collect()
}

/// Visits the sanitized recipes of a `VICPSOS1` file in order. Returns how
/// many it read and the length of a torn final record, if any. A shader
/// container or blob tag at any record boundary is refused, never torn.
pub fn parse_recipes(raw_bytes: &[u8], mut visit: impl FnMut(Recipe)) -> Result<(u64, u64)> {
    let Some(mut remainder) = raw_bytes.strip_prefix(RECIPES_TAG.as_slice()) else {
        bail!("not a VICPSOS1 recipe list");
    };
    let mut read = 0u64;
    while !remainder.is_empty() {
        refuse_forbidden(remainder).with_context(|| format!("after recipe {read}"))?;
        let Some((length, tail)) = remainder.split_first_chunk::<4>() else {
            break;
        };
        let length = u32::from_le_bytes(*length) as usize;
        let Some((content, tail)) = tail.split_at_checked(length) else {
            refuse_forbidden(tail).with_context(|| format!("torn record {read}"))?;
            break;
        };
        visit(recipe(content).with_context(|| format!("recipe {read}"))?);
        read += 1;
        remainder = tail;
    }
    Ok((read, remainder.len() as u64))
}

fn recipe(content: &[u8]) -> Result<Recipe> {
    let mut location = Reader(content);
    let total = location.u8()?;
    ensure!((1..=STAGES).contains(&total), "{total} shaders");
    let mut shaders = Vec::with_capacity(usize::from(total));
    for _ in 0..total {
        let stage = location.u8()?;
        ensure!(stage < STAGES, "stage {stage}");
        ensure!(
            shaders.iter().all(|&(item, _)| item != stage),
            "stage {stage} twice"
        );
        shaders.push((stage, location.u64()?));
    }
    let marker = location.u8()?;
    ensure!(marker <= 1, "state marker {marker}");
    let current_state = if shaders.iter().any(|&(item, _)| item == COMPUTE) {
        ensure!(total == 1, "a compute recipe with other stages");
        ensure!(
            location.0.is_empty(),
            "a compute recipe with {} bytes of graphics state",
            location.0.len()
        );
        None
    } else {
        ensure!(marker == 1, "a graphics recipe without a state");
        Some(sanitize_state(location.0)?)
    };
    Ok(Recipe {
        shaders,
        state: current_state,
    })
}

/// Re-encodes a stream of `(kind, len, data)` subobjects field by field,
/// with every padding byte zeroed. Refuses kinds, sizes, values and input
/// semantic names outside the allowed sets.
pub fn sanitize_state(raw_value: &[u8]) -> Result<Vec<u8>> {
    ensure!(
        raw_value.len() <= MAX_STATE_BYTES,
        "a {} byte state, over the {MAX_STATE_BYTES} byte limit",
        raw_value.len()
    );
    let mut location = Reader(raw_value);
    let mut visited = 0u32;
    let mut output = Vec::with_capacity(raw_value.len());
    while !location.0.is_empty() {
        let category = location.u32()?;
        let length = location.u32()? as usize;
        let payload = location.bytes(length)?;
        ensure!(
            SUBOBJECT_KINDS.contains(&category),
            "subobject kind {category} is not allowed"
        );
        ensure!(
            visited & (1 << category) == 0,
            "subobject kind {category} twice"
        );
        visited |= 1 << category;
        let clean =
            subobject(category, payload).with_context(|| format!("subobject kind {category}"))?;
        output.extend(category.to_le_bytes());
        output.extend((clean.len() as u32).to_le_bytes());
        output.extend(clean);
    }
    Ok(output)
}

fn subobject(category: u32, payload: &[u8]) -> Result<Vec<u8>> {
    let mut this_fields = Fields {
        at: Reader(payload),
        out: Vec::with_capacity(payload.len()),
    };
    match category {
        BLEND => {
            this_fields.flag()?;
            this_fields.flag()?;
            for _ in 0..RENDER_TARGETS {
                let blends = this_fields.flag()?;
                let logic = this_fields.flag()?;
                ensure!(!(blends && logic), "blend and logic op both enabled");
                for _ in 0..2 {
                    this_fields.u32_of(&BLEND_FACTORS)?;
                    this_fields.u32_of(&BLEND_FACTORS)?;
                    this_fields.u32_in(1..=5)?;
                }
                this_fields.u32_in(0..=15)?;
                this_fields.u8_in(0..=15)?;
                this_fields.pad(3)?;
            }
        }
        SAMPLE_MASK => {
            this_fields.u32_in(0..=u32::MAX)?;
        }
        RASTERIZER => {
            this_fields.u32_in(2..=3)?;
            this_fields.u32_in(1..=3)?;
            this_fields.flag()?;
            this_fields.u32_in(0..=u32::MAX)?;
            this_fields.finite()?;
            this_fields.finite()?;
            this_fields.flag()?;
            this_fields.flag()?;
            this_fields.flag()?;
            this_fields.u32_of(&FORCED_SAMPLE_COUNTS)?;
            this_fields.u32_in(0..=1)?;
        }
        INPUT_LAYOUT => {
            let total = this_fields.u32_in(0..=MAX_ELEMENTS)?;
            for _ in 0..total {
                let length = this_fields.u32_in(1..=16)? as usize;
                let name = this_fields.at.bytes(length)?;
                ensure!(
                    SEMANTICS
                        .iter()
                        .any(|this_semantic| this_semantic.as_bytes() == name),
                    "input semantic {:?} is not allowed",
                    String::from_utf8_lossy(name)
                );
                this_fields.out.extend(name);
                this_fields.u32_in(0..=MAX_SEMANTIC_INDEX)?;
                this_fields.u32_in(0..=MAX_FORMAT)?;
                this_fields.u32_in(0..=MAX_SLOT)?;
                this_fields.u32_in(0..=u32::MAX)?;
                let per_instance = this_fields.u32_in(0..=1)? == 1;
                this_fields.u32_in(if per_instance { 0..=u32::MAX } else { 0..=0 })?;
            }
        }
        TOPOLOGY => {
            this_fields.u32_of(&TOPOLOGY_TYPES)?;
        }
        TARGETS => {
            let mut formats = Reader(this_fields.at.bytes(4 * RENDER_TARGETS as usize)?);
            let total = this_fields.at.u32()?;
            ensure!(total <= RENDER_TARGETS, "{total} render targets");
            for target in 0..RENDER_TARGETS {
                let format = formats.u32()?;
                let retained = if target < total { format } else { 0 };
                ensure!(retained <= MAX_FORMAT, "render target format {retained}");
                this_fields.out.extend(retained.to_le_bytes());
            }
            this_fields.out.extend(total.to_le_bytes());
        }
        DEPTH_FORMAT => {
            this_fields.u32_of(&DEPTH_FORMATS)?;
        }
        SAMPLES => {
            this_fields.u32_in(1..=MAX_SAMPLES)?;
            let quality = this_fields.at.u32()?;
            ensure!(
                quality <= MAX_SAMPLES || STANDARD_PATTERNS.contains(&quality),
                "sample quality {quality}"
            );
            this_fields.out.extend(quality.to_le_bytes());
        }
        DEPTH_STENCIL1 => {
            this_fields.flag()?;
            this_fields.u32_in(0..=1)?;
            this_fields.u32_in(0..=8)?;
            this_fields.flag()?;
            this_fields.u8_in(0..=u8::MAX)?;
            this_fields.u8_in(0..=u8::MAX)?;
            this_fields.pad(2)?;
            for _ in 0..2 {
                for span in [1..=8, 1..=8, 1..=8, 0..=8] {
                    this_fields.u32_in(span)?;
                }
            }
            this_fields.flag()?;
            this_fields.pad(4)?;
        }
        _ => bail!("subobject kind {category} is not allowed"),
    }
    ensure!(
        this_fields.at.0.is_empty(),
        "{} bytes past its fields",
        this_fields.at.0.len()
    );
    Ok(this_fields.out)
}

struct Fields<'a> {
    at: Reader<'a>,
    out: Vec<u8>,
}

impl Fields<'_> {
    fn u32_in(&mut self, span: RangeInclusive<u32>) -> Result<u32> {
        let value = self.at.u32()?;
        ensure!(
            span.contains(&value),
            "field value {value} outside {span:?}"
        );
        self.out.extend(value.to_le_bytes());
        Ok(value)
    }

    fn u8_in(&mut self, span: RangeInclusive<u8>) -> Result<u8> {
        let value = self.at.u8()?;
        ensure!(
            span.contains(&value),
            "field value {value} outside {span:?}"
        );
        self.out.push(value);
        Ok(value)
    }

    fn u32_of(&mut self, allowed: &[u32]) -> Result<u32> {
        let value = self.at.u32()?;
        ensure!(
            allowed.contains(&value),
            "field value {value} outside {allowed:?}"
        );
        self.out.extend(value.to_le_bytes());
        Ok(value)
    }

    fn flag(&mut self) -> Result<bool> {
        self.u32_in(0..=1).map(|item| item == 1)
    }

    fn finite(&mut self) -> Result<()> {
        let bit_pattern = self.at.u32()?;
        ensure!(
            f32::from_bits(bit_pattern).is_finite(),
            "non-finite float {bit_pattern:#x}"
        );
        self.out.extend(bit_pattern.to_le_bytes());
        Ok(())
    }

    fn pad(&mut self, length: usize) -> Result<()> {
        self.at.bytes(length)?;
        self.out.resize(self.out.len() + length, 0);
        Ok(())
    }
}

struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn bytes(&mut self, length: usize) -> Result<&'a [u8]> {
        let Some((claimed, remainder)) = self.0.split_at_checked(length) else {
            bail!("truncated: {length} bytes wanted, {} left", self.0.len());
        };
        self.0 = remainder;
        Ok(claimed)
    }

    fn u8(&mut self) -> Result<u8> {
        Ok(self.bytes(1)?[0])
    }

    fn u16(&mut self) -> Result<u16> {
        Ok(u16::from_le_bytes(self.bytes(2)?.try_into()?))
    }

    fn u32(&mut self) -> Result<u32> {
        Ok(u32::from_le_bytes(self.bytes(4)?.try_into()?))
    }

    fn u64(&mut self) -> Result<u64> {
        Ok(u64::from_le_bytes(self.bytes(8)?.try_into()?))
    }
}

/// The `VICPSOS2` file of `recipes` and its uncompressed payload length:
/// a deduplicated table of states sorted by their bytes, then each recipe
/// as its shaders, its state's index and its tier flags, zlib-compressed.
pub fn encode(recipes: &BTreeSet<Recipe>) -> Result<(Vec<u8>, usize)> {
    ensure!(
        recipes.len() <= MAX_RECIPES as usize,
        "{} recipes, over the {MAX_RECIPES} limit",
        recipes.len()
    );
    let states: BTreeSet<&[u8]> = recipes
        .iter()
        .filter_map(|this_recipe| this_recipe.state.as_deref())
        .collect();
    ensure!(
        states.len() < usize::from(NO_STATE),
        "{} states do not fit the index",
        states.len()
    );
    let ids: BTreeMap<&[u8], u16> = states
        .iter()
        .enumerate()
        .map(|(this_index, &this_state)| (this_state, this_index as u16))
        .collect();
    let mut payload = Vec::new();
    payload.extend((states.len() as u32).to_le_bytes());
    for current_state in &states {
        payload.extend((current_state.len() as u32).to_le_bytes());
        payload.extend(*current_state);
    }
    payload.extend(u32::try_from(recipes.len())?.to_le_bytes());
    for recipe in recipes {
        payload.push(recipe.shaders.len() as u8);
        for &(stage, digest) in &recipe.shaders {
            payload.push(stage);
            payload.extend(digest.to_le_bytes());
        }
        let identifier = recipe
            .state
            .as_deref()
            .map_or(NO_STATE, |this_state| ids[&this_state]);
        payload.extend(identifier.to_le_bytes());
        payload.push(recipe.tier_flags());
    }
    Ok((pack(&payload)?, payload.len()))
}

/// A `VICPSOS2` file around `payload`: the tag, its length and its zlib
/// stream.
pub fn pack(payload: &[u8]) -> Result<Vec<u8>> {
    ensure!(
        payload.len() <= MAX_PAYLOAD_BYTES,
        "a {} byte payload, over the {MAX_PAYLOAD_BYTES} byte limit",
        payload.len()
    );
    let mut compressed = vec![0; zlib_rs::compress_bound(payload.len())];
    let (packed, rc) =
        zlib_rs::compress_slice(&mut compressed, payload, zlib_rs::DeflateConfig::new(LEVEL));
    ensure!(rc == zlib_rs::ReturnCode::Ok, "compression failed: {rc:?}");
    let mut file = MASTER_TAG.to_vec();
    file.extend((payload.len() as u32).to_le_bytes());
    file.extend_from_slice(packed);
    Ok(file)
}

fn unpack(file: &[u8]) -> Result<Vec<u8>> {
    let Some(remainder) = file.strip_prefix(MASTER_TAG.as_slice()) else {
        bail!("not a VICPSOS2 catalog");
    };
    let mut location = Reader(remainder);
    let raw_length = location.u32()? as usize;
    ensure!(
        raw_length <= MAX_PAYLOAD_BYTES,
        "a {raw_length} byte payload, over the {MAX_PAYLOAD_BYTES} byte limit"
    );
    let mut payload = vec![0; raw_length];
    let mut inflate = zlib_rs::Inflate::new(true, 15);
    let status = inflate
        .decompress(location.0, &mut payload, zlib_rs::InflateFlush::Finish)
        .map_err(|error| anyhow!("decompression failed: {}", error.as_str()))?;
    ensure!(
        status == zlib_rs::Status::StreamEnd && inflate.total_out() == raw_length as u64,
        "decompression ended early: {status:?}, {} of {raw_length} bytes",
        inflate.total_out()
    );
    ensure!(
        inflate.total_in() == location.0.len() as u64,
        "{} bytes past the zlib stream",
        location.0.len() as u64 - inflate.total_in()
    );
    Ok(payload)
}

/// The recipes of a `VICPSOS2` file, each state sanitized again on the way.
pub fn decode(file: &[u8]) -> Result<BTreeSet<Recipe>> {
    let payload = unpack(file)?;
    let mut location = Reader(&payload);
    let state_count = location.u32()?;
    ensure!(
        state_count < u32::from(NO_STATE),
        "{state_count} states do not fit the index"
    );
    let mut states = Vec::new();
    for _ in 0..state_count {
        let length = location.u32()? as usize;
        let current_state = location.bytes(length)?;
        ensure!(
            sanitize_state(current_state)? == current_state,
            "state {} is not canonical",
            states.len()
        );
        states.push(current_state.to_vec());
    }
    let recipe_count = location.u32()?;
    ensure!(
        recipe_count <= MAX_RECIPES,
        "{recipe_count} recipes, over the {MAX_RECIPES} limit"
    );
    let mut state_bytes = 0usize;
    let mut recipes = BTreeSet::new();
    for this_index in 0..recipe_count {
        let total = location.u8()?;
        let mut content = vec![total];
        for _ in 0..total {
            content.push(location.u8()?);
            content.extend(location.u64()?.to_le_bytes());
        }
        let identifier = location.u16()?;
        let tier = location.u8()?;
        let current_state = match identifier {
            NO_STATE => None,
            identifier => Some(
                states
                    .get(usize::from(identifier))
                    .with_context(|| format!("recipe {this_index}: state {identifier}"))?,
            ),
        };
        state_bytes += current_state.map_or(0, Vec::len);
        ensure!(
            state_bytes <= MAX_DECODED_STATE_BYTES,
            "recipe {this_index}: over {MAX_DECODED_STATE_BYTES} bytes of decoded state"
        );
        content.push(u8::from(current_state.is_some()));
        content.extend(current_state.map(Vec::as_slice).unwrap_or_default());
        let recipe = recipe(&content).with_context(|| format!("recipe {this_index}"))?;
        ensure!(
            tier == recipe.tier_flags(),
            "recipe {this_index}: tier flags {tier:#x}"
        );
        ensure!(recipes.insert(recipe), "recipe {this_index} twice");
    }
    ensure!(
        location.0.is_empty(),
        "{} bytes past the recipes",
        location.0.len()
    );
    Ok(recipes)
}

/// The recipes as a `VICPSOS1` list, in order.
pub fn recipe_list<'a>(recipes: impl IntoIterator<Item = &'a Recipe>) -> Vec<u8> {
    let mut recipes_tag = RECIPES_TAG.to_vec();
    for recipe in recipes {
        let content = recipe.body();
        recipes_tag.extend((content.len() as u32).to_le_bytes());
        recipes_tag.extend(content);
    }
    recipes_tag
}

#[cfg(test)]
#[path = "catalog/tests.rs"]
mod tests;
