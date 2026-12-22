# Merge & Optimization Instructions (`v060/launch`)

This document records hard-won correctness invariants, rejected CPU optimizations that caused regressions or conflicts, and the exact event-driven verification workflow so future optimization merges never re-introduce known bugs or regressions.

---

## 1. Golden Baseline & Safety Rules

- **Active release branch:** `v060/launch`.
- **Ignore legacy commit `20cc614`:** It was an accidental revert of 5 innocent Stage 4.1 shader files and has been dropped.
- **Never touch or delete:**
  - `%LOCALAPPDATA%\velo\cache\pipelines\blobs-windows-v1-*` (99k+ pre-warmed pipeline blobs)
  - Backup binaries (`velo-v1.2.0-rea-super2*.exe`, `velo-v1.2.0-rea-super3.exe`, `velo-v1.2.0-rea-super4*.exe`)
  - Branches `super3-true-engineering`, `super4-gpu-only-pre-round5`, and `super4-gpu-only-pre-round6`
- **Always set DXC 1.10+ env vars for builds/tests on Windows (required for both SM 6.6 and SM 6.10 `6_10/` dual-compile):**
  ```powershell
  $env:DXC = "<dxc-dir>\bin\x64\dxc.exe"
  $env:VELO_DXIL = "<dxc-dir>\bin\x64\dxil.dll"
  $env:DXC_6_10 = $env:DXC
  ```

---

## 2. Hard Shader Correctness Rule — NEVER Contract Unfused RDNA2 `v_mac_f32` / `v_mad*_f32` into DXIL `FMad`

### Root Cause (Bisected to `f3f9f55`, Fixed in `5cec609`)
- **Symptom:** Fast-moving black patches on the playable character's skin and clothing when walking forward (`W`) in the opening scene (Series S / DLSS Quality 1440p on NVIDIA).
- **Exact cause:** On AMD RDNA2 (Xbox Series S/X):
  - **`v_fmac_f32` / `v_fma_f32`** are **fused** multiply-add (single rounding, infinite intermediate precision) → **SAFE** to lower to DXIL `FMad` (`dx.op.tertiary.f32` opcode `46`).
  - **`v_mac_f32`**, **`v_mac_legacy_f32`**, **`v_mad_f32`**, **`v_madak_f32`**, **`v_madmk_f32`**, and **`v_mad_legacy_f32`** are **UNFUSED** (`round(a * b) + c`, two roundings).
  - Lowering these unfused instructions to DXIL `FMad` (either directly in `lower.rs` or via `mark_fmad_candidate` / `flm3::fuse_fmad_candidates`) causes NVIDIA's compiler to emit fused `FFMA`. When character skin/cloth shaders subtract a rounded product (e.g. normal/tangent reconstruction), `fma(a, b, -round(a * b))` produces a tiny negative rounding residual where unfused `round(a * b) - round(a * b) == 0.0`, which feeds `sqrt`/`rsq` → `NaN` → black patches.

### Rules for Future Shader Merges (`crates/velo-shader/src/emit/lower.rs`)
- **DO NOT** lower `v_mac_f32`, `v_mac_legacy_f32`, `v_mad_f32`, `v_madak_f32`, `v_madmk_f32`, or `v_mad_legacy_f32` to `self.fmad(...)`. Always emit separate `Bin::Mul` + `Bin::Add`.
- **DO NOT** call `self.s.m.mark_fmad_candidate(...)` on `v_mac_legacy_f32` or `v_mad_legacy_f32` (so `flm3::fuse_fmad_candidates` never contracts them into `FMad`).
- **SAFE TO KEEP (all visually verified clean in isolation):**
  - `v_fmac_f32` / `v_fma_f32` → `self.fmad(...)`
  - FLM3 `legacy_mul_is_plain` + non-finite taint analysis replacing `legacy_mul` with plain `Bin::Mul` (keeps the GPU speedup without FMA contraction)
  - SM 6.2 native `half` ALU (`VELO_NATIVE_F16`)
  - Bit-exact short f32→f16 narrowing (`VELO_F16_NATIVE` / `f16_short`)
  - `fmf::ARCP` on `v_rcp_f32` / `v_rcp_f16` (with `#3251` quantized-rcp guard)
  - `bfe_u5`, `med3` constant-bounds fast path, `max_min` `OEQ` signed-zero fixup, `4x rawLoad` coalescing, `U07 #73` folds, and `bounded_loops`

