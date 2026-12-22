use crate::*;
use std::collections::BTreeSet;
pub type Values = Map<Value>;
fn fold(mut items: impl Iterator<Item = Option<bool>>, everything: bool) -> Option<bool> {
    let mut result = Some(everything);
    for item in &mut items {
        match item {
            Some(this_item) if this_item != everything => return item,
            None => result = None,
            _ => {}
        }
    }
    result
}
impl Expr {
    pub fn eval(&self, values: &Values, this_values: &Values) -> Option<bool> {
        match self {
            Self::All { all: everything } => fold(
                everything
                    .iter()
                    .map(|this_everything| this_everything.eval(values, this_values)),
                true,
            ),
            Self::Any { any } => fold(
                any.iter()
                    .map(|this_any| this_any.eval(values, this_values)),
                false,
            ),
            Self::Not { not } => not.eval(values, this_values).map(|item| !item),
            Self::Compare {
                r#ref: k,
                op: operation,
                value,
            } => {
                let actual = if let Some(k) = k.strip_prefix("s.") {
                    values.get(k)
                } else {
                    this_values.get(k.strip_prefix("f.")?)
                };
                if operation == "known" {
                    return Some(actual.is_some());
                }
                let (first, v) = (actual?, value.as_ref()?);
                Some(match operation.as_str() {
                    "eq" => first == v,
                    "ne" => first != v,
                    "in" => v.as_array()?.contains(first),
                    "lt" => first.as_f64()? < v.as_f64()?,
                    "gt" => first.as_f64()? > v.as_f64()?,
                    "le" => first.as_f64()? <= v.as_f64()?,
                    "ge" => first.as_f64()? >= v.as_f64()?,
                    _ => return None,
                })
            }
        }
    }
}
#[derive(Debug, Clone, PartialEq)]
pub struct Change {
    pub key: String,
    pub before: Option<Value>,
    pub after: Option<Value>,
}
#[derive(Debug)]
pub struct Preview {
    pub suppressed: Vec<(String, String)>,
    pub changes: Vec<Change>,
    pub findings: Vec<String>,
    pub blockers: Vec<String>,
    pub initial_blockers: Vec<String>,
}
impl Preview {
    pub fn apply(&self, current: &mut Values, undo: bool) -> Result<()> {
        ensure!(
            undo || self.blockers.is_empty(),
            "unresolved hard conflict or missing proof"
        );
        for change in &self.changes {
            ensure!(
                current.get(&change.key)
                    == if undo {
                        change.after.as_ref()
                    } else {
                        change.before.as_ref()
                    },
                "stale proposal"
            )
        }
        for change in &self.changes {
            if let Some(v) = if undo { &change.before } else { &change.after } {
                current.insert(change.key.clone(), v.clone());
            } else {
                current.remove(&change.key);
            }
        }
        Ok(())
    }
}
pub fn solve(
    catalog: &Catalog,
    conflicts: &Conflicts,
    input: &Values,
    known_facts: &Values,
    pins: &BTreeSet<String>,
) -> Result<Preview> {
    solve_mode(catalog, conflicts, input, known_facts, pins, false)
}
pub fn solve_mode(
    catalog: &Catalog,
    conflicts: &Conflicts,
    input: &Values,
    known_facts: &Values,
    pins: &BTreeSet<String>,
    play: bool,
) -> Result<Preview> {
    catalog.validate()?;
    catalog.rules(conflicts)?;
    for (k, v) in input {
        ensure!(catalog.get(k)?.domain.accepts(v), "invalid {k}")
    }
    for (k, v) in known_facts {
        ensure!(
            catalog
                .facts
                .get(k)
                .is_some_and(|this_fact| this_fact.accepts(v)),
            "invalid fact {k}"
        )
    }
    let mut rules: Vec<_> = conflicts.rules.iter().collect();
    rules.sort_by_key(|this_rule| (this_rule.priority, &this_rule.id));
    let mut current_state = input.clone();
    let mut visited = BTreeSet::new();
    let mut findings = vec![];
    let mut suppressed = vec![];
    let mut initial_blockers = vec![];
    for iteration in 0..=8 {
        ensure!(visited.insert(canonical(&current_state)?), "rule cycle");
        let mut proposals: Map<(u32, String, Value)> = Map::new();
        let mut blockers = vec![];
        for rule in &rules {
            if rule.when.eval(&current_state, known_facts) != Some(true)
                || rule
                    .require
                    .as_ref()
                    .is_some_and(|request| request.eval(&current_state, known_facts) == Some(true))
            {
                continue;
            }
            if !findings.contains(&rule.id) {
                findings.push(rule.id.clone())
            }
            if play
                && (rule.kind == "S"
                    || (rule.kind == "R"
                        && rule.require.as_ref().is_some_and(|request| {
                            request.eval(&current_state, known_facts).is_none()
                        })))
            {
                continue;
            }
            if rule.kind != "S" {
                blockers.push(rule.id.clone())
            }
            if rule.fix.keys().any(|this_key| pins.contains(this_key)) {
                continue;
            }
            for (k, v) in &rule.fix {
                // Ownership (10) precedes support (20), pacing (30), display (40), controls (50).
                if let Some((priority, _, previous)) = proposals.get(k) {
                    if previous != v {
                        ensure!(*priority != rule.priority, "conflicting proposals for {k}");
                        let item = (rule.id.clone(), k.clone());
                        if !suppressed.contains(&item) {
                            suppressed.push(item)
                        }
                    }
                } else {
                    proposals.insert(k.clone(), (rule.priority, rule.id.clone(), v.clone()));
                }
            }
        }
        if iteration == 0 {
            initial_blockers = blockers.clone()
        }
        let earlier = current_state.clone();
        for (k, (_, _, v)) in proposals {
            if v.is_null() {
                current_state.remove(&k);
            } else {
                current_state.insert(k, v);
            }
        }
        if current_state == earlier {
            let mut changes = vec![];
            for lookup_key in input
                .keys()
                .chain(current_state.keys())
                .collect::<BTreeSet<_>>()
            {
                if input.get(lookup_key) != current_state.get(lookup_key) {
                    changes.push(Change {
                        key: lookup_key.clone(),
                        before: input.get(lookup_key).cloned(),
                        after: current_state.get(lookup_key).cloned(),
                    })
                }
            }
            return Ok(Preview {
                suppressed,
                changes,
                findings,
                blockers,
                initial_blockers,
            });
        }
    }
    bail!("eight-pass limit")
}
pub fn patch(
    catalog: &Catalog,
    this_preset: &Preset,
    values: &Values,
    this_values: &Values,
) -> Result<Values> {
    catalog.validate()?;
    catalog.preset(this_preset)?;
    ensure!(this_preset.requires.eval(values, this_values) == Some(true));
    let mut output = values.clone();
    for item in &this_preset.unset {
        output.remove(item);
    }
    output.extend(this_preset.set.clone());
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    fn map(value: Value) -> Values {
        serde_json::from_value(value).unwrap()
    }
    #[test]
    fn inventory() {
        let load_result = legacy::load().unwrap();
        for (identifier, s, f) in [
            ("fg.owner", json!({}), json!({"owners":2})),
            (
                "skodar.proxy",
                json!({"frame_generator":"skodar","streamline":"on"}),
                json!({}),
            ),
            (
                "fg.warp",
                json!({"frame_warp":"on","streamline":"on"}),
                json!({}),
            ),
            ("fg.assets", json!({"frame_generation":"2x"}), json!({})),
            (
                "fg.reflex",
                json!({"frame_generation":"2x","frame_generator":"dlss"}),
                json!({}),
            ),
            (
                "fg.hardware",
                json!({"frame_generation":"3x","frame_generator":"fsr"}),
                json!({"supported":true,"max_multiplier":4}),
            ),
            (
                "fg.unlock",
                json!({"mfg_unlocker":"on"}),
                json!({"rtx50":true}),
            ),
            (
                "fg.dynamic",
                json!({"fg_target":"auto","frame_generator":"skodar"}),
                json!({}),
            ),
            (
                "fg.sync",
                json!({"vsync":"on","frame_generation":"3x"}),
                json!({"hz":60}),
            ),
            ("fg.external", json!({}), json!({"rtss":true})),
            (
                "fg.quality",
                json!({"frame_generator":"skodar","upscaler":"dlss-rr","upscaler_mode":"quality"}),
                json!({}),
            ),
            (
                "fg.memory",
                json!({"frame_generation":"4x"}),
                json!({"vram_mib":12288}),
            ),
            (
                "fg.base",
                json!({"frame_generation":"2x"}),
                json!({"base":50,"mouse":true}),
            ),
            ("hdr.persist", json!({}), json!({"hdr_requested":true})),
            (
                "input.collision",
                json!({}),
                json!({"duplicate_chord":true}),
            ),
            ("mods.loader", json!({}), json!({"winmm_owners":2})),
            ("dead.reader", json!({}), json!({"unverified_reader":true})),
        ] {
            let solve_result = solve(
                &load_result.catalog,
                &load_result.rules,
                &map(s),
                &map(f),
                &BTreeSet::new(),
            )
            .unwrap();
            assert!(
                solve_result.findings.contains(&identifier.to_string()),
                "{identifier}"
            )
        }
    }
    #[test]
    fn undo_and_pin() {
        let load_result = legacy::load().unwrap();
        let initial = map(json!({"frame_generator":"skodar","streamline":"on"}));
        let mut this_orig = initial.clone();
        let chosen_plan = solve(
            &load_result.catalog,
            &load_result.rules,
            &this_orig,
            &Values::new(),
            &BTreeSet::new(),
        )
        .unwrap();
        chosen_plan.apply(&mut this_orig, false).unwrap();
        assert_eq!(this_orig["streamline"], "off");
        chosen_plan.apply(&mut this_orig, true).unwrap();
        assert_eq!(this_orig, initial);
        let solve_result = solve(
            &load_result.catalog,
            &load_result.rules,
            &this_orig,
            &Values::new(),
            &BTreeSet::from(["streamline".into()]),
        )
        .unwrap();
        assert!(solve_result.apply(&mut this_orig, false).is_err());
    }
    #[test]
    fn cycle() {
        let mut load_result = legacy::load().unwrap();
        let mut this_rules = load_result
            .rules
            .rules
            .iter()
            .find(|rule| rule.id == "skodar.proxy")
            .unwrap()
            .clone();
        this_rules.id = "cycle".into();
        this_rules.when =
            serde_json::from_value(json!({"ref":"s.streamline","op":"eq","value":"off"})).unwrap();
        this_rules.fix = map(json!({"streamline":"on"}));
        load_result.rules.rules.push(this_rules);
        let map_result = map(json!({"frame_generator":"skodar","streamline":"on"}));
        assert!(
            solve(
                &load_result.catalog,
                &load_result.rules,
                &map_result,
                &Values::new(),
                &BTreeSet::new()
            )
            .unwrap_err()
            .to_string()
            .contains("cycle")
        )
    }
}

#[test]
fn precedence_bands() {
    let mut load_result = legacy::load().unwrap();
    let rule = load_result.rules.rules[1].clone();
    let mut this_rule = rule.clone();
    this_rule.id = "second".into();
    this_rule.fix.insert("streamline".into(), "on".into());
    load_result.rules.rules = vec![rule, this_rule];
    let mapping = Map::from([
        ("streamline".into(), "on".into()),
        ("frame_generator".into(), "skodar".into()),
    ]);
    let run = |conflicts: &Conflicts| {
        solve(
            &load_result.catalog,
            conflicts,
            &mapping,
            &Map::new(),
            &Default::default(),
        )
    };
    assert!(run(&load_result.rules).is_err());
    load_result.rules.rules[1].priority = 20;
    let run_result = run(&load_result.rules).unwrap();
    assert_eq!(run_result.suppressed.len(), 1);
    assert_eq!(run_result.changes[0].after.as_ref().unwrap(), "off");
    for item in [9, 11, 40, 51] {
        load_result.rules.rules[1].priority = item;
        assert!(load_result.catalog.rules(&load_result.rules).is_err())
    }
}
