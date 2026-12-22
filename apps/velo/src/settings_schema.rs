use crate::run::MENU_VARS;
use std::collections::BTreeMap;
use velo_gpu::pacing::ENV;
use velo_hle::settings;
use velo_hle::settings::OTHER_TAB;
use velo_shader::SWITCHES;

use velo_game::settings::{Page, SETTINGS, Setting, Target, When};
use velo_hle::settings::StartRow;

const FORMAT: &str = "velo.settings";
const MAJOR: i64 = 1;
const MINOR: i64 = 0;
const POLICY: i64 = 1;
const FRAME_CAP_TAB: &str = "look.tab.frames";
const COMMIT: &str = env!("VELO_SOURCE_COMMIT");

#[derive(Clone, Debug, PartialEq)]
enum Json {
    Null,
    Bool(bool),
    Int(i64),
    Str(String),
    List(Vec<Json>),
    Map(BTreeMap<&'static str, Json>),
}

impl From<&str> for Json {
    fn from(contents: &str) -> Self {
        Json::Str(contents.to_owned())
    }
}

impl<T: Into<Json>> From<Option<T>> for Json {
    fn from(v: Option<T>) -> Self {
        v.map_or(Json::Null, Into::into)
    }
}

fn write_str(contents: &mut String, this_text: &str) {
    contents.push('"');
    for character in this_text.chars() {
        match character {
            '"' => contents.push_str("\\\""),
            '\\' => contents.push_str("\\\\"),
            '\n' => contents.push_str("\\n"),
            '\r' => contents.push_str("\\r"),
            '\t' => contents.push_str("\\t"),
            this_character if u32::from(this_character) < 0x20 => {
                contents.push_str(&format!("\\u{:04x}", u32::from(this_character)))
            }
            this_character => contents.push(this_character),
        }
    }
    contents.push('"');
}

fn write(contents: &mut String, json: &Json) {
    match json {
        Json::Null => contents.push_str("null"),
        Json::Bool(b) => contents.push_str(if *b { "true" } else { "false" }),
        Json::Int(int) => contents.push_str(&int.to_string()),
        Json::Str(this_text) => write_str(contents, this_text),
        Json::List(items) => {
            contents.push('[');
            for (index, item) in items.iter().enumerate() {
                if index != 0 {
                    contents.push(',');
                }
                write(contents, item);
            }
            contents.push(']');
        }
        Json::Map(fields) => {
            contents.push('{');
            for (index, (k, item)) in fields.iter().enumerate() {
                if index != 0 {
                    contents.push(',');
                }
                write_str(contents, k);
                contents.push(':');
                write(contents, item);
            }
            contents.push('}');
        }
    }
}

fn enum_domain(values: impl IntoIterator<Item = &'static str>) -> Json {
    Json::Map(BTreeMap::from([
        ("kind", "enum".into()),
        (
            "values",
            Json::List(values.into_iter().map(Json::from).collect()),
        ),
    ]))
}

fn file_domain(setting: &Setting) -> Json {
    let mut values: Vec<Json> = setting
        .choices
        .iter()
        .map(|choice| Json::from(choice.text))
        .collect();
    if setting.env.is_some()
        && let Some(numbers) = settings::env_numbers(setting)
    {
        for number in numbers {
            let contents = Json::Str(number.to_string());
            if !values.contains(&contents) {
                values.push(contents);
            }
        }
    }
    Json::Map(BTreeMap::from([
        ("kind", "enum".into()),
        ("values", Json::List(values)),
    ]))
}

fn int_domain() -> Json {
    Json::Map(BTreeMap::from([
        ("kind", "int".into()),
        ("max", Json::Int(1_000_000)),
        ("min", Json::Int(0)),
        ("step", Json::Int(1)),
    ]))
}

fn texts(items: &[&'static str]) -> Json {
    Json::List(items.iter().copied().map(Json::from).collect())
}

struct Ini {
    file: &'static str,
    section: &'static str,
}

struct Consumer {
    scope: &'static str,
    route: &'static str,
    test: &'static str,
}

struct Row {
    key: &'static str,
    label: String,
    page: &'static str,
    group: &'static str,
    order: i64,
    tier: &'static str,
    surfaces: &'static [&'static str],
    owner: &'static str,
    ini: Option<Ini>,
    env: Option<&'static str>,
    codec: &'static str,
    lock_env: bool,
    domain: Json,
    default: Json,
    when: &'static str,
    reason: Option<&'static str>,
    preset: bool,
    rebuilds_shaders: bool,
    consumer: Consumer,
}

impl Row {
    fn json(self) -> Json {
        let mut table_row = BTreeMap::from([
            ("key", self.key.into()),
            ("help", Json::Str(format!("{}.help", self.label))),
            ("label", Json::Str(self.label)),
            ("page", self.page.into()),
            ("group", self.group.into()),
            ("order", Json::Int(self.order)),
            ("tier", self.tier.into()),
            ("surfaces", texts(self.surfaces)),
            ("owner", self.owner.into()),
            ("codec", self.codec.into()),
            ("lock_env", Json::Bool(self.lock_env)),
            ("domain", self.domain),
            ("default", self.default),
            ("default_by", Json::List(Vec::new())),
            ("when", self.when.into()),
            ("preset", Json::Bool(self.preset)),
            ("rebuilds_shaders", Json::Bool(self.rebuilds_shaders)),
            (
                "consumer_verified",
                Json::Map(BTreeMap::from([
                    (
                        "id",
                        Json::Str(format!("{}.{}", self.consumer.scope, self.key)),
                    ),
                    ("route", self.consumer.route.into()),
                    ("test", self.consumer.test.into()),
                ])),
            ),
        ]);
        if let Some(ini) = self.ini {
            table_row.insert(
                "ini",
                Json::Map(BTreeMap::from([
                    ("file", ini.file.into()),
                    ("section", ini.section.into()),
                    ("key", self.key.into()),
                ])),
            );
        }
        if let Some(environment) = self.env {
            table_row.insert("env", environment.into());
        }
        if let Some(reason) = self.reason {
            table_row.insert("reason", reason.into());
        }
        Json::Map(table_row)
    }
}

fn when_text(when: When) -> &'static str {
    match when {
        When::Now => "now",
        When::Reset => "reset",
        When::Start(_) => "start",
    }
}