---

## 3. Rejected / Regressive CPU-Only Optimizations (Do NOT Re-Port or Re-Enable)

During Round 4–5 benchmarking and bisection (`8ab2847`, `ec42b8f`, `3b8f883`), the following CPU-side optimizations from upstream/experimental stages caused CPU frame-time regressions, lock/allocator conflicts, or instability with our existing REA stack and were **permanently stripped** from `super4-gpu-only`. **Do not re-merge or re-enable them** without independent A/B frame-time proof on the exact Series S benchmark:

### From Stage 4.3 (`e28637f` — CPU parts rejected; GPU root-sig cache kept in `b41bdbb`)
- **`DynamicSlots` bitset**
- **TLSF fast-reject allocator path**
- **`WaitOnAddress` sync replacement**
- **Monotonic heap pass**

### From Stage 4.4 (`a5f2639` — CPU parts rejected; GPU RT batching & `twin_barrier_actions` kept in `8855e62`/`4412a53`)
- **Depth-twin `TwinSync`** (conflicted with existing barrier/recording paths)
- **Tail coalescing**
- **Lazy replay**
- **Zero-QI**

### From Stage 4.5 (`4276645` — entire CPU-only commit rejected)
- **Win11 EcoQoS opt-out**
- **O(1) XMA cursor**
- **`DRAINED` condvar & 90s breaker**
- **64-shard `PLACED_TEXTURES` & streaming/lock trims**

### From Stage 5.3 (`0c42ec1` — entire commit reverted in `ec42b8f` due to CPU regression)
- **4K dirty tracking & `cold_skip`**
- **64-shard `watch` table**
- **Tiered slabs (`slabs`)**
- **`placeline`**
- **Seqlocks**
- **`mimalloc` global allocator replacement** (conflicted with Windows commit headroom / `ramtrim` / M4 allocator trim)

### From Stage 5.4 (`750dca2` — CPU parts stripped in `3b8f883`; only GPU RT/Load4/clamp barrier + startup `DiskIndex::scan`/`boost_maker` kept in `8855e62`/`28b04c3`)
- **`TableCache`** (descriptor table caching)
- **DXR `LiveSlab` & `lean_post_build`**
- **SDMA overlap**
- **`sendprep`**
- **`copy_stream`**
- **`PreludeSends`**
- **`twinskip`**
- **`fence_wait` changes**
- **Deferred detile**

