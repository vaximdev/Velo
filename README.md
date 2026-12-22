<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="launcher/assets/brand/velo-logo.png">
    <img src="launcher/assets/brand/velo-logo-dark.png" alt="Velo" width="420">
  </picture>
</p>

<p align="center">
  <a href="https://discord.gg/65jzKpxtFP"><b>Join our Discord</b></a>
</p>

# Velo

Velo is a Windows x64 compatibility and translation runtime for Xbox Series (GDK) titles, with its own desktop launcher.

No game files are included. You need your own legally owned Xbox Series (GDK) title directory.

## Getting started

1. Build Velo (see below) and keep `velo-launcher.exe` beside the `bin` folder that holds `velo.exe`.
2. Open `velo-launcher.exe` and select your title directory. It contains `MicrosoftGame.config` or the title executable.
3. Choose a quality preset and click **Play**.

Press **F10** in-game to open settings. The launcher and the F10 menu share `velo.toml`.

## Building

You need Windows 10 or 11 x64, the Visual Studio 2022 C++ build tools, the Windows SDK and Rust 1.98.1 (pinned in `rust-toolchain.toml`).

```powershell
cargo test --workspace --locked

# Keeps your user folder out of the finished programs.
$paths = "--remap-path-prefix=$env:USERPROFILE=home -C link-arg=/PDBALTPATH:%_PDB%"

$env:RUSTFLAGS = "-C target-cpu=x86-64-v3 $paths"
cargo build --profile dist --locked --target x86_64-pc-windows-msvc -p velo

$env:RUSTFLAGS = "-C target-feature=+crt-static $paths"
Set-Location launcher
cargo test --workspace --locked
cargo build --release --locked --target x86_64-pc-windows-msvc -p velo-launcher
```

## Updates

Velo has no release server yet, so the launcher's update check has nothing to contact. Its addresses in `launcher/apps/velo-launcher/src/updater.rs` are deliberate placeholders. Point them at your own releases page once you have one.

## License

Velo is free software under the GNU General Public License, version 3 or later. See [LICENSE](LICENSE). It is a modified version of an existing GPL project. [CREDITS.md](CREDITS.md) names the original authors and says what changed.