fn shader_switch(environment: Option<&str>) -> bool {
    environment.is_some_and(|this_environment| SWITCHES.contains(&this_environment))
}

fn file_default(setting: &Setting) -> Json {
    let Some(contents) = setting.target.layer_default() else {
        return Json::Null;
    };
    setting
        .choices
        .iter()
        .find(|choice| {
            choice.text.eq_ignore_ascii_case(contents)
                || contents.strip_suffix(" EV") == Some(choice.text)
        })
        .map_or(Json::Null, |this_choices| this_choices.text.into())
}

fn file_row(order: usize, setting: &Setting) -> Row {
    let (page, group, tier) = match setting.page {
        Page::Picture => match settings::layout_tab(setting.key) {
            Some(tab) => ("picture", tab, "simple"),
            None => ("picture", OTHER_TAB, "advanced"),
        },
        Page::Untested => (
            "untested",
            settings::untested_tab(setting.key),
            "experimental",
        ),
    };
    let environment = setting
        .env
        .filter(|_| settings::env_takes_every_choice(setting));
    Row {
        key: setting.key,
        label: setting.key.to_owned(),
        page,
        group,
        order: order as i64,
        tier,
        surfaces: &["launcher", "f10"],
        owner: "game",
        ini: Some(Ini {
            file: "game_settings",
            section: settings::section_of(setting.page),
        }),
        env: environment,
        codec: "literal",
        lock_env: environment.is_some() && settings::env_locks(setting),
        domain: if environment.is_some() {
            file_domain(setting)
        } else {
            enum_domain(setting.choices.iter().map(|choice| choice.text))
        },
        default: file_default(setting),
        when: if settings::restarts_title(setting) {
            "start"
        } else {
            when_text(setting.when)
        },
        reason: None,
        preset: setting.target != Target::Language,
        rebuilds_shaders: shader_switch(setting.env),
        consumer: Consumer {
            scope: "game",
            route: "game",
            test: "every_choice_reaches_its_readers",
        },
    }
}

