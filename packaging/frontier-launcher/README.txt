velo v0.6.0
Windows x64 runtime for Xbox Series (GDK) titles
================================================

================================================================================
!!! REQUIRED FOR NVIDIA GPUS -- BUILD WILL NOT WORK WITHOUT THIS !!!
================================================================================
NVIDIA GPUs MUST have the 2048 MiB shader heap profile (`nv-profile --mb 2048`)
applied before playing. Without it, this build WILL NOT WORK PROPERLY (expect
crashes / 0x887A0005 Device Lost, broken rendering, or pipeline failures).

- Automatic setup (1 click): The launcher and runtime apply it automatically on
  first launch via ONE Windows Administrator (UAC) prompt -- DO NOT CLICK NO.
- Manual fallback (run in an Administrator PowerShell, replacing the folder
  with the actual folder where you extracted this release):

    Set-Location -LiteralPath "<your-extracted-folder>\bin"
    .\velo.exe nv-profile --mb 2048

- CPU-specific binaries: If your PC runs bin\velo-znver5.exe (AMD Zen 5) or
  bin\velo-alderlake.exe (Intel Alder Lake+), you can run that executable
  directly (for example `.\velo-znver5.exe nv-profile --mb 2048`). Running
  `nv-profile --mb 2048` automatically registers the running binary AND any
  sibling velo*.exe binaries in the same bin\ folder.
================================================================================

Use your own legally obtained title directory containing MicrosoftGame.config,
the title executable and its data archives.

Upgrading from v0.5.x
---------------------
Extract v0.6.0 into a fresh folder. Copy data\, game-dir.txt, options.ini,
bindings.ini and env.ini from the old install. Leave cache-w5-experimental\
behind. The first launch fills cache-v06\ using four packfiles: shaders.data,
shaders.index, blobs.data and blobs.index. Later starts reuse them.

Up-to-Date NVIDIA Drivers Required
----------------------------------
If you use an NVIDIA GPU, install up-to-date NVIDIA drivers before running
this build. Outdated drivers can cause crashes, DLSS / Frame Generation errors,
or visual artifacts.

Driver and Memory Checks
------------------------
Driver & XMP/EXPO checks default to on in the Windows launcher's Diagnostics
options. Disable via `system_checks = off` in options.ini.

Quick Start
-----------
1. Open velo-launcher.exe, select your title folder, choose a hardware profile
   and click Play. PS5 Pro uses the monitor's native resolution, uncapped FPS
   and Balanced DLSS Ray Reconstruction. You can also use launcher.cmd.
2. On NVIDIA GPUs, approve the one-time Administrator prompt to apply the
   required 2048 MiB shader heap (`nv-profile --mb 2048`). Do not click No --
   see the REQUIRED FOR NVIDIA GPUS box at the top for manual instructions.
3. Press F10 for the Quick Side Panel or Shift+F10 for the Classic Menu.
   Keyboard, mouse and controller work together in Auto. Button icons follow
   the last device used (#66). USB DualSense plays Pad-group sounds on the
   controller speaker (#132).

Memory mode (Performance tab)
-----------------------------
- `Auto` (`low_memory = off`, default): full shader prewarm. On systems with 32 GiB
  of detected RAM or less, the launcher disables retention of blocking
  graphics pipelines and keeps the drawn-pipeline policy. At 16 GiB or less,
  it sets `MIMALLOC_PURGE_DELAY=10`.
- `Low RAM` (`low_memory = on`): saves extra RAM (~0.5-1 GB) for 16 GB PCs by
  trimming prewarm and streaming caches; may add slight pop-in or load
  hitches. It sets `VELO_PREWARM_TIER=essential`, `VELO_KEEP_DRAWN_PIPELINES=1`,
  `VELO_KEEP_LASTING_PIPELINES=0`, `VELO_SHED_DXIL=1`,
  `VELO_INFLATE_CACHE_MB=0`, `VELO_TEX_UPLOAD_BOUND_MB=64`,
  `VELO_COPY_SLABS_MB=64`, `VELO_WC_KEEP=16` and `MIMALLOC_PURGE_DELAY=10`.
- Applies at the next start. Quality presets never change it, and the old
  `memory_saver` key is still read but does nothing. A value for any of these
  variables in the shell or `env.ini` wins; an empty `env.ini` value leaves it
  to the engine. The launch window prints the active mode and values.

DLSS Multi Frame Generation
---------------------------
With mfg_unlocker = auto, the launcher requests an external unlocker on
non-RTX-50 cards only for saved 2x or higher DLSS frame generation with
the Streamline backend and runtime. It looks for winmm.dll or MFGUnlocker.dll
in bin\mfg and mfg, then in the velo mfg or mfg-unlocker folders
under LocalAppData. A bin\winmm.dll proxy beside velo.exe is the last candidate.
An explicit VELO_MFG_UNLOCKER_DLL selects a single file in place of the search.
Empty folders and fallback candidates alone do not trigger a conflict.
The launcher warns when a selected DLL at another path competes with
bin\winmm.dll, which another DLL can load early. Keep one proxy path.
Use mfg_unlocker = off for a bin\winmm.dll proxy that belongs to another mod.

On RTX 40 (Ada), the built-in 3x to 6x unlock works out of the box (#101).
With mfg_unlocker = auto, the launcher sets VELO_MFG_UNLOCKER=1 at 3x to
6x, and velo.exe also turns on its built-in unlocker when the variable is
unset, so a switch from 2x to 3x or 4x in F10 needs no restart and no extra
file. mfg_unlocker = off turns it off. On RTX 50, auto does not load an
unlocker DLL found on disk; Blackwell runs up to 6x natively.

For an external MFG Unlocker, install Streamline from Setup, choose DLSS as
the frame generator and choose 3x or 4x on the Game tab. Restart to load the
unlocker. On RTX 20/30, only an automatic generator can fall back to MVFG at
3x through 6x in the absence of an unlocker. An explicit DLSS choice stays
selected even if the runtime cannot produce the requested multiplier.

Notes
-----
- The launcher selects bin\velo-znver5.exe on AMD Zen 5 and bin\velo.exe
  on other supported x86-64-v3 CPUs. Override with `VELO_CPU_VARIANT` in
  `env.ini`.
- Optional plugins (`.dll` / `.asi`) can be placed in `mods\` or `bin\mods\`.
- Optional external MFG Unlocker DLLs are searched in `bin\mfg\`, `mfg\`, and
  `%LOCALAPPDATA%\velo\{mfg,mfg-unlocker}\`.
- Shader cache is stored in `%LOCALAPPDATA%\velo-epoch3-frontier\cache-v06\`,
  shared across installs, or in this install's own `cache-v06\` when that
  folder cannot be written or a pack is still moving out of it.
- Native HDR is opt-in via the Display tab (`hdr = on`); auto-updates are
  disabled; custom switches can be added as `VELO_KEY=VALUE` in `env.ini`.

Integrity and credits
---------------------
BUILD.txt identifies the build. SHA256SUMS.txt lists the packaged file hashes.
See LICENSE and THIRD-PARTY.txt for licensing and credits.
