# Guest Engine / Velo CPU Optimization Handoff

## 3. Tested & Rejected Dead Ends — DO NOT REPEAT

1. **2-Way `phase=25` Shadow Cascade Split (`0x111c540`/`0x111c550`):**
   - Auto-balanced cleanly to `cut=14/20` (`A=5.07 ms`, `B=4.89 ms`) with 100% visual parity, **but** duplicating `0x111c550`'s heavy command-list prologue/epilogue added `+2.8 ms` total worker CPU (`sub_busy_avg +0.35 ms`) and pushed `phase=76` (`8.86 ms`) later in the `cap6` LPT queue, regressing `sub_span_ms` by **`+0.44 ms`** (`17.06` vs `16.62 ms`) and `sub_imbal` by **`+0.20 ms`**. Reverted cleanly.
2. **Existing `VELO_RECOMP=1` + `VELO_RECOMP_RING=1`:**
   - Measured **`+0.39 ms` regression** (`21.23 ms` med / `sub_busy_avg 15.34 ms` vs `20.84 ms` / `15.09 ms`, `-61` frames in 40s) due to detour bridge overhead across 52 small functions. Keep `VELO_RECOMP=0` (and note `VELO_RECOMP_RENDER=1` causes `DXGI_ERROR_DEVICE_HUNG` under 8 workers, and `VELO_RECOMP_TABLES=1` conflicts with `hooks::descriptor_tables`).
3. **Uncapped `dep_sem != 0` LPT Hoisting (`VELO_LPT_HOIST_DEP=ready`):**
   - Hoisting all `9–31` ready `dep_sem != 0` phases ahead of FIFO slot 0 filled all 8 workers with late phases (`slot 64..99`), starving `slot 43..62` FIFO phases and triggering the 20s watchdog crash (`+0x23cf683`) on frame ~2189. Capping hoisted `dep_sem != 0` tasks to `6` (`cap6`) reserves 2 workers to drain FIFO from `t=0` and eliminated the stall completely.
4. **Raw Byte-Scanning `tls.rs` Without `.pdata`/`iced-x86`:**
   - Checking `code[i-1]` for REX prefixes misidentified the `0x48` immediate of `sub rsp, 0x48` at `0x37521bc` as a REX prefix and corrupted `rsp`; also 310 guard sites have interior branch targets and 2,692 `A1/A2` sites keep `blk_reg` live after `jne`. Always keep `.pdata` + `iced-x86` + whole-function DFS liveness in `tls.rs`.
5. **Removing Atomicity on `0x75a4828` (`[gfxContext + 0x12198]`):**
   - `0x75a4828` is a real packed multi-field global sync word (bits `0..7`, `8..15`, `16..23`, and `26..31` active recorder count) accessed atomically by `0x57300`, `0x94460`, etc. Always keep it atomic (`lock add ±0x4000000`, never non-atomic!).
6. **`MEM_LARGE_PAGES` Without OS Privilege:**
   - Currently `whoami /priv` has **no** `SeLockMemoryPrivilege` on this Windows account, so `VirtualAlloc(MEM_LARGE_PAGES)` fails with `ERROR_PRIVILEGE_NOT_HELD` until the user grants *Lock pages in memory* in `secpol.msc` → Local Policies → User Rights Assignment and reboots.
7. **Wave 5 Tested & Rejected Dead Ends:**
   - **`phase=76` (`0xf08d20`, `0xf08d30..0xf08fe7`) split:** `LockRT` (`0xf08e07`)..`UnlockRT` (`0xf08f96`) wraps all 4 `ExecuteDrawList` calls, and call #2 (`0xf08efc`) alone is >54% of `phase=76` — no clean `RT-depth==0` split boundary inside `phase=76`.
   - **`VELO_LPT_HOIST_DEP=cap5` / `cap7`:** `cap5` regressed to `21.04 ms` (`span=15.94`, `post=2.07`), and `cap7` raised `sub_imbal` from `2.40 → 2.85 ms` (`20.07 ms`) because only 1 worker drained FIFO. Keep default `cap6`.
   - **`Host::submit` `sent_overflow` linear `Vec` + `draw.rs` `stage_lists` `Option<Vec>` refactor:** Regressed `+0.67 ms` (`20.66 ms` vs `19.99 ms`, `sub_busy_avg +0.41 ms`, `hsub +0.18 ms`) due to O(N²) overflow scan and hot `draw.rs` code-layout perturbation. Reverted cleanly.
   - **OneDrive Sync Interference During Benchmarks:** Building into `<repo>\target\` triggers `OneDrive.Sync.Service` (~1 full CPU core for 1–2 min). Always verify `OneDrive.Sync.Service` delta CPU `< 0.15s / 2s` before running A/B legs.
8. **Wave 6 Tested & Rejected Dead Ends:**
   - **External Micro-Overhead Trims (`HostHeap::make_from` `made_ready` 512 KB mirror, `HostList::uses` MRU, `bvh::arena_entry` cache):** Our `HostHeap` already uses fine-grained striped `made_locks`; adding a second 512 KB `made_ready` array + `HostList::uses` atomic writes regressed `+0.22 ms` `fms` / `+0.14 ms` `sub_busy_avg` / `+0.49 ms` `sub_max` over `C1` and caused `+0.80 ms` `rp_start` spikes (`+0.75 ms` net regression) when combined with `C1+C2`. Reverted cleanly.
   - **External 8-Shard Staging Coalescer (`#3859`):** Dead code on ReBAR GPUs where `VELO_REBAR_FED_HEAP=1` (`mapped_base != 0`) already bypasses `FEED.lock()` and copy-queue staging completely. Replaced with 16-shard padded `SHARD_IN_FLIGHT` + zero-`Arc::clone` `with_cards_own_here` on the active ReBAR path (`6A`).
   - **`MEM_LARGE_PAGES` under non-elevated UAC:** Windows UAC strips `SeLockMemoryPrivilege` from Medium-integrity tokens even after granting it in `secpol.msc`; additionally `velo-loader` maps the title via `LoadLibraryExW` (`SEC_IMAGE`), not `VirtualAlloc`.
