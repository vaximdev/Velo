use ed25519_dalek::{Signer, SigningKey};
use serde_json::json;
use velo_settings::*;
fn manifest() -> Manifest {
    let h = "1".repeat(64);
    serde_json::from_value(json!({
"format":"velo.launcher","major":1,"minor":4,"release":"0.6.0","commit":"fixture","min_launcher":"0.1.0",
"required":["run-v1"],"features":["run-v1"],"binaries":{"x86-64-v3":{"path":"bin/velo.exe","sha256":h}},
"select":"cpu-variant","files":{"bin/velo.exe":h,"bin/settings-schema.json":h,"bin/conflicts.json":h},
"requires":{"always":[],"streamline":[],"skodar":[]},
"paths":{"title_hint":"game-dir.txt","options":"options.ini","game_settings":"data/1234ABCD/settings.ini","bindings":"bindings.ini","controls":"controls.ini","env":"env.ini","ui":"launcher.ini","data":"data","saves":"saves","logs":"logs","cache_default":"cache"},
"launch":{"protocol":"run-v1","cwd":"root","console":"series-x","mutex":"one","channel":0},
"catalog":{"schema":"bin/settings-schema.json","conflicts":"bin/conflicts.json","presets":[],"query":false},
"cache":{"shader_hash":h,"pack":h,"tune":h,"abi":"v1","segments":{}},
"updates":{"channel":"off"},"issues":"https://updates.velo.invalid/issues/new","extensions":{"future":[]}
})).unwrap()
}
#[test]
fn duplicate_depth_and_finite() {
    for bad in [
        r#"{"a":1,"\u0061":2}"#,
        r#"{"extensions":{"k":false,"k":true}}"#,
        "1e999",
        "NaN",
        "\u{feff}{}",
        &format!("{}0{}", "[".repeat(33), "]".repeat(33)),
    ] {
        assert!(parse::<Value>(bad.as_bytes()).is_err())
    }
    assert!(parse::<Value>(&vec![b' '; (4 << 20) + 1]).is_err())
}
#[test]
fn traversal() {
    for item in [
        "",
        "/root",
        "bin//exe",
        "bin/../exe",
        "C:/exe",
        "host:file",
        "bin\\a",
        ".. /x",
        "aux.txt",
        "./a",
        "x/",
    ] {
        assert!(!relative(item), "{item}")
    }
}
#[test]
fn signature_negotiation() {
    let mut manifest_result = manifest();
    let canonical_result = canonical(&manifest_result).unwrap();
    assert_eq!(canonical_result.last(), Some(&b'\n'));
    let signing = SigningKey::from_bytes(&[9; 32]);
    let signature = signing.sign(&canonical_result).to_bytes();
    let raw_bytes = signing.verifying_key().to_bytes();
    assert!(Manifest::signed(&canonical_result, &signature, &raw_bytes, &["run-v1"]).is_ok());
    assert!(Manifest::signed(&canonical_result, &signature, &raw_bytes, &[]).is_err());
    assert!(Manifest::signed(&canonical_result, &[0; 64], &raw_bytes, &["run-v1"]).is_err());
    manifest_result.major = 2;
    assert!(manifest_result.validate(&["run-v1"]).is_err());
    manifest_result.major = 1;
    manifest_result.requires.skodar.push("missing.dll".into());
    assert!(manifest_result.validate(&["run-v1"]).is_err())
}
#[test]
fn unknown_and_type() {
    let mut value = serde_json::to_value(manifest()).unwrap();
    value["launch"]["extra"] = json!(true);
    assert!(parse::<Manifest>(&canonical(&value).unwrap()).is_err());
    let decimal = Domain::Decimal {
        min: 0.1,
        max: 1.0,
        step: 0.1,
    };
    assert!(decimal.accepts(&json!(0.3)));
    assert!(!decimal.accepts(&json!(0.31)));
    assert!(!decimal.accepts(&json!("0.3")))
}
#[test]
fn dead_and_sparse() {
    let load_result = legacy::load().unwrap();
    for item in [
        "desired_fps",
        "max_refresh",
        "frame_pacing",
        "VELO_FRAME_PACING_FPS",
    ] {
        let mut this_preset = load_result.preset.clone();
        this_preset.set.insert(item.into(), "auto".into());
        assert!(load_result.catalog.preset(&this_preset).is_err());
        let mut this_catalog = load_result.catalog.clone();
        this_catalog.settings[0].key = item.into();
        assert!(this_catalog.validate().is_err())
    }
    let mut this_preset = load_result.preset.clone();
    let initial = Map::from([("vsync".into(), "on".into())]);
    let later =
        conflicts::patch(&load_result.catalog, &this_preset, &initial, &Map::new()).unwrap();
    assert_eq!(later["vsync"], "on");
    assert_eq!(later["frame_rate"], "unlimited");
    this_preset.unset.push("frame_rate".into());
    assert!(load_result.catalog.preset(&this_preset).is_err());
    this_preset.set.clear();
    assert_eq!(
        conflicts::patch(&load_result.catalog, &this_preset, &later, &Map::new()).unwrap(),
        initial
    );
}
#[test]
fn strict_rules() {
    let load_result = legacy::load().unwrap();
    let mut this_rules = load_result.rules.clone();
    this_rules.rules[0].when =
        serde_json::from_value(json!({"ref":"f.base","op":"in","value":[1,true]})).unwrap();
    assert!(load_result.catalog.rules(&this_rules).is_err());
    this_rules.rules[0].when = Expr::All { all: vec![] };
    this_rules.rules[0]
        .fix
        .insert("desired_fps".into(), Value::Null);
    assert!(load_result.catalog.rules(&this_rules).is_err())
}
#[test]
fn immutable_mapping() {
    let keys: Value = parse(include_bytes!("../../../contracts/keys.lock")).unwrap();
    let this_catalog = legacy::load().unwrap().catalog;
    assert_eq!(keys.as_object().unwrap().len(), this_catalog.settings.len());
    for s in this_catalog.settings {
        assert_eq!(
            keys[&s.key],
            json!({"codec":s.codec,"ini":s.ini,"owner":s.owner,"env":s.env})
        )
    }
}
#[test]
fn bounded_chain() {
    let mut load_result = legacy::load().unwrap();
    let template = load_result.rules.rules[0].clone();
    load_result.rules.rules.clear();
    for n in 0..9 {
        let mut rule = template.clone();
        rule.id = format!("link{n}");
        rule.when = serde_json::from_value(
            json!({"ref":"s.fg_target","op":"eq","value":format!("{}",n+10)}),
        )
        .unwrap();
        rule.fix = Map::from([("fg_target".into(), format!("{}", n + 11).into())]);
        load_result.rules.rules.push(rule)
    }
    let values = Map::from([("fg_target".into(), "10".into())]);
    let run = |rules: &Conflicts| {
        conflicts::solve(
            &load_result.catalog,
            rules,
            &values,
            &Map::new(),
            &Default::default(),
        )
    };
    assert!(
        run(&load_result.rules)
            .unwrap_err()
            .to_string()
            .contains("eight-pass")
    );
    load_result.rules.rules.pop();
    let run_result = run(&load_result.rules).unwrap();
    assert_eq!(run_result.changes[0].after, Some(json!("18")))
}
