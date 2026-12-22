# v0.6.0 downloads and upgrades

Download `velo-v0.6.0-universal.zip` from [Releases](https://updates.velo.invalid/releases/tag/v0.6.0). This Windows x64 package includes the desktop launcher and both engine builds. It requires a legally obtained Xbox Series (GDK) title directory.

| Release file | Contents |
|---|---|
| `velo-v0.6.0-universal.zip` | Desktop launcher, `launcher.cmd`, `bin\velo.exe` (x86-64-v3), `bin\velo-znver5.exe` (Zen 5), runtime libraries and replacement shaders |
| `velo-v0.6.0-source-<commit>.zip` | Corresponding GPL-3.0-or-later source |
| `velo-v0.6.0-SHA256SUMS.txt` | SHA-256 hashes of release assets |

## Upgrading from v0.5.x

Extract into a fresh folder. Copy `data\`, `game-dir.txt`, `options.ini`, `bindings.ini` and `env.ini` from the old install. Start `velo-launcher.exe` or `launcher.cmd`.

The old `cache-w5-experimental\` is incompatible with v0.6.0. The first launch creates `cache-v06\` and fills the new four-file shader and pipeline packs. The shared cache lives under `%LOCALAPPDATA%\velo-epoch3-frontier\cache-v06\`, with a fallback under the install folder. Later launches reuse that cache. Compiled pipeline entries are scoped to the adapter and driver.

## Verifying a download

Run `Get-FileHash .\velo-v0.6.0-universal.zip -Algorithm SHA256` and compare it with the published checksums. Inside the zip, `BUILD.txt` identifies the engine commit and `SHA256SUMS.txt` lists the packaged file hashes.