### From Round 5 Audit (Rejected Regressions & Safety Traps — Do NOT Re-Port)
- **Zero-GS `TOPO(19)` rectangle expansion (`R02 933fdc1` + 5 rect VS / `tiled_light_rect.hlsli`):** A/B benchmarked on RTX 4070 Ti SUPER (`R16 842d510`) and proven to regress FPS by **-1.9 to -2.2 FPS** (extra compute dispatches + barriers cost more than `rect_list_gs`). Keep `456f02b52910aabc.pixel.hlsl` only.
- **`a6a6702e5c2a8ba9.mesh.hlsl` (`R16`):** Regressed FPS by **-1.5 to -2.2 FPS** in R16's own benchmarks (`39.28/42.77` → `37.77/41.03`).
- **`div_denom_matches` `FAST_MATH` `0x1f` (`R16 c649091`):** Sets LLVM `fast` (`UnsafeAlgebra | NoNaNs | NoInfs`) on `Bin::Mul`/`Add`/`Sub`, violating §2 (allows NVIDIA FFMA contraction on unfused `v_mac`/`v_mad` and turns `0 * rsqrt(0)` into poison).
- **Recalled/broken shaders (`R02`/`R16`):** `8dd8d739` (eave shadow strobe), `b7a81f5b` (mesh cutouts), v0.9.27 volumetric/shadow shaders, and `FAST_MUL_LEGACY`.
- **`VELO_SHED_DXIL` (`R27 03ad2d8`):** Demoted by R27 itself (`b9bae8e`) because shedding translated DXIL caused water flicker.
- **Round 5 CPU-only opts conflicting with §3:** `SubmissionTail` deferred close (`R16 3ffdd9d`), `EverySlotCache`/`ByteViewCache` (`R16 4b9b8c1` CPU part), `b19c0e1` thin-thread `draw.rs` memoization (`R07`), `TLSF` fast-refusal (`R06 5713004`), 64-shard `views/flat` & 4 KiB `o3` (`R13`), Zero-QI (`R16 c649091`).

### From Round 6 Audit (Rejected Regressions & Safety Traps — Do NOT Re-Port)
- **`R08 fb68f8a` asynchronous `sendprep`:** Conflicts directly with §3 (`sendprep`) and REA's synchronous submit ordering.
- **`R10` `external-fork` `perf/city-cpu-sprint2` (`list/thin.rs`, `EverySlotCache`, `WaitOnAddress`, `TableCache`) & `R02` seqlocks/64-shard `views/flat`:** Directly on the §3 rejected CPU-regression list.
- **`R05` `VICBLOB2` pipeline blob cache format:** Would invalidate/conflict with §1's protected `%LOCALAPPDATA%\velo\cache\pipelines\blobs-windows-v1-*` cache.
- **`R01 9ab93c2` blanket `Rule::LocalWaves` Wave32 & `R05` blanket `precise` stripping across 70 shaders:** Risks §2 float/skin/cloth regressions; instead keep `precise` intact and apply only `-Gis` (excluding `min16*` shaders) + `ByteAddressBuffer` `Load2/3/4` vectorization and handle hoisting.
- **`R07` `insertq_thunk.rs`:** Intel-only SSE4a software thunk; AMD Zen 3 (5700X3D) executes `insertq` natively in hardware.
- **`R05 f9711f2` BCPack rewrite:** Redundant — `crates/velo-formats/src/bcpack/` already implements 16-lane branchless AVX2 (`avx2.rs`) + `bc7_fast.rs`, and changing `IDENTITY` would invalidate the decoded texture store.

### From `external-fork` Audit (`v0.4.14` → `v0.5.2` @ `9ce1d88`, audited 2026-12-10)
- **Unverified `+27.1%` CPU Sprint Claims (`v0.5.0` `perf/city-cpu-sprint2`, Waves 1–8 `8d16ed3`..`9ac7af7`):**
  - External fork committed **zero** raw benchmark logs, CSVs, profiles, or benchmark scripts to its repository, and every CPU sprint commit (`Wave 1`–`Wave 8`, `Stage 1`–`Stage 4`) has an empty commit body with no per-wave A/B attribution.
  - The release-note `+27.1%` figure was measured end-to-end on a **6C/12T** CPU against an older baseline (`v0.4.15`) missing optimizations `velo-v1.2.0-rea` already ships, and within hours required `v0.5.1` (`f57e5a4`) and `v0.5.2` (`9ce1d88`) hotfixes for audio crackling, `SPIN_MARGIN` (`250 µs`) frame-pacing stutter, `1 ms` `WaitOnAddress` wakeup storms, Streamline 4-buffer pacing sawtooth, and `thin.rs` COM UAF crashes (`0xC0000005` in `nvwgf2umx.dll`).