fn menu_variable(lookup_key: &str) -> Option<fn(&str) -> Option<&'static str>> {
    MENU_VARS
        .iter()
        .find(|(k, _, _)| *k == lookup_key)
        .map(|(_, _, destination)| *destination)
}

fn literal(start_row: &StartRow, destination: fn(&str) -> Option<&'static str>) -> bool {
    start_row
        .values
        .iter()
        .filter(|value| !value.is_empty())
        .all(|&value| {
            destination(value) == Some(value)
                || (destination(value).is_none() && start_row.default == Some(value))
        })
}

fn start_row(order: usize, this_start_row: StartRow) -> Row {
    let (group, tier) = match settings::layout_tab(&format!("+{}", this_start_row.key)) {
        Some(tab) => (tab, "simple"),
        None => (OTHER_TAB, "advanced"),
    };
    let menu = menu_variable(this_start_row.key);
    let environment = this_start_row
        .variable
        .filter(|_| menu.is_none_or(|destination| literal(&this_start_row, destination)));
    let (holder, file) = if this_start_row.menu_file {
        ("ui", "ui")
    } else {
        ("bindings", "controls")
    };
    Row {
        key: this_start_row.key,
        label: this_start_row.key.to_owned(),
        page: "start",
        group,
        order: order as i64,
        tier,
        surfaces: if this_start_row.kept {
            &["launcher", "f10"]
        } else {
            &["f10"]
        },
        owner: holder,
        ini: this_start_row.kept.then_some(Ini { file, section: "" }),
        env: environment,
        codec: "literal",
        lock_env: environment.is_some() && this_start_row.first == environment,
        domain: enum_domain(
            this_start_row
                .values
                .iter()
                .copied()
                .filter(|value| !value.is_empty()),
        ),
        default: this_start_row.default.into(),
        when: if this_start_row.live { "now" } else { "start" },
        reason: None,
        preset: false,
        rebuilds_shaders: shader_switch(environment),
        consumer: Consumer {
            scope: holder,
            route: if this_start_row.menu_file {
                "ui"
            } else {
                "game"
            },
            test: if menu.is_some() {
                "menu_variables_take_kept_values_literally"
            } else {
                "start_rows_reach_their_readers"
            },
        },
    }
}

fn frame_cap_row(order: usize) -> Row {
    Row {
        key: "frame_cap",
        label: "fps.shown".to_owned(),
        page: "start",
        group: FRAME_CAP_TAB,
        order: order as i64,
        tier: "advanced",
        surfaces: &["launcher", "f10"],
        owner: "options",
        ini: Some(Ini {
            file: "options",
            section: "",
        }),
        env: Some(ENV),
        codec: "shown_fps",
        lock_env: true,
        domain: Json::Map(BTreeMap::from([
            ("kind", "text".into()),
            ("max_bytes", Json::Int(8)),
        ])),
        default: "off".into(),
        when: "start",
        reason: Some("fps.start"),
        preset: true,
        rebuilds_shaders: false,
        consumer: Consumer {
            scope: "gpu",
            route: "env",
            test: "cap_reaches_sleep",
        },
    }
}

const NO_READER: [&str; 4] = [
    "desired_fps",
    "graphics_quality_preset",
    "sharpen_intensity",
    "texture_quality",
];

fn rows() -> Vec<Row> {
    let mut table_rows: Vec<Row> = SETTINGS
        .iter()
        .filter(|setting| !NO_READER.contains(&setting.key))
        .enumerate()
        .map(|(index, setting)| file_row(index, setting))
        .collect();
    let starts = settings::start_rows();
    table_rows.extend(
        starts
            .into_iter()
            .enumerate()
            .map(|(index, begin)| start_row(index, begin)),
    );
    table_rows.push(frame_cap_row(30));
    table_rows.sort_by_key(|table_row| table_row.key);
    table_rows
}

