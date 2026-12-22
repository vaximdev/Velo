# Troubleshooting, Exit Codes & Crash Address Self-Diagnosis

Use this guide to diagnose any startup error, exit code, or mid-game crash in seconds using `Velo\logs\play.log` and `Velo\data\<title_id>\crashes.log`.

---

## 1. Quick Exit Code Lookup Table

| Exit Code (Decimal) | Hex Code | Meaning | Primary Fix |
|---|---|---|---|
| **`-2005270523`** | `0x887A0005` | `DXGI_ERROR_DEVICE_REMOVED` (GPU hung / driver reset) | **NVIDIA:** Run `velo.exe nv-profile --mb 2048` (or `1024`) as Admin.<br>**AMD / Low VRAM:** Use `series-s.cmd`, lower `stream_budget`, delete `cache-v06\`. |
| **`-2005270522`** | `0x887A0006` | `DXGI_ERROR_DEVICE_HUNG` | See section 2A. Include the removal reason and DRED output from `play.log` when reporting the hang. |
| **`-1073741819`** | `0xC0000005` | Access violation | If `crashes.log` names `amdxc64.dll` during shader compilation on Windows Radeon, see section 2B for the AMD build. |
| **`-1073740791`** | `0xC0000409` | Intentional abort (`WaterTarget: no host copy of the texture; stopping`) | **Laptops/Dual-GPU:** Force `Velo\bin\velo.exe` to **High Performance GPU** in Windows Graphics Settings.<br>**8 GB GPUs:** Use `series-s.cmd` and set `stream_budget = 2500` in `options.ini`. |
| **`-2147483645`** | `0x80000003` | Engine breakpoint / assertion (`int3`) | Check the `+0x...` offset in `Velo\data\<title_id>\crashes.log` against **Section 3** below! (Usually missing title data files or an unsupported `resolution` in `settings.ini`). |

---

## 2. Detailed Fixes for Common Errors

### A. Device removed (`0x887A0005`) or device hung (`0x887A0006`)
- **On NVIDIA GPUs:** Almost always caused by NVIDIA's default **512 MiB shader heap** filling up once ~2,200+ ray-tracing/compute pipelines are loaded right after the loading screen.
  - **Fix:** Open **PowerShell as Administrator** and run one command:
    ```powershell
    & "C:\path\to\Velo\bin\velo.exe" nv-profile --mb 2048
    ```
    *(Use `--mb 1024` on 8 GB cards.)* Verify it applied by running `& "C:\path\to\Velo\bin\velo.exe" nv-profile`.
  - Make sure **Resizable BAR** is enabled in BIOS and Windows **Hardware-Accelerated GPU Scheduling (HAGS)** is on.
- **NVIDIA, removal minutes into play with the shader heap already set:** the log line `no breadcrumbs (... 0x887A0004)` in older builds is *not* the reason (it only means device-removed data was off); the reason is the `0x887A0005` after it. To find which part of the layer goes with the removal, run one change at a time from a `cmd` window in the `Velo` folder, each until it crashes or clearly outlasts the usual time:
  1. `set VELO_D3D12_DRED=1` — no change in behaviour; the log then names the command and faulting address. Attach that `play.log` to the issue. If it says no list was in flight and no page fault, the device was removed outside velo's command lists: check the shader heap above first.
  2. `set VELO_BYTE_VIEWS=0` — buffer views by element instead of the 1.620 byte-offset views.
  3. `set VELO_SHADER_REPLACE=0` — no replacement shaders (first start rebuilds the affected pipelines).
  Then `series-s.cmd`. The first switch that makes the removal go away names the suspect. The log also names Windows' TDR settings (`TdrLevel`, `TdrDelay`, `TdrDdiDelay`), and warns when a GPU hang would freeze the PC or blue-screen it instead of ending the run with a device removal.
- **On AMD GPUs (e.g., RX 6700 XT / 6900 XT / 7000 / 9000):**
  - Launch with **`series-s.cmd`** first (Series X mode allocates significantly larger heaps and ray-tracing pools).
  - If a cache rebuild is needed, close the runtime and clear its active `cache-v06\` folder.
  - In `options.ini`, set `stream_budget = 2500` (for 8–12 GB cards) to prevent VRAM eviction hangs during world entry.
- **Which D3D12 runtime runs:** velo.exe asks Windows for the Agility SDK runtime in `bin\D3D12\` (1.620). If that `D3D12Core.dll` is missing, or is another version, velo uses Windows' own runtime or the file's version, and says so in the log (`D3D12 runtime: asking Windows for SDK version ...`). To bisect a device removal, `set VELO_AGILITY=0` runs on Windows' own D3D12 runtime instead (it also turns byte-offset buffer views off).

### B. `exit -1073741819` (`0xC0000005`) on AMD RX 9060 XT / RX 9070 / RX 9070 XT
- **Cause:** AMD's `amdxc64.dll` shader compiler had two null-pointer crashes on RDNA 3/4 drivers:
  1. When a buffer's `getDimensions` size query shared a uniform heap handle with the buffer's loads.
  2. When compiling pixel shader `cad3ecfdcdcf2a7d` (breakable-glass alpha prepass).
- **Fix:**
  1. Install the [v0.6.0 universal package](releases.md) and update your Radeon driver.
  2. If the same shader still fails, close the runtime and clear its active `cache-v06\` folder.
  3. Launch `series-s.cmd`.
  4. If a specific new shader hash still faults on an experimental AMD driver, you can skip it via `$env:VELO_LEAVE_OUT = '<16-char-hex-hash>'`.

### C. `exit -1073740791` (`WaterTarget: no host copy of the texture; stopping`)
- Also check your Windows **commit limit**: this title allocates far beyond physical RAM. Press `Win+R`, run `SystemPropertiesPerformance.exe` → Advanced → Virtual memory: use **System managed size**, or a custom pagefile of at least **2× your physical RAM**, on an SSD with free space. A small/disabled pagefile on 16–32 GB machines is a known cause of this exit (and of multi-second freezes while Windows expands commit).
- **Cause:** `velo` could not allocate the host D3D12 texture/readback copy for `WaterTarget` at startup.
- **Fix 1 (90% of cases — Laptops & Desktop CPUs with iGPUs like Ryzen 7000/9000 or Intel non-F):**
  - Windows routed `velo.exe` to your integrated Radeon/Intel graphics instead of your dedicated GPU!
  - Go to **Windows Settings > System > Display > Graphics**, click **Add desktop app**, browse to `Velo\bin\velo.exe`, and set it to **High Performance**.
- **Fix 2 (Tight VRAM on 6–8 GB GPUs):**
  - Use **`series-s.cmd`** (not `series-x.cmd`).
  - Edit `Velo\options.ini` and set `stream_budget = 2000` (or `2500`).
  - Close VRAM-heavy background apps (web browsers, Wallpaper Engine, hardware-accelerated overlays).

### D. `Error: no replacement shaders: none of these folders exists`
- **Cause:** You ran `velo.exe` outside the Velo runtime folder. (A source build run from `target\release\` finds `target\shader-replace` on its own; with a custom `CARGO_TARGET_DIR`, set `VELO_SHADER_REPLACE` to the repository's `target\shader-replace`.)
- **Fix:** Copy `velo.exe` into your full Velo package's **`Velo\bin\`** folder (right beside `shader-replace\`, `dlss\`, and `fsr\`), and start the game via `series-s.cmd` or `series-x.cmd`.

### E. Command Prompt Opens and Closes Immediately
- **Cause:** Either `configure.cmd` was never run (`no game-dir.txt`), `game-dir.txt` points to the wrong folder (no `MicrosoftGame.config` or title executable), `options.ini` has an invalid value (`frame_rate` accepts `menu`, `auto`, `unlimited` or `30..300`), or you double-clicked `velo.exe` directly.
- **Fix:** Run `configure.cmd` first, check `Velo\options.ini`, and run `series-s.cmd` from an open Command Prompt window to read any error message printed.
- **If the error says `options.ini: not an option: game_dir =`:** remove the `game_dir` line from `options.ini`. The launcher does not accept the game path as an `options.ini` setting; select the folder with `configure.cmd` (which writes `game-dir.txt`). When launching `velo.exe` directly, the equivalent runtime setting is the `VELO_GAME_DIR` environment variable.

---

## 3. Diagnosing `exit -2147483645` (`0x80000003`) by Exact Crash Offset

Whenever the game exits with **`-2147483645`**, open **`Velo\data\<title_id>\crashes.log`** in Notepad and look at `#0` at the end of the file:
```text
velo: unhandled exception 0x80000003 at velo-image-b99f876b74d4a77f.dll+0x3e42541
```
Match the **`+0x...`** offset after `dll` to the table below:

