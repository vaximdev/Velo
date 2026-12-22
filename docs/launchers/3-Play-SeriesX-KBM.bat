@echo off
setlocal
title Velo - Series X (Keyboard + Mouse)
set "VELO_ROOT=%~dp0"
if "%VELO_ROOT:~-1%"=="\" set "VELO_ROOT=%VELO_ROOT:~0,-1%"

if not exist "%VELO_ROOT%\game-dir.txt" (
    echo ERROR: game-dir.txt not found!
    echo Please run 1-Select-Game-Folder.bat first to choose your game folder.
    pause
    exit /b 1
)

rem game-dir.txt is UTF-8 (written by 1-Select-Game-Folder.bat): read it with code page 65001, then restore.
set "VELO_OLD_CP="
for /f "tokens=2 delims=:." %%c in ('chcp') do set /a "VELO_OLD_CP=%%c"
chcp 65001 >nul
set /p "VELO_GAME_DIR="<"%VELO_ROOT%\game-dir.txt"
if defined VELO_OLD_CP chcp %VELO_OLD_CP% >nul
set "VELO_GAME_DIR=%VELO_GAME_DIR:"=%"
if "%VELO_GAME_DIR:~-1%"=="\" set "VELO_GAME_DIR=%VELO_GAME_DIR:~0,-1%"
for /f "usebackq delims=" %%e in (`powershell.exe -NoProfile -ExecutionPolicy Bypass -Command "$d = $env:VELO_GAME_DIR; $m = Join-Path $d 'MicrosoftGame.config'; $exe = $null; if (Test-Path -LiteralPath $m) { try { $x = [xml](Get-Content -LiteralPath $m -Raw); $n = @($x.SelectNodes('//Executable') | ForEach-Object { $_.GetAttribute('Name') } | Where-Object { $_ })[0]; if ($n) { $c = Join-Path $d $n; if (Test-Path -LiteralPath $c) { $exe = $c } } } catch {} }; if (-not $exe) { $f = Get-ChildItem -LiteralPath $d -Filter '*.exe' -File -ErrorAction SilentlyContinue | Select-Object -First 1; if ($f) { $exe = $f.FullName } }; if ($exe) { Write-Output $exe }"`) do set "VELO_GAME_EXE=%%e"

if not defined VELO_GAME_EXE (
    echo ERROR: No GDK title executable found in:
    echo   %VELO_GAME_DIR%
    echo Please re-run 1-Select-Game-Folder.bat and pick the correct folder.
    pause
    exit /b 1
)

if not exist "%VELO_ROOT%\cache" mkdir "%VELO_ROOT%\cache"
if not exist "%VELO_ROOT%\data" mkdir "%VELO_ROOT%\data"
if not exist "%VELO_ROOT%\logs" mkdir "%VELO_ROOT%\logs"
if not exist "%VELO_ROOT%\mods" mkdir "%VELO_ROOT%\mods"

set "VELO_CACHE_DIR=%VELO_ROOT%\cache"
set "VELO_DATA_DIR=%VELO_ROOT%\data"
set "VELO_DLSS_PATH=%VELO_ROOT%\bin\dlss"
set "VELO_FSR_PATH=%VELO_ROOT%\bin\fsr"
set "VELO_SHADER_REPLACE=%VELO_ROOT%\bin\shader-replace"
set "VELO_CONTROLS=mnk"
set "VELO_CONTROLS_INI=%VELO_ROOT%\controls.ini"
set "VELO_PROMPTS=keys"
set "VELO_MOUSE_CAMERA=direct"
set "VELO_KEYBOARD_DRIVING=1"
set "VELO_VEHICLE_AUTO_CENTER=0"
set "VELO_DISPLAY_MODE=borderless"
set "VELO_PRELOAD_THREADS=high"

echo Starting Velo (Series X, Keyboard + Mouse)...
echo Game:     %VELO_GAME_DIR%
echo Mode:     Keyboard + Mouse (PC key prompts, direct 1:1 mouse, keyboard driving)
echo Data:     %VELO_DATA_DIR%
echo Cache:    %VELO_CACHE_DIR%
echo In-game:  F10 = Settings, F9 = Overlay, F7 = 1st-Person, Alt+Enter = Fullscreen
echo.

pushd "%VELO_ROOT%"
powershell.exe -NoProfile -ExecutionPolicy Bypass -Command "$log = Join-Path (Join-Path $env:VELO_ROOT 'logs') ('velo-seriesx-kbm-{0:yyyyMMdd-HHmmss}.log' -f (Get-Date)); Write-Host ('Log: ' + $log); & (Join-Path $env:VELO_ROOT 'bin\velo.exe') run $env:VELO_GAME_EXE --console series-x --execute 2>&1 | Tee-Object -LiteralPath $log; exit $LASTEXITCODE"
set "RC=%ERRORLEVEL%"
popd
if not "%RC%"=="0" pause
exit /b %RC%