const BOOL_FACTS: [&str; 26] = [
    "assets",
    "budget_low",
    "budget_safe",
    "cap_collision",
    "compatible_upscaler",
    "duplicate_chord",
    "external_cap",
    "force_sync",
    "hdr_capable",
    "hdr_requested",
    "heavy",
    "mouse",
    "reflex_forced",
    "rtss",
    "rtx50",
    "smooth_motion",
    "static_limit",
    "supported",
    "tearing",
    "unknown_menu",
    "unlock_verified",
    "unsupported_sync",
    "unverified_reader",
    "vectors",
    "xefg",
    "xell_exclusive",
];
const COUNT_FACTS: [&str; 7] = [
    "base",
    "dxgi_owners",
    "hz",
    "max_multiplier",
    "owners",
    "vram_mib",
    "winmm_owners",
];

fn facts() -> Json {
    let bool_domain = || Json::Map(BTreeMap::from([("kind", "bool".into())]));
    Json::Map(
        BOOL_FACTS
            .iter()
            .map(|&bool_fact| (bool_fact, bool_domain()))
            .chain(
                COUNT_FACTS
                    .iter()
                    .map(|&count_fact| (count_fact, int_domain())),
            )
            .collect(),
    )
}

fn document() -> Json {
    Json::Map(BTreeMap::from([
        ("format", FORMAT.into()),
        ("major", Json::Int(MAJOR)),
        ("minor", Json::Int(MINOR)),
        ("policy", Json::Int(POLICY)),
        ("release", env!("CARGO_PKG_VERSION").into()),
        ("commit", COMMIT.into()),
        (
            "settings",
            Json::List(rows().into_iter().map(Row::json).collect()),
        ),
        ("facts", facts()),
    ]))
}

