use crate::*;
use rust_decimal::Decimal;
use schemars::JsonSchema;
use serde::{Deserialize, Deserializer, Serialize};
use std::collections::BTreeSet;
use std::result;
fn non_null<'de, D: Deserializer<'de>, T: Deserialize<'de>>(
    d: D,
) -> result::Result<Option<T>, D::Error> {
    T::deserialize(d).map(Some)
}
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    pub format: String,
    pub major: u32,
    pub minor: u32,
    pub release: String,
    pub commit: String,
    pub min_launcher: String,
    pub required: Vec<String>,
    pub features: Vec<String>,
    pub binaries: Map<Binary>,
    pub select: String,
    pub files: Map<String>,
    pub requires: Requires,
    pub paths: Paths,
    pub launch: Launch,
    pub catalog: Sidecars,
    pub cache: Identity,
    pub updates: Updates,
    pub issues: String,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "non_null"
    )]
    pub extensions: Option<Map<Value>>,
}
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Binary {
    pub path: String,
    pub sha256: String,
}
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Requires {
    pub always: Vec<String>,
    pub streamline: Vec<String>,
    pub skodar: Vec<String>,
}
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Paths {
    pub title_hint: String,
    pub options: String,
    pub game_settings: String,
    pub bindings: String,
    pub controls: String,
    pub env: String,
    pub ui: String,
    pub data: String,
    pub saves: String,
    pub logs: String,
    pub cache_default: String,
}
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Launch {
    pub protocol: String,
    pub cwd: String,
    pub console: String,
    pub mutex: String,
    pub channel: u32,
}
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Sidecars {
    pub schema: String,
    pub conflicts: String,
    pub presets: Vec<String>,
    pub query: bool,
}
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Identity {
    pub shader_hash: String,
    pub pack: String,
    pub tune: String,
    pub abi: String,
    pub segments: Map<String>,
}
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Updates {
    pub channel: String,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "non_null"
    )]
    pub feed: Option<String>,
}
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Catalog {
    pub format: String,
    pub major: u32,
    pub minor: u32,
    pub release: String,
    pub commit: String,
    pub policy: u32,
    pub settings: Vec<SettingDef>,
    pub facts: Map<Domain>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "non_null"
    )]
    pub extensions: Option<Map<Value>>,
}
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct SettingDef {
    pub key: String,
    pub label: String,
    pub help: String,
    pub page: String,
    pub group: String,
    pub order: u32,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "non_null"
    )]
    pub after: Option<String>,
    pub tier: String,
    pub surfaces: Vec<String>,
    pub owner: String,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "non_null"
    )]
    pub ini: Option<IniKey>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "non_null"
    )]
    pub env: Option<String>,
    pub codec: String,
    pub lock_env: bool,
    pub domain: Domain,
    pub default: Value,
    pub default_by: Vec<Branch>,
    pub when: String,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "non_null"
    )]
    pub reason: Option<String>,
    pub preset: bool,
    pub rebuilds_shaders: bool,
    pub consumer_verified: Consumer,
}
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct IniKey {
    pub file: String,
    pub section: String,
    pub key: String,
}
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Branch {
    pub r#if: Expr,
    pub value: Value,
}
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Consumer {
    pub id: String,
    pub route: String,
    pub test: String,
}
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Conflicts {
    pub format: String,
    pub major: u32,
    pub minor: u32,
    pub policy: u32,
    pub rules: Vec<Rule>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "non_null"
    )]
    pub extensions: Option<Map<Value>>,
}
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Rule {
    pub id: String,
    pub kind: String,
    pub priority: u32,
    pub when: Expr,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "non_null"
    )]
    pub require: Option<Expr>,
    pub reason: String,
    pub fix: Map<Value>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "non_null"
    )]
    pub action: Option<String>,
    pub evidence: String,
}
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Preset {
    pub format: String,
    pub major: u32,
    pub minor: u32,
    pub id: String,
    pub label: String,
    pub policy: u32,
    pub requires: Expr,
    pub set: Map<Value>,
    pub unset: Vec<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "non_null"
    )]
    pub extensions: Option<Map<Value>>,
}
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema, PartialEq)]
#[serde(tag = "kind", rename_all = "lowercase", deny_unknown_fields)]
pub enum Domain {
    Bool {},
    Enum { values: Vec<String> },
    Int { min: i64, max: i64, step: i64 },
    Decimal { min: f64, max: f64, step: f64 },
    Text { max_bytes: u32 },
}
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema, PartialEq)]
#[serde(untagged, deny_unknown_fields)]
pub enum Expr {
    All {
        all: Vec<Expr>,
    },
    Any {
        any: Vec<Expr>,
    },
    Not {
        not: Box<Expr>,
    },
    Compare {
        r#ref: String,
        op: String,
        #[serde(
            default,
            skip_serializing_if = "Option::is_none",
            deserialize_with = "non_null"
        )]
        value: Option<Value>,
    },
}
fn id(contents: &str) -> bool {
    (1..=96).contains(&contents.len())
        && contents.as_bytes()[0].is_ascii_lowercase()
        && contents.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || b"_.-".contains(&byte)
        })
}
pub fn hash(contents: &str) -> bool {
    contents.len() == 64
        && contents
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
}
pub fn relative(contents: &str) -> bool {
    contents.split('/').all(|p| {
        !p.is_empty()
            && !p.ends_with(['.', ' '])
            && !p.contains(['\\', ':', '?', '*', '"', '<', '>', '|'])
            && !p.chars().any(char::is_control)
            && !matches!(
                p.split('.').next().unwrap().to_ascii_uppercase().as_str(),
                "CON" | "PRN" | "AUX" | "NUL" | "COM1" | "LPT1"
            )
    })
}
fn distinct<T: Ord>(v: &[T]) -> bool {
    v.iter().collect::<BTreeSet<_>>().len() == v.len()
}
impl Manifest {
    pub fn validate(&self, supported: &[&str]) -> Result<()> {
        ensure!(
            self.format == "velo.launcher"
                && self.major == 1
                && !self.commit.is_empty()
                && !self.release.is_empty()
        );
        ensure!(
            semver::Version::parse(&self.min_launcher)?
                <= semver::Version::parse(env!("CARGO_PKG_VERSION"))?
        );
        ensure!(
            self.features
                .iter()
                .chain(&self.required)
                .all(|item| id(item))
                && self
                    .required
                    .iter()
                    .all(|this_required| supported.contains(&this_required.as_str()))
        );
        ensure!(
            matches!(self.select.as_str(), "cpu-variant" | "fixed")
                && if self.select == "fixed" {
                    self.binaries.len() == 1
                } else {
                    self.binaries.contains_key("x86-64-v3")
                }
        );
        let mut names = BTreeSet::new();
        for (k, v) in &self.files {
            ensure!(
                relative(k)
                    && hash(v)
                    && names.insert(k.to_lowercase())
                    && !k.split('/').any(|x| matches!(
                        x.to_ascii_lowercase().as_str(),
                        "cache" | "saves" | "logs" | "data"
                    ))
            )
        }
        for (k, b) in &self.binaries {
            ensure!(
                matches!(k.as_str(), "x86-64-v3" | "znver5" | "alderlake")
                    && self.files.get(&b.path) == Some(&b.sha256)
                    && b.path.starts_with("bin/")
                    && b.path.ends_with(".exe")
            )
        }
        let this_catalog = &self.catalog;
        let this_requires = &self.requires;
        for name in [&this_catalog.schema, &this_catalog.conflicts]
            .into_iter()
            .chain(&this_catalog.presets)
            .chain(&this_requires.always)
            .chain(&this_requires.streamline)
            .chain(&this_requires.skodar)
        {
            ensure!(self.files.contains_key(name), "missing {name}")
        }
        let paths = serde_json::to_value(&self.paths)?;
        let mut visited = BTreeSet::new();
        for item in paths.as_object().unwrap().values() {
            let this_item = item.as_str().unwrap();
            ensure!(
                relative(this_item)
                    && visited.insert(this_item.to_lowercase())
                    && !names.contains(&this_item.to_lowercase())
            )
        }
        let l = &self.launch;
        ensure!(
            l.protocol == "run-v1"
                && l.cwd == "root"
                && matches!(l.console.as_str(), "series-x" | "series-s")
                && l.channel <= 1
                && !l.mutex.is_empty()
        );
        ensure!(
            matches!(self.updates.channel.as_str(), "off" | "stable" | "preview")
                && self.issues.starts_with("https://")
                && self
                    .updates
                    .feed
                    .as_ref()
                    .is_none_or(|this_feed| this_feed.starts_with("https://"))
        );
        self.cache.validate()
    }
    pub fn signed(
        raw_bytes: &[u8],
        signature: &[u8],
        lookup_key: &[u8; 32],
        supported: &[&str],
    ) -> Result<Self> {
        ed25519_dalek::VerifyingKey::from_bytes(lookup_key)?
            .verify_strict(raw_bytes, &ed25519_dalek::Signature::from_slice(signature)?)?;
        let parse_result: Self = parse(raw_bytes)?;
        parse_result.validate(supported)?;
        Ok(parse_result)
    }
}
impl Identity {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            hash(&self.pack)
                && hash(&self.tune)
                && hash(&self.shader_hash)
                && !self.abi.is_empty()
                && self.segments.iter().all(|(k, v)| id(k) && hash(v))
        );
        Ok(())
    }
}
fn dec(amount: f64) -> Option<Decimal> {
    amount.to_string().parse().ok()
}
impl Domain {
    pub fn valid(&self) -> bool {
        match self {
            Self::Bool {} => true,
            Self::Enum { values } => !values.is_empty() && distinct(values),
            Self::Text {
                max_bytes: maximum_bytes,
            } => *maximum_bytes > 0,
            Self::Int {
                min: minimum,
                max: maximum,
                step,
            } => minimum <= maximum && *step > 0,
            Self::Decimal {
                min: minimum,
                max: maximum,
                step,
            } => {
                minimum <= maximum
                    && *step > 0.
                    && [*minimum, *maximum, *step]
                        .into_iter()
                        .all(|item| dec(item).is_some())
            }
        }
    }
    pub fn accepts(&self, value: &Value) -> bool {
        match self {
            Self::Bool {} => value.is_boolean(),
            Self::Enum { values } => values.iter().any(|this_value| value == this_value),
            Self::Text {
                max_bytes: maximum_bytes,
            } => value.as_str().is_some_and(|this_value| {
                this_value.len() <= *maximum_bytes as usize
                    && !this_value.contains(['\0', '\n', '\r'])
            }),
            Self::Int {
                min: minimum,
                max: maximum,
                step,
            } => value.as_i64().is_some_and(|i64| {
                i64 >= *minimum
                    && i64 <= *maximum
                    && *step > 0
                    && (i128::from(i64) - i128::from(*minimum)) % i128::from(*step) == 0
            }),
            Self::Decimal {
                min: minimum,
                max: maximum,
                step,
            } => value.as_f64().is_some_and(|f64| {
                f64 >= *minimum
                    && f64 <= *maximum
                    && dec(f64)
                        .and_then(|x| x.checked_sub(dec(*minimum)?))
                        .and_then(|x| x.checked_rem(dec(*step)?))
                        .is_some_and(|this_value| this_value.is_zero())
            }),
        }
    }
}
pub fn dormant(k: &str, legacy: bool) -> bool {
    matches!(
        k.trim_start_matches("VELO_").to_ascii_lowercase().as_str(),
        "desired_fps" | "frame_pacing" | "frame_pacing_fps" | "max_refresh"
    ) || legacy
        && k.trim_start_matches("VELO_")
            .eq_ignore_ascii_case("frame_cap")
}
impl Catalog {
    pub fn get(&self, contents: &str) -> Result<&SettingDef> {
        self.settings
            .iter()
            .find(|setting| setting.key == contents)
            .ok_or_else(|| anyhow!("unknown key {contents}"))
    }
    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.format == "velo.settings"
                && self.major == 1
                && self.policy == 1
                && !self.release.is_empty()
                && !self.commit.is_empty()
        );
        ensure!(self.facts.iter().all(|(k, d)| id(k) && d.valid()));
        let mut keys = BTreeSet::new();
        let mut consumers = BTreeSet::new();
        let mut locations = BTreeSet::new();
        let mut envs = BTreeSet::new();
        for s in &self.settings {
            let c = &s.consumer_verified;
            ensure!(
                [&s.key, &s.label, &s.help, &s.page, &s.group, &c.id, &c.test]
                    .iter()
                    .all(|item| id(item))
                    && s.reason.as_ref().is_none_or(|this_reason| id(this_reason))
            );
            ensure!(keys.insert(&s.key) && consumers.insert(&c.id) && !dormant(&s.key, false));
            ensure!(
                matches!(s.tier.as_str(), "simple" | "advanced" | "experimental")
                    && matches!(
                        s.owner.as_str(),
                        "game" | "options" | "bindings" | "ui" | "nv-profile"
                    )
                    && matches!(c.route.as_str(), "game" | "env" | "arg" | "driver" | "ui")
                    && matches!(s.when.as_str(), "now" | "reset" | "start")
            );
            ensure!(
                !s.surfaces.is_empty()
                    && distinct(&s.surfaces)
                    && s.surfaces
                        .iter()
                        .all(|x| matches!(x.as_str(), "launcher" | "f10" | "quick"))
            );
            ensure!(
                matches!(
                    s.codec.as_str(),
                    "one_zero" | "on_off" | "literal" | "shown_fps" | "fg_multiplier"
                ) && s.domain.valid()
                    && (s.default.is_null() || s.domain.accepts(&s.default))
            );
            if let Some(environment) = &s.env {
                ensure!(
                    envs.insert(environment)
                        && environment.starts_with("VELO_")
                        && environment.len() > 5
                        && !dormant(environment, false)
                        && environment.bytes().all(|byte| byte.is_ascii_uppercase()
                            || byte.is_ascii_digit()
                            || byte == b'_')
                )
            }
            if let Some(i) = &s.ini {
                ensure!(
                    id(&i.key)
                        && !dormant(&i.key, false)
                        && !i.section.contains(['\r', '\n', '[', ']'])
                        && locations.insert((&i.file, i.section.to_lowercase(), &i.key))
                        && matches!(
                            (s.owner.as_str(), i.file.as_str()),
                            ("options", "options")
                                | ("game", "game_settings")
                                | ("bindings", "bindings" | "controls")
                                | ("ui", "ui")
                        )
                )
            }
            for item in &s.default_by {
                self.check(&item.r#if)?;
                ensure!(s.domain.accepts(&item.value))
            }
            let mut location = s;
            let mut visited = BTreeSet::new();
            while let Some(this_after) = &location.after {
                ensure!(visited.insert(this_after), "cycle");
                location = self.get(this_after)?;
            }
        }
        Ok(())
    }
    pub fn check(&self, expression: &Expr) -> Result<()> {
        match expression {
            Expr::All { all: v } | Expr::Any { any: v } => {
                for item in v {
                    self.check(item)?
                }
            }
            Expr::Not { not } => self.check(not)?,
            Expr::Compare {
                r#ref: k,
                op,
                value,
            } => {
                let d = if let Some(n) = k.strip_prefix("s.") {
                    &self.get(n)?.domain
                } else {
                    self.facts
                        .get(k.strip_prefix("f.").context("ref")?)
                        .context("unknown fact")?
                };
                match op.as_str() {
                    "known" => ensure!(value.is_none()),
                    "in" => {
                        let context_result = value
                            .as_ref()
                            .and_then(Value::as_array)
                            .context("expected array")?;
                        ensure!(
                            !context_result.is_empty()
                                && context_result.iter().all(|item| d.accepts(item))
                        )
                    }
                    "eq" | "ne" | "lt" | "gt" | "le" | "ge" => ensure!(
                        value.as_ref().is_some_and(|x| d.accepts(x))
                            && (matches!(op.as_str(), "eq" | "ne")
                                || matches!(d, Domain::Int { .. } | Domain::Decimal { .. }))
                    ),
                    _ => bail!("operator"),
                }
            }
        }
        Ok(())
    }
    pub fn rules(&self, conflicts: &Conflicts) -> Result<()> {
        ensure!(
            conflicts.major == 1
                && conflicts.format == "velo.conflicts"
                && conflicts.policy == self.policy
        );
        let mut ids = BTreeSet::new();
        for x in &conflicts.rules {
            ensure!(
                id(&x.id)
                    && matches!(
                        (x.kind.as_str(), x.priority),
                        ("H", 10 | 20 | 30 | 50) | ("R", 20 | 40) | ("S", 20 | 30 | 50)
                    )
                    && id(&x.reason)
                    && ids.insert(&x.id)
                    && matches!(x.kind.as_str(), "H" | "S" | "R")
                    && matches!(x.evidence.as_str(), "engine" | "policy" | "field")
                    && x.action.as_deref().is_none_or(id)
            );
            self.check(&x.when)?;
            if let Some(request) = &x.require {
                self.check(request)?
            } else {
                ensure!(x.kind != "R")
            }
            for (k, v) in &x.fix {
                let get_result = self.get(k)?;
                ensure!(
                    get_result.owner != "nv-profile"
                        && (v.is_null() || get_result.domain.accepts(v))
                )
            }
        }
        Ok(())
    }
    pub fn preset(&self, this_preset: &Preset) -> Result<()> {
        ensure!(
            this_preset.major == 1
                && this_preset.format == "velo.preset"
                && this_preset.policy == self.policy
                && id(&this_preset.id)
                && id(&this_preset.label)
                && distinct(&this_preset.unset)
        );
        self.check(&this_preset.requires)?;
        for item in this_preset.set.keys().chain(&this_preset.unset) {
            let s = self.get(item)?;
            ensure!(
                s.preset
                    && !matches!(s.owner.as_str(), "bindings" | "nv-profile")
                    && !(this_preset.set.contains_key(item) && this_preset.unset.contains(item))
            );
            if let Some(v) = this_preset.set.get(item) {
                ensure!(s.domain.accepts(v) && (item != "sync_interval" || v == 1 || v == "1"))
            }
        }
        Ok(())
    }
}
