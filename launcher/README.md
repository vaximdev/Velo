# Velo Launcher · Xbox Series (GDK) Runtime Shell for Windows x64

The launcher keeps every setting in `velo.toml` beside `velo-launcher.exe`. On first open it imports v0.6 `options.ini`, `settings.ini`, `env.ini` and `game-dir.txt` into `velo.toml` once, archives the old files under `data/migrated-v06-<ts>/` and shows a dismissible banner. Saves are never touched.

Place `velo-launcher.exe` beside the extracted release's `bin` folder. Double-click to open setup or Home. Setup lists the games it finds, offers Browse folder… and recommends a quality preset for the detected GPU memory. The launcher has nine tabs: Home, Graphics, Display & HDR, Controls, Overlay & HUD, Experimental, Pre-Launch, Mods and Tools. Shader cache, Save Manager and Snapshots open from Tools. Use Tab or the D-pad to move, left and right to adjust, Enter or A to select, Esc or B to go back and Ctrl+F to search. Settings save when changed, and typed values commit on blur, Enter, tab switch and Play. Undo reverses the last edit while the toast is visible. If `velo.toml` changes outside the launcher, it reloads on focus or asks Reload / Keep mine when there are unsaved edits.

Tools → Desktop shortcut creates `Velo Launcher.lnk` on the Windows Desktop.

Tools → Create problem report writes a local ZIP under `reports`. Include latest save is off by default. Turn it on to include a snapshot in the next report only. The launcher takes all complete containers up to 128 KiB (including profile and settings) and the newest larger slot from the active save configuration. Each container includes its manifest and all numbered blobs under `save/<config>/<container>/v<N>/`. To restore into a clean install, close the game and copy the contents of `save/` into `data/<TitleId>/saves/0009000000000001/`, preserving the folders.

The launcher checks the snapshot’s paths, manifests and binary files for personal information. A privacy match, unsafe link, snapshot over 8 MiB or report over 16 MiB blocks the report. These checks cannot detect every personal detail in binary data. Review the ZIP before sharing it.

Close Steam first, or switch on Close Steam for me for this shortcut. If multiple accounts are present, choose the account in Tools or setup before adding it. Built-in Dusk art or optional local loose PNG/JPEG artwork supplies the five Steam images. Steam launches with `--play` and bypasses the window and UI renderer. Play checks the installation, starts a `--play` process and shows launch progress. The window minimizes once the game window opens and restores when the game exits. A crash opens a page that decodes the exit code and offers fixes such as Fix NVIDIA Shader Heap, Skip Faulting Shader(s), Switch to x86-64-v3 and Clear Shader Cache.

The Windows shell uses a waitable flip-discard swap chain with a one-frame limit, hardware D3D12, WARP and a software DIB fallback. Any draw failure other than a DXGI wait timeout drops to the next tier. Set `VELO_GUI_RENDERER=warp` or `soft` to start on a fallback path. In a headless Windows session only the smoke driver may substitute an offscreen D3D12 target when DXGI cannot present to the HWND. Its receipt reports this explicitly.

The shared UI import is pinned at `c27f9dc952069b9cb9e47f34f45e1630a4a76f06`. The integration adds checked surface and atlas versions, display-list hit publication, queue retirement and HDR contrast fixes. Run `sha256sum -c ui-rev.lock` to verify the integrated files.

## Build and test

Run these commands from the launcher source directory. The cross-build command requires cargo-xwin and the Windows SDK.

```sh
cargo test --locked --release
cargo run --locked --release --example contracts
cargo xwin build --locked --release --target x86_64-pc-windows-msvc -p velo-launcher
```

### Compatibility with v0.6

