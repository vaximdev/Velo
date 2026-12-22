# Frequently Asked Questions (Community Q&A)

Answers to the most common questions from Reddit and GitHub Issues.

---

### 1. Why is `velo`'s RAM usage (~10 GB) and FPS so much better than earlier builds? How does it handle UMA?
Console titles expect a 16 GB **Unified Memory Architecture (UMA)** where CPU and GPU share the same physical RAM. Earlier layers spent heavy CPU/PCIe time comparing, guarding, and mirroring memory pages every frame. `velo` avoids that overhead in four ways:
1. **Direct Graphics Heap Feed (`heapfeed.rs`):** Feeds the title's graphics heap (`0x10340000+0xae00000`) into a single GPU buffer over the async copy queue at title announcements — no page guards, no byte-by-byte CPU diffing, and no readbacks.
2. **D3D12 Tiled / Reserved Resources (`sparse.rs`):** Ray-tracing acceleration structures (BVH), triangle position pools, and streamed geometry use hardware tiled resources (`Tier 2+`), mapping physical VRAM tiles only where used.
3. **Pooled Placed Textures (`texheap.rs`):** Cuts textures from 64 MB `D3D12MemAlloc` heaps within your GPU's VRAM budget.
4. **Disk-Backed PSO Release + Hot Drawn-Pipeline Residency (`pipeline/make.rs`):** Unasked graphics pipelines are compiled once to disk blobs and immediately freed from host RAM — saving **~11.7 GB of system RAM** compared to keeping all ~95,000 PSOs resident. In v0.6.0, `velo` records only the graphics pipelines actual draws use (`drawn-pipelines.txt`) and keeps that hot subset resident from your 2nd launch onward (with an automatic 4 GiB Windows commit-headroom guard for 16–32 GB PCs; opt-out via `VELO_KEEP_DRAWN_PIPELINES=0`).

---

### 2. Is Ray Tracing on by default? What resolution does `series-s` vs `series-x` run at?
- **Ray Tracing:** **Yes!** Hardware Ray Tracing (DXR `Tier 1.1+` via `bvh.rs` / `rt.rs`) is **enabled automatically** in both `series-s` and `series-x` whenever your GPU supports hardware ray tracing.
- **Resolution:**
  - **`series-s.cmd`** outputs a `1920x1080` picture (upscaled via DLSS or FSR from internal render scale, e.g. 720p at Quality or 540p at Performance).
  - **`series-x.cmd`** defaults to `3840x2160` (4K) output (upscaled via DLSS or FSR from internal render scale, e.g. 1440p at Quality or 1080p at Performance).
  - **Playing Series X below 4K (to reduce VRAM usage):** You can set output resolution to `2560x1440` (`1440p`), `1920x1080` (`1080p`), `1664x936` (`936p`), or `1280x720` (`720p`) via **`F10` → Picture → `Resolution`** (requires restart), `settings.ini` (`resolution = 1440p`), or `$env:VELO_RESOLUTION = '1440p'`. The retail UI pool (`+0x247AD4A`) is patched automatically so HUD/menus stay scaled properly while render-target/G-buffer VRAM drops substantially. Combine with **`--card-budget <MB>`** / **`--stream-budget <MB>`** or **`Texture Detail`** in `F10` if needed.
  - When you press **`Alt + Enter`** for Borderless Fullscreen, the window stretches cleanly to fill your monitor.

---

### 3. How do I go Fullscreen?
- Press **`Alt + Enter`** at any time in-game to toggle Borderless Fullscreen.
- Or, in Enhanced `velo.exe`, set `VELO_DISPLAY_MODE=borderless` in `env.ini` to start in Borderless Fullscreen automatically every time.

---

### 4. Where are the launchers?

Download and extract the `velo-v0.6.0-universal.zip` release asset. Open `velo-launcher.exe` or `launcher.cmd`. The package also includes `configure.cmd`, `series-s.cmd` and `series-x.cmd`. Windows can hide the extensions.

---

