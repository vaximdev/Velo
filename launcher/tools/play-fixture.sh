#!/usr/bin/env bash
# Build an isolated signed Windows installation with a harmless synthetic title.
set -eu
dest=$(mktemp -d)
mkdir -p "$dest/bin"
key=$(mktemp)
trap 'rm -f "$key"' EXIT
openssl genpkey -algorithm Ed25519 -out "$key"
pin=$(openssl pkey -in "$key" -pubout -outform DER | tail -c 32 | od -v -An -tx1 | tr -d ' \n')
target=x86_64-pc-windows-msvc
release="${CARGO_TARGET_DIR:-target}/$target/release"
VELO_RELEASE_KEY_HEX="$pin" cargo xwin build --release --target "$target" -p velo-launcher --bin velo-launcher --example exit_fixture
cp "$release/velo-launcher.exe" "$dest/"
printf '%s\n' launcher_setup=done >"$dest/options.ini"
cp "$release/examples/exit_fixture.exe" "$dest/bin/velo.exe"
touch "$dest/title.exe"
printf '%s\n' '<Game><TitleId>1234ABCD</TitleId></Game>' > "$dest/MicrosoftGame.config"
cp compat/v0.6/{settings-schema,conflicts}.json "$dest/bin/"
printf '%s\n' VELO_FRAME_RATE=144 VELO_TEST_KEEP=x=y VELO_TEST_REMOVE= >"$dest/env.ini"
sha(){ sha256sum "$dest/bin/$1" | cut -d' ' -f1; }
jq -n --slurpfile schema "$dest/bin/settings-schema.json" --arg h "$(sha velo.exe)" --arg settings "$(sha settings-schema.json)" --arg conflicts "$(sha conflicts.json)" '{
"format":"velo.launcher","major":1,"minor":4,"release":$schema[0].release,"commit":$schema[0].commit,"min_launcher":"0.1.0",
"required":["run-v1"],"features":["run-v1"],"binaries":{"x86-64-v3":{"path":"bin/velo.exe","sha256":$h}},
"select":"cpu-variant","files":{"bin/velo.exe":$h,"bin/settings-schema.json":$h,"bin/conflicts.json":$h},
"requires":{"always":[],"streamline":[],"skodar":[]},
"paths":{"title_hint":"game-dir.txt","options":"options.ini","game_settings":"data/1234ABCD/settings.ini","bindings":"bindings.ini","controls":"controls.ini","env":"env.ini","ui":"launcher.ini","data":"data","saves":"saves","logs":"logs","cache_default":"cache"},
"launch":{"protocol":"run-v1","cwd":"root","console":"series-x","mutex":"one","channel":0},
"catalog":{"schema":"bin/settings-schema.json","conflicts":"bin/conflicts.json","presets":[],"query":false},
"cache":{"shader_hash":$h,"pack":$h,"tune":$h,"abi":"v1","segments":{}},
"updates":{"channel":"off"},"issues":"https://updates.velo.invalid/issues/new","extensions":{"future":[]}
} | .files["bin/settings-schema.json"]=$settings | .files["bin/conflicts.json"]=$conflicts' >"$dest/launcher-manifest.json"
openssl pkeyutl -sign -rawin -inkey "$key" -in "$dest/launcher-manifest.json" -out "$dest/launcher-manifest.json.sig"
echo "$dest"