/// The schema as canonical JSON text, ending in one LF.
pub fn render() -> String {
    let mut output = String::new();
    write(&mut output, &document());
    output.push('\n');
    output
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rendered_rows() -> Vec<BTreeMap<&'static str, Json>> {
        rows()
            .into_iter()
            .map(|item| match item.json() {
                Json::Map(this_map) => this_map,
                another => panic!("{another:?}"),
            })
            .collect()
    }

    fn row(lookup_key: &str) -> BTreeMap<&'static str, Json> {
        rendered_rows()
            .into_iter()
            .find(|item| item["key"] == Json::from(lookup_key))
            .unwrap_or_else(|| panic!("{lookup_key}"))
    }

    fn text(table_row: &BTreeMap<&'static str, Json>, this_text: &str) -> String {
        match &table_row[this_text] {
            Json::Str(s) => s.clone(),
            another => panic!("{this_text}: {another:?}"),
        }
    }

    fn id(contents: &str) -> bool {
        (1..=96).contains(&contents.len())
            && contents.as_bytes()[0].is_ascii_lowercase()
            && contents.bytes().all(|byte| {
                byte.is_ascii_lowercase() || byte.is_ascii_digit() || b"_.-".contains(&byte)
            })
    }

    #[test]
    fn every_setting_appears_exactly_once() {
        let table_rows = rows();
        let keys: Vec<&str> = table_rows.iter().map(|table_row| table_row.key).collect();
        let starts = velo_hle::settings::start_rows();
        let standalone = ["frame_cap"];
        assert_eq!(
            keys.len(),
            SETTINGS.len() - NO_READER.len() + starts.len() + standalone.len()
        );
        for setting in SETTINGS {
            assert_eq!(
                keys.contains(&setting.key),
                !NO_READER.contains(&setting.key),
                "{}",
                setting.key
            );
        }
        for begin in &starts {
            assert!(keys.contains(&begin.key), "{}", begin.key);
        }
        for lookup_key in standalone {
            assert!(keys.contains(&lookup_key), "{lookup_key}");
        }
        assert!(keys.windows(2).all(|pair| pair[0] < pair[1]));
    }

    #[test]
    fn only_rows_without_a_reader_are_left_out() {
        let unread: Vec<&str> = SETTINGS
            .iter()
            .filter(|setting| setting.about.contains("no reader"))
            .map(|setting| setting.key)
            .collect();
        assert_eq!(unread.len(), NO_READER.len());
        assert!(NO_READER.iter().all(|no_reader| unread.contains(no_reader)));
        assert!(
            !rendered_rows()
                .iter()
                .any(|item| item["key"] == Json::from("desired_fps"))
        );
    }

    #[test]
    fn rows_follow_the_strict_v1_rules() {
        let required = [
            "codec",
            "consumer_verified",
            "default",
            "default_by",
            "domain",
            "group",
            "help",
            "key",
            "label",
            "lock_env",
            "order",
            "owner",
            "page",
            "preset",
            "rebuilds_shaders",
            "surfaces",
            "tier",
            "when",
        ];
        let mut consumers = Vec::new();
        let mut envs = Vec::new();
        let mut places = Vec::new();
        for table_row in rendered_rows() {
            let keys: Vec<&str> = table_row.keys().copied().collect();
            assert!(
                required
                    .iter()
                    .all(|this_required| keys.contains(this_required)),
                "{keys:?}"
            );
            assert!(
                keys.iter().all(|lookup_key| required.contains(lookup_key)
                    || ["ini", "env", "reason"].contains(lookup_key)),
                "{keys:?}"
            );
            for item in ["key", "label", "help", "page", "group"] {
                assert!(
                    id(&text(&table_row, item)),
                    "{item} {}",
                    text(&table_row, item)
                );
            }
            assert!(
                ["simple", "advanced", "experimental"].contains(&text(&table_row, "tier").as_str())
            );
            assert!(["now", "reset", "start"].contains(&text(&table_row, "when").as_str()));
            assert!(["literal", "shown_fps"].contains(&text(&table_row, "codec").as_str()));
            let owner = text(&table_row, "owner");
            assert!(["game", "options", "bindings", "ui"].contains(&owner.as_str()));
            let Json::List(surfaces) = &table_row["surfaces"] else {
                panic!("surfaces")
            };
            assert!(
                !surfaces.is_empty()
                    && surfaces.iter().all(
                        |surface| [Json::from("launcher"), Json::from("f10")].contains(surface)
                    )
            );
            let Json::Map(consumer) = &table_row["consumer_verified"] else {
                panic!("consumer")
            };
            assert_eq!(
                consumer.keys().copied().collect::<Vec<_>>(),
                ["id", "route", "test"]
            );
            assert!(id(&text(consumer, "id")) && id(&text(consumer, "test")));
            assert!(
                ["game", "env", "arg", "driver", "ui"].contains(&text(consumer, "route").as_str())
            );
            consumers.push(text(consumer, "id"));
            let Json::Map(domain) = &table_row["domain"] else {
                panic!("domain")
            };
            match (&domain["kind"], &table_row["default"]) {
                (Json::Str(k), Json::Null) => assert!(k == "enum" || k == "text"),
                (Json::Str(k), default) if k == "enum" => {
                    let Json::List(values) = &domain["values"] else {
                        panic!("values")
                    };
                    assert!(
                        values.contains(default),
                        "{} {default:?}",
                        text(&table_row, "key")
                    );
                    let mut distinct = values.clone();
                    distinct.dedup();
                    assert_eq!(distinct.len(), values.len());
                }
                (Json::Str(k), Json::Str(_)) => assert_eq!(k, "text"),
                another => panic!("{another:?}"),
            }
            if let Some(Json::Str(environment)) = table_row.get("env") {
                assert!(
                    environment.starts_with("VELO_")
                        && environment.bytes().all(|byte| byte.is_ascii_uppercase()
                            || byte.is_ascii_digit()
                            || byte == b'_')
                );
                envs.push(environment.clone());
            } else {
                assert_eq!(table_row["lock_env"], Json::Bool(false));
            }
            if let Some(Json::Map(ini)) = table_row.get("ini") {
                let file = text(ini, "file");
                assert!(matches!(
                    (owner.as_str(), file.as_str()),
                    ("options", "options")
                        | ("game", "game_settings")
                        | ("bindings", "bindings" | "controls")
                        | ("ui", "ui")
                ));
                places.push((file, text(ini, "section"), text(ini, "key")));
            }
        }
        for list in [&mut consumers, &mut envs] {
            let total = list.len();
            list.sort();
            list.dedup();
            assert_eq!(list.len(), total);
        }
        let total = places.len();
        places.sort();
        places.dedup();
        assert_eq!(places.len(), total);
    }

    #[test]
    fn frame_cap_row_is_exact() {
        let mut output = String::new();
        write(&mut output, &frame_cap_row(30).json());
        assert_eq!(
            output,
            "{\"codec\":\"shown_fps\",\"consumer_verified\":{\"id\":\"gpu.frame_cap\",\"route\":\"env\",\"test\":\"cap_reaches_sleep\"},\"default\":\"off\",\"default_by\":[],\"domain\":{\"kind\":\"text\",\"max_bytes\":8},\"env\":\"VELO_FRAME_CAP\",\"group\":\"look.tab.frames\",\"help\":\"fps.shown.help\",\"ini\":{\"file\":\"options\",\"key\":\"frame_cap\",\"section\":\"\"},\"key\":\"frame_cap\",\"label\":\"fps.shown\",\"lock_env\":true,\"order\":30,\"owner\":\"options\",\"page\":\"start\",\"preset\":true,\"reason\":\"fps.start\",\"rebuilds_shaders\":false,\"surfaces\":[\"launcher\",\"f10\"],\"tier\":\"advanced\",\"when\":\"start\"}"
        );
    }

    #[test]
    fn metadata_matches_the_live_readers() {
        for lookup_key in [
            "tessellation",
            "tree_tessellation_enabled",
            "water_tessellation_quality",
            "frame_generator",
        ] {
            assert_eq!(text(&row(lookup_key), "when"), "start", "{lookup_key}");
        }
        assert_eq!(row("panel_scale")["default"], Json::from("100"));
        for lookup_key in [
            "mixed_input",
            "depth_of_field",
            "panel_scale",
            "display_mode",
            "sensitivity",
        ] {
            assert_eq!(text(&row(lookup_key), "when"), "now", "{lookup_key}");
        }
        assert_eq!(text(&row("fg_backend"), "when"), "start");
        assert_eq!(
            row("depth_of_field").get("env"),
            Some(&Json::from("VELO_DOF"))
        );
        assert_eq!(row("mixed_input")["default"], Json::Null);
        for lookup_key in ["advisor", "perf_overlay"] {
            let row_result = row(lookup_key);
            assert_eq!(
                (row_result.get("env"), &row_result["lock_env"]),
                (None, &Json::Bool(false)),
                "{lookup_key}"
            );
            assert_eq!(
                row_result
                    .get("ini")
                    .map(|i| matches!(i, Json::Map(m) if m["file"] == Json::from("ui"))),
                Some(true)
            );
        }
        assert_eq!(row("exposure")["default"], Json::from("0.0"));
        assert_eq!(row("rr_preset")["default"], Json::from("f"));
        assert_eq!(row("upscaler")["default"], Json::Null);
        let allowance = row("stream_budget");
        assert_eq!(
            (allowance.get("env"), &allowance["default"]),
            (None, &Json::Null)
        );
        let Json::Map(domain) = &allowance["domain"] else {
            panic!("domain")
        };
        assert!(!matches!(&domain["values"], Json::List(v) if v.contains(&Json::from(""))));
        let displayed = row("panel_shown");
        assert_eq!(
            (displayed.get("ini"), &displayed["surfaces"]),
            (None, &texts(&["f10"]))
        );
        let sens = row("sensitivity");
        assert_eq!(
            (sens.get("env"), text(&sens, "owner"), &sens["default"]),
            (
                Some(&Json::from("VELO_MOUSE_SENS")),
                "bindings".to_owned(),
                &Json::from("1")
            )
        );
        let header = row("hdr_tonemap");
        assert_eq!(header["lock_env"], Json::Bool(false));
        assert_eq!(row("frame_rate")["lock_env"], Json::Bool(true));
        assert_eq!(row("depth_of_field")["lock_env"], Json::Bool(false));
        assert_eq!(row("sensitivity")["lock_env"], Json::Bool(true));
    }

    #[test]
    fn the_frame_rate_domain_takes_every_value_its_variable_decodes() {
        let definition = velo_game::settings::SETTINGS
            .iter()
            .find(|setting| setting.key == "frame_rate")
            .expect("frame_rate");
        let Json::Map(domain) = &row("frame_rate")["domain"] else {
            panic!("domain")
        };
        let Json::List(values) = &domain["values"] else {
            panic!("values")
        };
        let texts: Vec<String> = values
            .iter()
            .map(|value| match value {
                Json::Str(this_text) => this_text.clone(),
                another => panic!("{another:?}"),
            })
            .collect();
        for choice in definition.choices {
            assert!(
                texts.iter().any(|this_text| this_text == choice.text),
                "{}",
                choice.text
            );
        }
        for index in 0..=1000u32 {
            assert!(texts.contains(&index.to_string()), "{index}");
        }
        assert!(
            texts
                .iter()
                .all(|this_text| velo_hle::settings::env_value(definition, this_text).is_some()),
            "{texts:?}"
        );
        for outside in ["1001", "-1", "abc", "69.5"] {
            assert!(!texts.iter().any(|this_text| this_text == outside));
            assert_eq!(
                velo_hle::settings::env_value(definition, outside),
                None,
                "{outside}"
            );
        }
        assert_eq!(velo_hle::settings::env_value(definition, "69"), Some(69.0));
        assert_eq!(velo_hle::settings::env_value(definition, "0"), Some(1000.0));
    }

    #[test]
    fn menu_variables_take_kept_values_literally() {
        let starts = velo_hle::settings::start_rows();
        let mut translated = Vec::new();
        for (lookup_key, var, destination) in crate::run::MENU_VARS {
            let this_starts = starts
                .iter()
                .find(|begin| begin.key == lookup_key)
                .unwrap_or_else(|| panic!("{lookup_key}"));
            assert_eq!(this_starts.variable, Some(var), "{lookup_key}");
            if !literal(this_starts, destination) {
                translated.push(lookup_key);
            }
        }
        assert_eq!(translated, ["perf_overlay", "advisor"]);
        let advisor = starts
            .iter()
            .find(|begin| begin.key == "advisor")
            .expect("advisor");
        let (_, var, destination) = crate::run::MENU_VARS
            .iter()
            .find(|(k, _, _)| *k == "advisor")
            .expect("advisor");
        assert_eq!(
            (*var, destination("0"), destination("1")),
            ("VELO_NO_ADVISOR", Some("1"), None)
        );
        assert_eq!(advisor.default, Some("1"));
    }

    #[test]
    fn output_is_canonical_json() {
        let contents = render();
        assert!(contents.starts_with(&format!(
            "{{\"commit\":\"{COMMIT}\",\"facts\":{{\"assets\":{{\"kind\":\"bool\"}},"
        )));
        assert!(contents.contains(
            "\"format\":\"velo.settings\",\"major\":1,\"minor\":0,\"policy\":1,\"release\":\""
        ));
        assert!(contents.ends_with("]}\n"));
        assert!(!COMMIT.is_empty());
        assert_eq!(contents.matches('\n').count(), 1);
        assert!(!contents.starts_with('\u{feff}'));
        assert_eq!(contents, render());
        let mut escaped = String::new();
        write_str(&mut escaped, "a\"b\\c\nd\u{1}é");
        assert_eq!(escaped, "\"a\\\"b\\\\c\\nd\\u0001é\"");
    }
}