### `+0x3e42541` — Crashes a Few Seconds After the Title Screen
- **Registers:** `rcx = 0x1f31873945e`, `rsi = 0xf98c39ca2f0cd62a`, `rdi = 0x29db39a8e9fc1f17`
- **Exact Cause:** A required title texture database file is missing or incomplete inside your unpacked title folder, causing the title to hit an assertion breakpoint during startup.
- **Fix:** Verify your unpacked title directory is complete and undamaged, and confirm `Velo\game-dir.txt` points to the root title directory containing `MicrosoftGame.config`.

### `+0x247af2d` — Crashes Immediately at Startup (`System Init, Frame 0`) After Changing Resolution
- **Exact Cause:** On older builds, changing `resolution` away from the console preset's native output size (`3840x2160` on `series-x.cmd`, `1920x1080` on `series-s.cmd`) asserted the UI render-target pool check at `+0x247af2d`. Current builds automatically patch the retail UI pool (`+0x247AD4A` / `+0x247AD45`) for supported presets (`2560x1440`, `1920x1080`, `1664x936`, `1280x720`, plus `3440x1440`, `3840x1600`, `5120x1440`, and `5120x2160`), so this error now only triggers on older versions or unsupported custom dimensions.
- **Fix:**
  1. Update to a recent build that supports `2560x1440` / `1440p`, `1920x1080` / `1080p`, `1664x936` / `936p`, and `1280x720` / `720p` on Series X, or delete `resolution = ...` from `Velo\data\<title_id>\settings.ini` to reset to console default.
  2. You can also keep output resolution higher and lower **`Upscaler Scale`** in the `F10` menu (`Quality` / `Balanced` / `Performance`) to reduce internal rendering load.
  3. For **21:9 / 32:9 Ultrawide**, set `resolution` to `3440x1440`, `3840x1600`, `5120x1440`, or `5120x2160`.