9. **All Rejected CPU Optimizations in `docs/merge-instructions.md` Section 3:**
   - Do **not** re-enable `DynamicSlots`, `TwinSync`, `TableCache`, `mimalloc`, `WaitOnAddress` (naive), `-C target-cpu=x86-64-v3`, `[profile.dist]` (Fat LTO), asynchronous submit and sweep variants, or `draw.rs` hot `State` struct bloat.
10. **Batch C Tested & Rejected Dead Ends on Commit `0dc09d4` (Ryzen 7 5700X3D — DO NOT REPEAT):**
   - **Fresh `0dc09d4` PDB-matched steady-porch CPU profile (`reaprof-0dc09d4.txt`, `1,336` ticks, `2,138` frames, `0.22%` `nvgpucomp64`):**
     - Module split: `GAME 49.81%`, `VELO 25.83%`, `nvwgf2umx.dll 10.52%`, `ntdll.dll 7.18%`, `VCRUNTIME140.dll 2.57%`, `D3D12Core.dll 1.43%`, **`win32u.dll 0.40%`** (already down 10× from Wave 3's `4.33%`).
     - **`win32u.dll+0x60e4`:** Already crushed **21×** (`3.17% → 0.15%`) by Wave 5 (`VELO_ALLOCATOR_POOL_OPT`) + Round 7 — no longer a hotspot.
     - **Remaining `18,990` TLS thunks (`0x7ffc32bc0000`/`0009`):** Only **`0.12%` active CPU** (`~0.02 ms`/frame) — dead end for FPS (and `velo.exe` itself has a 36,420 B `.tls` with 41 non-scaled `gs:[0x58]` sites, so slot-0 swapping is unsafe).
     - **Flat `velo.exe` profile:** Every remaining `VELO` recording/descriptor self RIP is `< 0.5%` of total process CPU (`<= 0.08 ms`/frame wall-clock ceiling across 8 workers).
   - **`VELO_JOB_FUTEX_V2` (`apps/velo/src/hooks.rs` — 3-state futex + bounded spinner on `sysdep_wake_workers` / `sysdep_worker_wait`):**
     - `ntdll.dll+0x167214` (`ZwAlertThreadByThreadIdEx`, `2.58%`) + `ntdll.dll+0x88f97` (`RtlWaitOnAddress`, `1.31%`) = `3.89%` total CPU across the 14 SysDependency job threads.
     - Pure 3-state futex (`0=spinning, 1=awake, 2=parked`) with `SPIN=16` yielded only `-0.21 ms` in 4-leg 720p Ultra Perf A/B (`22.62 → 22.41 ms`, `span -0.13 ms`), within practical noise/background variance.
     - Increasing spin (`SPIN=256`, or bounded-spinner pool `MAX_SPINNERS=2, LONG_SPIN=512`) cut `ntdll` syscalls by ~30–48% (`3.89% → 2.92%` in `reaprof-futexv2.txt`), **but** the spin loop itself burned **`2.35%` active CPU** (`VELO+0xa76fb/0xa76f9`) and increased SMT contention against the 8 subrender threads, collapsing net gain to `-0.08 ms` (`21.20 → 21.12 ms`). **Reverted to keep pristine `0dc09d4`.**
   - **`VELO_DRAW_STAND_FAST` (`crates/velo-gpu/src/draw.rs` — zero-copy in-place standing-table fast path + lazy `SCRATCH_VIEWED` TLS bypass in `stage_lists`):**
     - Targeted the `#1` `draw.rs` self RIP (`draw.rs:6521` = `0.49%` self).
     - Isolated 4-leg 720p Ultra Perf A/B measured `sub_busy_avg -0.07 ms` and `sub_span -0.04 ms` (`rp +0.27 ms`, `OFF2 = 21.25 ms` faster than both `ON1/ON2`) — matching `0.49%`'s exact `0.07 ms` theoretical wall-clock ceiling across 8 workers. **Reverted.**
   - **`VELO_LPT_TAIL_SORT` (`apps/velo/src/subrender.rs` — bulk tail sort & 2:1 FIFO-interleaved tail LPT after `cap6`):**
     - Bulk tail sort behind `cap6 + fifo[0..2]` starved the guest engine's FIFO head and **deadlocked all 8 subrender workers** inside `GAME+0x4d9f49c` (transient descriptor ring allocator waiting on earlier command-list submissions).
     - Deadlock-free 2:1 FIFO-interleaved tail LPT pulled `p15` (`3.16 ms`, `j=61`) forward and cut `post` (`1.62 → 0.59 ms`) and `busy` (`15.25 → 14.86 ms`), **but** pushed unready `dep_sem != 0` phases (`p76`/`p78`/`p69`/`p67`/`p11`) later in the wave, regressing **`sub_imbal +1.90 ms` (`2.70 → 4.60 ms`)**, **`sub_span +2.25 ms` (`16.55 → 18.80 ms`)**, and **`frame_ms +0.28 ms` (`22.23 → 22.51 ms`)**. Confirms `cap6` is already the global optimum on `0dc09d4`. **Reverted.**
   - **Hardware / Engine Floor Hotspots (Not Reducible in `velo`):**
     - `velo_read_in_place_avx2_at` (`1.42%` total / `20%` of serial render thread `T8788` via `0x43c3d69 -> 0x51706a0`): already 128B AVX2-unrolled PCIe ReBAR WC VRAM writes — limited by PCIe WC upload bandwidth.
     - `GAME+0xb5c854 -> VCRUNTIME140.dll+0x1bc5b` (`0.39%` on subrender workers): the guest engine's own `count * 64` matrix/bone `memcpy`.
     - `GAME+0x4d9f059` (`0.24–0.26%`): the guest engine's own `vmovups ymmword ptr [rcx+rsi], ymm0` inside `table_filled_gfx` (our detour wrapper is already a 2-line tail call).

## Active Wave 7 flags

| Flag (Default ON) | Mechanism | Files |
|---|---|---|
| `VELO_LPT_DYNAMIC_POP` | Hooks worker pop-lock `0x43C_42AC` (`call 0x4e9b640`) to dynamically rotate newly-ready (`*dep_sem < 0`) heavy phases (`>= 3.0 ms`) to ring head (preserving FIFO order of remaining tasks & reserving `>= 2` workers on strict FIFO for deadlock freedom) + 512-slot collision-free `(pid, fn_rva)` EMA hashing. Moves `phase=78` start from `9.45 ms → 1.37 ms` (`-8.08 ms` earlier!). | `apps/velo/src/subrender.rs` |
| `VELO_RT_PHASE_BOOST` | Applies `THREAD_PRIORITY_TIME_CRITICAL` + `set_defer_heap_pass(true)` to `phase=78` (`0x93cd10`) inside `lpt_exec_task`. | `apps/velo/src/subrender.rs` |
| `VELO_RT_FAST_READ` | VEH-protected `safecopy::copy_known` fast reads in `Records::read` and `bvh::packed_indices` (eliminating `ZwReadVirtualMemory`). | `crates/velo-gpu/src/rt.rs`, `crates/velo-gpu/src/bvh.rs`, `crates/velo-gpu/src/perf_flags.rs` |
| `VELO_RT_TRANSIENT_POOL` | RAII `PooledUav` transient buffer pool (`TRANSIENT_SRV_SPARES` / `TRANSIENT_UAV_SPARES`, power-of-2 `>= 64 KiB`, capped at 32 buffers / 64 MiB each) for RT instances, decoded inputs, and scratch. | `crates/velo-gpu/src/rt.rs`, `crates/velo-gpu/src/perf_flags.rs` |
| `VELO_RT_LIVE_CHUNKED` | Incremental 4 MiB bucketed `LiveChunk` BLAS snapshot table (`LIVE_CHUNK_SHIFT = 22`) with direct memcpy upload (`upload_live_chunks`), eliminating `live_lean` full-world rebuilds. | `crates/velo-gpu/src/rt.rs`, `crates/velo-gpu/src/rt/opt.rs`, `crates/velo-gpu/src/rt/scratch.rs`, `crates/velo-gpu/src/perf_flags.rs` |
| `VELO_BARRIERS_SORTED_RT` | Sorted/coalesced `O(M log K)` `ranges_overlap_sorted` + `merge_sorted_ranges` with reused `kept.rt_ranges` buffer (unit-tested). | `crates/velo-gpu/src/barriers.rs`, `crates/velo-gpu/src/rt/scratch.rs`, `crates/velo-gpu/src/perf_flags.rs` |
| `VELO_GANTT_FRAME=<N>` | Opt-in (default 0 / zero overhead) single-frame `# GANTT` trigger inside `velo_core::phase::present_end`. | `crates/velo-core/src/phase.rs` |
| `VELO_JOINWAKE_5DF640` | Enables the descriptor wait hook on the main thread. | `crates/velo-hle/src/joinwake.rs` |
