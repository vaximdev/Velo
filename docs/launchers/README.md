# Windows launchers

The v0.6.0 universal package includes `velo-launcher.exe` and `launcher.cmd`. Select the title folder and hardware profile from the desktop launcher. **Performance → Memory mode** offers Auto and Low RAM. The launcher selects `bin\velo-znver5.exe` on AMD Zen 5 or `bin\velo.exe` on other supported x86-64-v3 CPUs.

The first start builds `cache-v06\`. **F10** opens the Quick Side Panel. **Shift+F10** opens the Classic Menu. Auto input accepts keyboard, mouse and controller together and updates the on-screen icons as you switch devices (#66).

## Optional input shortcuts

Copy the optional `.bat` templates to the runtime folder to use a fixed input or icon style. Run `1-Select-Game-Folder.bat` to select your title folder. For NVIDIA shader heap setup, see the [quick-start guide](../setup-and-quickstart.md#step-2--apply-the-nvidia-shader-heap-fix-nvidia-gpus-only).

| Launcher | Profile | Input Mode | On-Screen Prompts | Notes |
|---|---|---|---|---|
| `3-Play-SeriesS-KBM.bat` / `3-Play-SeriesX-KBM.bat` | Series S / X | `VELO_CONTROLS=mnk` | PC key caps (`VELO_PROMPTS=keys`) | Direct 1:1 mouse (`VELO_MOUSE_CAMERA=direct`), `VELO_KEYBOARD_DRIVING=1`, `VELO_VEHICLE_AUTO_CENTER=0`, uses `bindings.ini` |
| `4-Play-SeriesS-Gamepad-Xbox.bat` / `4-Play-SeriesX-Gamepad-Xbox.bat` | Series S / X | `VELO_CONTROLS=pad` | Xbox (`A/B/X/Y`, `VELO_PROMPTS=xbox`) | Pure gamepad mode, mouse cursor stays free |
| `5-Play-SeriesS-Gamepad-PS.bat` / `5-Play-SeriesX-Gamepad-PS.bat` | Series S / X | `VELO_CONTROLS=pad` | PlayStation (`VELO_PROMPTS=playstation`) | Native DualSense / DualShock 4 over USB & Bluetooth (no DS4Windows needed) + `VELO_DS_TRIGGERS=1` adaptive triggers |

## Optional: External MFG Unlocker (RTX 20/30)

RTX 40 (Ada) GPUs use `velo`'s built-in 3x–6x DLSS Multi Frame Generation unlocker by default (#101) (`VELO_MFG_UNLOCKER` unset or `auto`; the Frontier launcher also sets `VELO_MFG_UNLOCKER=1` at `3x`-`6x`); `VELO_MFG_UNLOCKER=0` or `F10` -> **MFG Unlocker** -> off turns it off. RTX 50 (Blackwell) supports up to `6x` natively, and under `auto` the launcher does not load an unlocker DLL found on disk there. Neither needs an external DLL.

If you use a third-party `MFGUnlocker.dll` or `winmm.dll` (for example on RTX 20/30 alongside NVIDIA Streamline DLLs in `bin\streamline\`):

1. **Auto-discovery (recommended):** Place `MFGUnlocker.dll` or `winmm.dll` in `Velo\mfg\`, `Velo\bin\mfg\`, or `%LOCALAPPDATA%\velo\mfg-unlocker\`, and enable `VELO_MFG_UNLOCKER=1` (or `F10` -> **MFG Unlocker**).
2. **Custom DLL path.** In `env.ini`, set `VELO_MFG_UNLOCKER=1` and `VELO_MFG_UNLOCKER_DLL` to the full path of the DLL.

> [!NOTE]
> On RTX 20/30, an external unlocker's NGX detours can break DLSS SuperSampling (`0xBAD00004`, `#818`/`#1080`) while Streamline Frame Generation continues to work; see [docs/environment-variables.md](../environment-variables.md) for details.