### `+0x2219650` — Crashes During Boot Screens on Series S
- **Registers:** `rdx = rdi = 0x882000`, `r8 = rsi = 0x10000`
- **Exact Cause:** Series S mode does not support native `1920x1080` DLAA (`upscaler_mode = native`).
- **Fix:** Open `Velo\data\<title_id>\settings.ini` and change `upscaler_mode` to `quality` or `performance`, or use `series-x.cmd`.

### `+0x2237178` or `+0x2237320` — Crashes Within 1 Second (`System Init, Frame 0`)
- **Exact Cause:** Archive mount failure — one or more required title archive files are missing, corrupted, renamed, or the title executable is not located alongside its data archives.
- **Fix:** Keep the title executable in the same directory as its `MicrosoftGame.config` and archive files, then re-run `configure.cmd`.

### `+0x1ce6e13` or `+0x29defb1` — Crashes During Boot or 1–4 Minutes Into Loading Screen
- **Exact Cause:** Truncated or zero-filled title archives after an interrupted copy or extraction. The file size can still look correct.
- **Fix:** Re-verify file integrity and re-copy any corrupted archives from your original backup.

### `+0x4dcbc9d` — Crashes About 15 Seconds After Launch (`Frame: 82`)
- **Registers:** `rax = 0x17fb0`, `rbx = 0x50`, `rsi = r8 = 0x6c0`
- **Exact Cause:** The game could not set up your default playback device (it uses Windows spatial audio, `ISpatialAudioClient`, on it) and went on without an audio output. In that mode its audio mix takes the audio stream lock and returns without giving it back (a bug in the game that a console never reaches). The audio thread then waits on that lock forever, nothing empties the effect command buffers the game fills every tick, and the game breaks when one is full.
- **Fix:** Fixed in velo: the game's early return now goes through its own unlocking exit, so the game keeps running. It has no sound while it has no output, and the log says so (`audio: the title found no audio output it could use`); it may stay silent until the playback device changes or you restart the game. What may help: on the one PC where this was seen, the default playback device had never had its spatial sound set, and setting it once (**Settings → System → Sound → your device → Spatial sound → Windows Sonic for Headphones**, then back to **Off** if you like) made the game's setup succeed from then on. Which step of the setup failed there is not known.