- **Do NOT Port from `external-fork`:**
  - `list/thin.rs` deferred MT command lists, `sendprep`, `WaitOnAddress` fence replacement, `TableCache`, `EverySlotCache` / `byte_views` / `own_table_cache` (bloats hot `draw.rs::State`, violates §3), Zero-GS `TOPO(19)` rect shaders (`tiled_light_rect.hlsli` + 5 rect VS shaders — proven **−1.9 to −2.2 FPS** regression in §3), and Fat LTO (`x86-64-v3`, proven **`+3.0 ms`** regression on 5700X3D).
  - **Shader status:** `external-fork v0.5.2` (`182` files) is behind our `super4-gpu-only` (`199` files) and lacks our Stage 6.5 SM 6.10 `RT_FETCH`, Stage 7.1 Wave 15G-52/54 DXIL & foliage passes, and Stage 7.3 `Load2/3/4` + `_hb_*` compute vectorization.

### From Batch C Audit on `0dc09d4` (CPU Optimization Frontier Reached — Dead End)
- **Keep `0dc09d4` clean (`~20.2–20.4 ms` / `~49 FPS` pure CPU on 5700X3D, `drop=0/0`).** Fresh PDB-matched profiling (`reaprof-0dc09d4.txt`) and isolated 4-leg 720p DLSS Ultra Performance A/B tests proved the remaining Wave 3 CPU roadmap is a dead end:
  - **`win32u.dll+0x60e4` (`0.15%`, already down 21×) & remaining `18,990` TLS thunks (`0.12%` / `~0.02 ms`):** Already negligible; do not chase.
  - **`VELO_JOB_FUTEX_V2` (`sysdep_wake_workers`/`sysdep_worker_wait` 3-state futex & bounded spinner):** `SPIN=16` yielded only `-0.21 ms` (within noise); spinning (`SPIN=256` or `MAX_SPINNERS=2, LONG_SPIN=512`) burned `2.35%` CPU to save `0.97%` `ntdll` syscalls (`-0.08 ms` net). Reverted.
  - **`VELO_DRAW_STAND_FAST` (`draw.rs:stage_lists` in-place stand fast path + lazy `SCRATCH_VIEWED`):** Measured `-0.04 ms` span / `-0.07 ms` busy (matches `0.49%` = `0.07 ms` theoretical ceiling). Reverted.
  - **`VELO_LPT_TAIL_SORT` (tail sorting after `cap6` in `subrender.rs`):** Bulk tail sort deadlocked all 8 workers in `GAME+0x4d9f49c` (descriptor ring starvation); 2:1 FIFO-interleaved tail LPT pushed unready `dep_sem != 0` phases later and regressed `frame_ms +0.28 ms` (`span +2.25 ms`, `imbal +1.90 ms`). Confirms `cap6` is optimal. Reverted.
  - See `docs/rea-cpu-handoff.md` Section 3 item 10 for full numbers.

---

## 4. Hard REA Invariants (Must Survive Every Merge)

Verify all 18 invariants remain present and active after any merge:
1. Camera / Raw Input dedicated thread (`VELO_RAWINPUT_THREAD`)
2. DLSS / DLSS-FG LH + `hudless`
3. `VELO_ASYNC_DSP`
4. `libopus` (`crates/velo-hle/lib/opus.lib`)
5. `libdeflate` (`crates/velo-deflate`)
6. `bufahead`
7. `cullfirst`
8. `ramtrim`
9. ReBAR `heapfeed`
10. 8-thread `subrender` (`VELO_SUBRENDER_WORKERS`)
11. `joinwake` & `recguard`
12. `NvidiaShadowPolicy`
13. `setnames`
14. `viking_drop`
15. `card_pool`
16. `crates/velo-gpu/src/rt/opt.rs`
17. `USER_ZERO`
18. `cargo test --workspace` passes with **0 failures**

---

## 5. Mandatory Event-Driven Visual & Shader Verification Protocol

