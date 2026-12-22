use crate::*;
use conflicts::Values;
use std::collections::BTreeSet;
#[derive(Clone, Debug, PartialEq)]
pub enum Provenance {
    Default,
    Preset,
    Owner,
    Cli,
    Inherited,
    EnvIni,
}
#[derive(Default)]
pub struct Layers {
    pub preset: Values,
    pub owner: Values,
    pub cli: Values,
    pub inherited: Values,
    pub env_ini: Values,
}
#[derive(Default)]
pub struct ResolvePlan {
    pub saved: Values,
    pub effective: Values,
    pub source: Map<Provenance>,
    pub pins: BTreeSet<String>,
}
pub fn resolve(catalog: &Catalog, layers: &Layers, values: &Values) -> Result<ResolvePlan> {
    catalog.validate()?;
    let mut chosen_plan = ResolvePlan::default();
    for setting in &catalog.settings {
        let default = setting
            .default_by
            .iter()
            .find(|this_default_by| this_default_by.r#if.eval(&layers.owner, values) == Some(true))
            .map_or(&setting.default, |this_default_by| &this_default_by.value);
        if !default.is_null() {
            chosen_plan
                .effective
                .insert(setting.key.clone(), default.clone());
            chosen_plan
                .source
                .insert(setting.key.clone(), Provenance::Default);
        }
    }
    for (layer, source) in [
        (&layers.preset, Provenance::Preset),
        (&layers.owner, Provenance::Owner),
        (&layers.cli, Provenance::Cli),
        (&layers.inherited, Provenance::Inherited),
        (&layers.env_ini, Provenance::EnvIni),
    ] {
        for (k, v) in layer {
            let definition = catalog.get(k)?;
            let environment = matches!(source, Provenance::Inherited | Provenance::EnvIni);
            if environment {
                ensure!(definition.env.is_some());
                if v == ""
                    || v.is_null()
                    || source == Provenance::Inherited && layers.env_ini.contains_key(k)
                {
                    continue;
                }
            }
            ensure!(
                definition.domain.accepts(v)
                    && (!matches!(source, Provenance::Preset) || definition.preset),
                "invalid {k}"
            );
            if matches!(source, Provenance::Preset | Provenance::Owner) {
                chosen_plan.saved.insert(k.clone(), v.clone());
            }
            if environment && definition.lock_env || source == Provenance::Cli {
                chosen_plan.pins.insert(k.clone());
            }
            chosen_plan.effective.insert(k.clone(), v.clone());
            chosen_plan.source.insert(k.clone(), source.clone());
        }
    }
    Ok(chosen_plan)
}
#[test]
fn precedence() {
    let this_catalog = legacy::load().unwrap().catalog;
    let mut layers = Layers::default();
    let k = "frame_rate";
    layers.owner.insert(k.into(), "60".into());
    layers.inherited.insert(k.into(), "30".into());
    layers.env_ini.insert(k.into(), "120".into());
    let resolve_result = resolve(&this_catalog, &layers, &Map::new()).unwrap();
    assert_eq!(resolve_result.effective[k], "120");
    assert_eq!(resolve_result.saved[k], "60");
    assert!(resolve_result.pins.contains(k));
    layers.env_ini.insert(k.into(), "".into());
    let resolve_result = resolve(&this_catalog, &layers, &Map::new()).unwrap();
    assert_eq!(resolve_result.effective[k], "60");
    assert!(resolve_result.pins.is_empty())
}