### `+0x2215c35` or `+0x23cf683` — Freeze for 30 Seconds Followed by Crash
- **Exact Cause:** The title's 30-second hang watchdog fired because the main loop stalled (usually heavy first-time shader compilation, a disk I/O stall, or the graphics driver paging video memory while the card is out of VRAM).
- **What velo does about it:** Once a submission has been stuck for 2 s (being prepared or waiting for the card), velo keeps the watchdog fed for up to 120 s without a frame (the log says `stall: ... feeding the title's watchdog`) while one of these holds: a thread has been handing command lists to the graphics driver or waiting on the card for 2 s or more; the card's memory in use is past velo's target (the system's budget less a sixteenth of it, at least 256 MB); or the system's video memory query itself has been stuck for 2 s or more. After 5 s stuck preparing a submission with the card's memory past that target, it also trims spare card memory once per stall. A real hang still ends: the watchdog fires 30 s after those 120 s run out, and every thread's stack is printed at the kill.
- **To see what stalled:** every thread's stack is printed at the kill by default (`set VELO_STACKS_AT_KILL=0` turns it off). **To ride out a stall:** `set VELO_TITLE_WATCHDOG=0` tells the watchdog to quit (a real hang then no longer ends by itself).
- **Fix:** Simply relaunch — already-compiled pipeline blobs in `cache-v06\` are kept, so the next start picks up right where it left off. If the log shows `stall:` lines with the card's memory past velo's target before the crash, lower texture and ray tracing settings.

### `+0x4da6315` — Crash While Streaming the World (Breakpoint)
- **Exact Cause:** A streamed resource holds a pointer outside every chunk of its resource map, and the game stops at its own check. In the field this has followed damaged or partly copied game archives.
- **What velo logs (1.0.2.1):** `streamed resource map ... has a pointer ... outside its map; verify game files`, followed by the map's chunks and where each was placed, the bad pointer, where it was read and the callers. `set VELO_FIXUP_MISS_REPORT=0` turns the report off. Attach it with `zip-logs`.
- **Fix:** Verify or re-copy the game files from your original backup. If it repeats after that, delete `cache-v06\dstorage\` so the decoded results are made again.

---

## 4. Visual, Audio & Input Quirks

- **Controller / Keyboard / Mouse Doesn't Respond at Title Screen:**
  - Wait for the pipeline compilation counter at the top of the screen to finish! Input is intentionally held until all queued pipelines finish compiling.
  - If a controller still doesn't respond afterward, close **Steam** (Steam Input hijacks controllers) and **DS4Windows** (not needed — DualSense & DS4 work natively in Enhanced `velo.exe`).
- **Grey Screen After the Compilation Counter Reaches 100%:**
  - Expected and not a hang: the title is sitting on its idle screen (IIS), which renders as a plain grey screen until it receives a Start press. Press **Enter** (keyboard) or **Start**/**A** (controller) and the title menu appears. Input is *not* held at this point — the title is simply waiting, with the process mostly idle and no errors in `play.log`.
  - If the screen stays grey/black for minutes with audio playing but no picture ever appearing (no logos, no menu), that is a different fault — attach `zip-logs` (see How to Report a Bug Properly below) instead of deleting the cache.
- **1440p Monitor Shows a White Picture When Pressing `Alt+Enter` on `series-x.cmd`:**
  - Known quirk when stretching a `3840x2160` Series X swapchain via `Alt+Enter` on certain `2560x1440` displays (opening the pause menu temporarily restores it).
  - **Workaround:** Play in the normal window (Windows DWM scales it cleanly without white-out), use a third-party borderless window utility (e.g. Borderless Gaming), or run `series-s.cmd`.
- **Missing Voices / Audio During Phone Calls:**
  - **Fixed in current releases** — ported full `DECODE_CONVERT_OPUS` and `CONVERT_PCM` sample-rate conversion (`xapu.dll`) along with XMA2 overlap-buffer carry/resume (`acphal.dll` / `velo-formats`). Replace `Velo\bin\velo.exe` with the latest release.
  - *(Note: if the caller icon or subtitles shimmer/flicker while FSR Frame Generation is enabled, try toggling **Frame Generation: Off** in `F10`.)*
- **Windows Defender Flagging `velo.exe` / `velo.zip`:**
  - False positive: `velo.exe` is an unsigned Rust compatibility layer that maps and patches an Xbox PE executable in memory, which triggers generic heuristic detections. Full GPL-3.0 source is in this repository if you prefer to audit and run `cargo build --release -p velo` yourself.
- **GTX 10-Series (Pascal, e.g., GTX 1080 Ti) / Older GPUs Without DXR or Mesh Shaders:**
  - The game heavily uses DirectX 12 Ultimate features (Shader Model 6.6, hardware ray tracing / DXR, tiled resources). Cards without DXR / SM 6.6 (GTX 10-series, GTX 16-series) are not supported by Velo's GPU layer. If `logs/play.log` reports `host GPU has no mesh shaders (or no shader model 6.6)`, the host cannot create the affected translated mesh-shader pipeline; missing geometry or black areas can therefore be a hardware-capability limitation, not damaged game textures. Reinstalling the game or clearing its texture cache cannot add these D3D12 features.
- **Linux / Proton (`vkd3d-proton`):**
  - Black world geometry with working menus can indicate a missing native `d3dcompiler_47.dll`.
  - Use `VELO_PIPELINE_BLOBS=0` to diagnose warm-cache corruption on RADV. To opt into Mesa's RADV transfer queue, set `RADV_EXPERIMENTAL=transfer_queue` in the environment.
- **Custom bindings ignored:**
  - Put `bindings.ini` beside `options.ini` or set `VELO_BINDINGS_INI` in `env.ini`. `logs\play.log` records the selected file and the paths checked. Use **F10 → Controls** to edit bindings during play.
- **Pipelines compile on every launch:**
  - Confirm the log points to the same writable `cache-v06\` folder on each run. The launcher uses `%LOCALAPPDATA%\velo-epoch3-frontier\cache-v06\` or an install-local fallback. Check whether antivirus or a cleanup utility deletes the files after exit.
- **Stuck in First-Person View After an Update:**
  - It's a saved setting, not your save file: press **F7** to toggle it back, or set `first_person = off` in `data\<title_id>\settings.ini` (F10 → Picture → *First-person view* also shows its state). An accidental F7 press is the usual cause.
- **Pixelated / Blocky Shadows (Worse Above 1080p):**
  - Try in order: in-game RT Local Shadows on **Low**, `series-s.cmd` (its shadow setup differs), and F10 *Texture detail* at full. If the blocks appear only while pipelines are still compiling at launch and clear after a minute, that's pipeline warm-up, not settings. Still blocky afterwards? Attach `zip-logs` — we need the first `refused`/`dropped` lines.
  - **NVIDIA sun-shadow workaround (e.g. RTX 3080 Ti, Series X & S):** if coarse square shadow blocks persist on sunlit surfaces, set `directional_screen_space_shadow_quality = 0`, `rt_directional_shadows = low`, and `shadow_soft_shadows = low` in `data\<title_id>\settings.ini`.
- **Stutter Every 5 Seconds / Progressive Slowdown & Audio Crackle Over Time:**
  - For shader-compile hitches while driving, launch with `VELO_PIPELINE_WAIT_MS=8`, keep your Windows pagefile on an SSD with room, and check pacing data in the `F9` panel.

---

## 5. How to Report a Bug Properly (`velo zip-logs`)

If your issue isn't solved above, bundle your logs safely in one click (this **automatically strips your Windows username** from all paths!):

1. Open **PowerShell** or **Command Prompt** and run:
   ```powershell
   & "C:\path\to\Velo\bin\velo.exe" zip-logs
   ```
2. Find the generated `velo-logs-<timestamp>.zip` inside **`Velo\logs\`**.
3. Open a new issue on the repository issue tracker and attach:
   - The `velo-logs-*.zip` file
   - Your **GPU model + VRAM**, **driver version**, **CPU**, and **RAM**
   - Whether you launched **`series-s.cmd`** or **`series-x.cmd`**
