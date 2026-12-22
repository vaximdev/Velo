use schemars::schema_for;
use std::fs;
use velo_settings::*;
fn main() {
    for (name, s) in [
        ("launcher-manifest", schema_for!(Manifest)),
        ("settings-schema", schema_for!(Catalog)),
        ("conflicts", schema_for!(Conflicts)),
        ("preset", schema_for!(Preset)),
    ] {
        fs::write(
            format!("contracts/v1/{name}.schema.json"),
            canonical(&s).unwrap(),
        )
        .unwrap()
    }
}