The signed v0.6 fixture binds the two executable names to the V06_V3 and V06_ZEN constants in legacy.rs. The official cut replaces both pins with the final T0 pair. The launcher delegates automatic shader tuning to the engine. Graphics → Advanced → MFG Unlocker defaults to Auto. An explicit mfg_unlocker value of 0 or 1 in the title’s menu_style.ini takes priority over Auto. With no menu choice, Auto requests the unlocker for RTX 40 at 3×–6× even if the DLL is missing. This does not install a DLL. RTX 50 uses native multi frame generation. It checks bin/mfg, mfg, then the velo mfg and mfg-unlocker folders under LocalAppData. Each folder prefers winmm.dll over MFGUnlocker.dll. The final candidate is bin/winmm.dll. VELO_MFG_UNLOCKER_DLL selects one path. Restart the game to apply. Explicit frame generators stay selected unless overridden. On RTX 20 and 30, automatic selection at 3×–6× falls back to MVFG without an unlock request or legacy bypass. If Windows Developer Mode is off while frame generation is enabled, the Home health panel links to Windows Settings. Shader prewarm in Graphics → Advanced offers Full (default) and Essential. The private launcher_prewarm_tier option overrides the shell only after an explicit edit. An env.ini override wins last. The Frontier script warns about the private key and skips it.

Graphics → Advanced → Memory mode offers Auto (`low_memory=off`, the default) and Low RAM (`low_memory=on`). Auto keeps the v0.6.0 RAM policy: full prewarm, only drawn pipelines at 32 GB or less, a 192 MiB inflate cache from 22 to 32 GB and `MIMALLOC_PURGE_DELAY=10` at 16 GB or less. Low RAM is v0.6 only. It sets `VELO_PREWARM_TIER=essential`, `VELO_KEEP_DRAWN_PIPELINES=1`, `VELO_KEEP_LASTING_PIPELINES=0`, `VELO_SHED_DXIL=1`, `VELO_INFLATE_CACHE_MB=0`, `VELO_TEX_UPLOAD_BOUND_MB=64`, `VELO_COPY_SLABS_MB=64`, `VELO_WC_KEEP=16` and `MIMALLOC_PURGE_DELAY=10` at every RAM size. Quality presets never change the mode, and the legacy `memory_saver` key does nothing. A shell value for any of these variables beats the mode, an edited Shader prewarm choice beats both, and env.ini wins last, where an empty value hands the variable back to the engine. A blank shell `MIMALLOC_PURGE_DELAY` counts as unset and a padded one is trimmed, as in Frontier. The help text says when Shader prewarm or env.ini overrides the mode. Each v0.6 launch writes the mode and its effective values to the launcher log.

The CLI accepts the following operations.

| Operation | Effect |
|---|---|
| `--gui-smoke DIR` | Exercise setup, Home, Graphics, Display & HDR, Tools and the crash page. Write ten PNGs and smoke.txt. Set VELO_SMOKE_SIZE=1024x680 for the smaller viewport. If a v0.6.0 runtime is present, verify it and copy its pinned inputs into an isolated temporary fixture. All edits, Steam files and reports stay in the fixture. To use a prepared artwork folder, set VELO_SMOKE_ART to its absolute path. |
| `--inventory` | Examine the installation beside this executable. Unsupported builds remain read-only. |
| `--play` | Validate the release and title, check conflicts, recover pending settings transactions and spawn the game. The launcher parks in a kernel wait and propagates the game's exit code. Fatal errors append to `logs/play.log.err` and open a Windows dialog. No elevation, downloads or Steam edits. |
| `--add-steam ROOT ACCOUNT32` | Select a single Steam account. Requires a closed client and velo-launcher.exe in this directory. Linux users select Proton in Steam. |
| `--report` | Write a local sanitized ZIP. No upload. |
| `--self-test --fixture v0.6.0 --no-spawn` | Check the v0.6.0 adapter, reversible proposals, pacing, migration and 20 persisted declines using scratch data. |
| `--steam-test PATH/fake-steam` | Exercise the isolated KV1 writer, repeat installation and decode all five output sizes. |
| `--report-test PATH/fake-root` | Create a bounded report from a synthetic path canary and sample exit code. |