### 5. Do I still need NVIDIA Profile Inspector? Why did Profile Inspector not stop my crashes?
- **With Enhanced `velo.exe`:** **No** — just run `& "C:\path\to\Velo\bin\velo.exe" nv-profile --mb 2048` (or `1024` on 8 GB GPUs) once from an **Administrator PowerShell**.
- **Why manual Profile Inspector failed for many people:** Early guides sometimes referenced older executable names instead of **`velo.exe`**. Adding the wrong executable name leaves `velo.exe` at the default 512 MiB heap (our startup `[advisor]` warns you if `velo.exe` is still at 512 MiB).
- **Manual NVIDIA Profile Inspector steps (if using stock `velo.exe`):**
  1. Open `nvidiaProfileInspector.exe`, click **Create new profile** (sun/star icon), name it `velo`.
  2. Enable the **Show unknown settings** filter icon (top bar) so hidden driver hex keys appear.
  3. Find **`0x001ABC0F`** and set it to **`0x80000000`** (2 GB, for 12 GB+ GPUs) or **`0x40000000`** (1 GB, for 8–10 GB GPUs).
  4. Click **Add application to current profile** and select **`Velo\bin\velo.exe`** *(ensure you pick `velo.exe`)*.
  5. Click **Apply changes** (top right).
- **If an NVIDIA device-removal crash persists after correcting the shader heap:** follow the [D3D12 device-removal diagnostics](troubleshooting-and-crashes.md#2-detailed-fixes-for-common-errors). `VELO_D3D12_DRED=1` records the command list and faulting GPU address. In older logs, `no breadcrumbs (0x887A0004)` means DRED data was unavailable; it is not necessarily the device-removal reason.

---

### 6. Why does my game crash after 5–10 minutes on an 8 GB GPU (e.g., RTX 3070 Laptop / 4060), or have random frame drops while driving?
- **Crashes after 5–10 minutes:**
  1. Verify the NVIDIA shader heap (`0x001ABC0F`) is actually applied to **`velo.exe`** (`& "C:\path\to\Velo\bin\velo.exe" nv-profile` should say `1024 MiB` or `2048 MiB`, not `512 MiB`).
  2. Open `Velo\options.ini` and set **`stream_budget = 2000`** (or `2200`) so streamed textures don't exceed 8 GB VRAM as you drive across the map.
  3. Press **`F10`** in-game and set **Texture Detail** to **`-1`** if VRAM still hits 100%.
  4. On 16 GB RAM PCs, make sure your Windows **Pagefile (Virtual Memory)** is enabled on an SSD (System Managed or 16–32 GB).
- **Stutters / frame drops in new areas:**
  - Keep the runtime and `cache-v06\` on an SSD. The shader and pipeline packs are `shaders.data`, `shaders.index`, `blobs.data` and `blobs.index`. Leave older `cache-w5-experimental\` data behind when upgrading.
  - Under **Performance → Memory mode** in the desktop launcher, **Auto** uses full prewarming and tiers memory use. **Low RAM** warms essential pipelines and trims caches when system RAM is tight.
  - To test `VELO_PIPELINE_WAIT_MS=8` or `VELO_KEPT_MIPS_MB=512`, add the variable to `env.ini` and restart.

---

### 7. How do I switch between Gamepad and Keyboard/Mouse?
- **Auto** uses `mixed_input = on` by default, so a mouse, keyboard and controller can be used together. Button icons follow the last device used. To give pad input priority until it has been idle for 300 ms, set `mixed_input = off`.
- Open the **F10 Quick Side Panel → Controls** to select an input mode or a fixed button icon style. You can also set `VELO_CONTROLS=pad` or `VELO_CONTROLS=mnk` in `env.ini` before launching.

---

### 8. Copying saves crashed Velo or started a new game from scratch!
- **Started from scratch:** You must copy **both** `saves\` **and** `storage\` into `Velo\data\<title_id>\` (so you have `Velo\data\<title_id>\saves\` and `Velo\data\<title_id>\storage\`), with no extra nested folder.
- **Crashed on launch after copying:** Do **NOT** copy `settings.ini` or `temp\` from another runtime installation — only copy the **`saves`** and **`storage`** folders! Delete `Velo\data\<title_id>\settings.ini` if you accidentally copied another port's settings file.

---

### 9. Where did the source code come from, and what if I don't trust prebuilt `.exe` files?
- All source code in this repository is licensed under `GPL-3.0-or-later`.
- Every single line added in our Enhanced Fork (`main`) is public and auditable via GitHub commit diffs. If you never run prebuilt `.exe` binaries from the internet (good security practice!), simply install Rust + Visual Studio C++ Build Tools + Windows SDK and run `cargo build --release -p velo` yourself.

---

### 10. Can I disable lens flares or the vignette effect?

Set `vignette = off` and `depth_of_field = off` in `options.ini`. The corresponding `env.ini` overrides are `VELO_VIGNETTE=0` and `VELO_DOF=0`. The launcher also accepts `aim_vignette = off` and `lens_flare = off` as compatibility settings. Their effect depends on the title and launcher path.