Never claim a rendering or shader optimization is clean without screenshot proof of the character moving (`W`) in the opening scene, and **never use fixed wall-clock timers** to guess when loading or shader compilation has finished.

### Launch Profile (Standard Verification)
- Binary launched against `<title.exe>` with:
  `run <game_exe> --console series-s --execute --`
- Required environment:
  - `VELO_CACHE_DIR=%LOCALAPPDATA%\velo\cache` (read/reuse translated shaders; auto-keyed by `velo_shader::sources()` hash)
  - `VELO_DATA_DIR=<bench-data-dir>` (reuses existing save/settings so the game skips first-time setup screens and lands straight on IIS)
  - `VELO_DLSS_PATH=<bin>\dlss`, `VELO_STREAMLINE_DIR=<bin>\streamline`, `VELO_SHADER_REPLACE=<bin>\shader-replace`
  - `VELO_PIPELINE_CACHE_DIR=%TEMP%\velo-bisect-<tag>` (fresh isolated pipeline dir — **never** point tests at `%LOCALAPPDATA%\velo\cache\pipelines`)
  - `VELO_PIPELINE_WAIT=0`, `VELO_PIPELINE_WAIT_MS=8`
  - `VELO_UPSCALER=dlss`, `VELO_UPSCALER_SCALE=quality`, `VELO_DLSS_PRESET=L`, `VELO_FG_BACKEND=streamline`
  - `VELO_SUBRENDER_WORKERS=8`, `VELO_SKIP_INTRO=1`, `VELO_RECOMP=0`
  - `VELO_CAPTURE=<capture_dir>` (writes D3D12 backbuffer PNGs on demand whenever an empty `now` file is created in `<capture_dir>`)

### Event-Driven State Machine (No Blind Timers)
Tail `velo.exe` stderr and parse `velo_gpu::host`'s periodic frame-stats line:
```regex
(\d+)\s+draws/frame;\s+dropped per frame:\s+(\d+)\s+without a host pipeline\s+\((\d+)\s+being made\)
```

1. **`BOOT` → `MENU`**: Wait until `draws >= 5` (IIS / start menu is live).
2. **`MENU` → `LOADING`**: Pulse `Enter` / pad `A` every 2s until the menu dismisses (`draws <= 2`, `draws >= 50`, or `making >= 65000` after at least one pulse).
3. **`LOADING` → `WAIT_SHADERS`**: Wait until `draws >= 200` (3D open world has started rendering).
4. **`WAIT_SHADERS` → `WALK_AND_CAPTURE`**: Wait until the opening wide establishing pan (`~11,700 draws/frame`) cuts to the playable character in the opening scene (`200 <= draws < 9000`) **AND** `dropped == 0` for **2 consecutive 5-second ticks**. This explicitly guarantees all shaders in the porch scene have compiled and rendered.
5. **`WALK_AND_CAPTURE`**: Drop a `now` file for 1 standing frame, then hold `W` for ~4.5s while dropping `now` files every ~1.1s for 4 walking frames, then cleanly terminate `velo.exe` and visually inspect the PNGs.

### Temporary Bisect Hooks (Strict Cleanup Rule)
- Do **not** use background `SetForegroundWindow`/`SendInput` (Windows blocks focus stealing).
- If an automated bisect needs live in-process input or cold-cache fast booting:
  - Inject `VK_RETURN` + `A` / `VK_W` + `left_y = 1.0` via a temporary `VELO_AUTO_KEYS_FILE` wrapper in `gameinput/script.rs`, bypass `holding_input()` in `gameinput.rs` when `VELO_AUTO_KEYS_FILE` is set, and optionally skip background `self.queued` pops in `pipeline/make.rs::Queue::pop` so workers compile only actually-requested scene pipelines in parallel instead of OOM-thrashing on 82k unused startup pipelines.
- **MANDATORY:** Revert **100%** of any temporary bisect hook (`git checkout -- .`) and verify `git status` is clean before committing and building the final release binary.