Supply optional loose PNG or JPEG files named portrait, wide, hero, logo or icon in the launcher artwork folder, the title artwork folder or the generated art folder. The launcher center-crops covers and heroes and fits logos and icons on transparent canvases. It generates missing slots locally. Existing grid files remain untouched. No title archives are unpacked.

## Integration boundaries

* The settings crate owns the wire types, schema validation, sparse patches, tri-state rules, cap math, restart state, INI spans and receipt comparison. Validate documents with parse followed by their semantic validators. Generated JSON Schema describes structure. The Rust validators additionally enforce feature negotiation, paths, domains and cross-document references.
* The launcher's store owns locks, backups, journal recovery, replacements and filesystem checks. Only explicitly previewed configuration changes go through Apply. Keep user data and shader directories out of all transaction plans.
* The compat/v0.6 directory contains a fixture signature, public verification key and digest list. Each re-pin uses a new disposable key to attest to the local fixture. Only the public key and signature are retained. Production manifests require an independently pinned 32-byte Ed25519 public key given as 64 lowercase hex characters through VELO_RELEASE_KEY_HEX at build time. Unrecognized builds disable settings edits and the NVIDIA profile helper. Both GUI and Steam launches require verification. Keep launcher.cmd for manual fallback. Future engine releases must export matching policy and consumer evidence.
* The runtime catalog covers the selected display and pacing controls. It preserves existing settings files and skips dormant values. It cannot emulate all Frontier profile selection or prove live driver feature support. Play applies available fixes in memory. If a pinned setting prevents a fix or a hard conflict remains, Play stops and shows the conflict in Graphics. Otherwise, it checks known requirements and records unresolved runtime facts in `session.json`. The Graphics panel and Play use the same conflict preview and host facts. No FPS, game compatibility, live Steam overlay, UAC or GPU performance claim follows from fixture tests.
* The NVIDIA adapter exposes query, observe, decline and an explicit Windows fix_once operation. Callers supply a verified hardware identity and target. A declined or failed offer requires explicit retry. The interactive shell probes eligible hardware in the background. Direct play skips setup and elevation.
* Review the receipt and perform live release qualification before distribution.

## Reproducing the Frontier checks

Run `pwsh -NoProfile -File tools/frontier-v06.ps1 <runtime-repo> <output.json>` and compare the output with compat/v0.6/parity.json. The script exercises the shipped PowerShell blocks in an isolated directory without launching a title.

The v0.6 adapter keeps a preset `VELO_CACHE_DIR`, otherwise it uses `%LOCALAPPDATA%\velo-epoch3-frontier\cache-v06` with an install-local `cache-v06` fallback. On a verified v0.6 install, Home and Tools → Shader cache offer to remove `cache-w5-experimental` after a second click at least 600 ms apart and within eight seconds. Windows uses its double-click interval if longer. A cache override, link or running game blocks removal. Game-owned frame rates remain in settings.ini. The session records custom numeric values, and explicit env.ini overrides win, including removals.

Cinematic follows High End PC and keeps `sync_interval = 2` to preserve T0’s tree pop-in and flicker fix from `98f47b8` and `42e1644`. The other four presets delete `sync_interval`. A game-side preset value of `default` removes every matching assignment across sections and preserves inline comments. All five omit `desired_fps`. Switching presets resets only the launcher and game keys used by the five presets, leaving bindings, paths, HDR and saves alone.

Offline installations render the built-in procedural Dusk backdrop and Steam grid images locally, and optionally load user-provided loose PNG/JPEG files from `artwork/` or `VeloLauncher/art`.

To verify the Windows wait path, run `bash tools/play-fixture.sh` with an isolated Cargo target directory on the build machine. The last line gives the generated installation directory. The fixture signs a synthetic title with a disposable key and builds a separate test launcher. Supply `VELO_TEST_REMOVE=delete` and `VELO_UNKNOWN_PARENT=delete` to the test launcher and run `--play`. Check for code 37 and a completed session. Rebuild without the test pin for distribution.
