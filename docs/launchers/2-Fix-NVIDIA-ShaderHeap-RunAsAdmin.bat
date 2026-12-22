@echo off
setlocal
title Velo - Step 2: Fix NVIDIA Shader Heap (Run as Administrator)
set "VELO_ROOT=%~dp0"
if "%VELO_ROOT:~-1%"=="\" set "VELO_ROOT=%VELO_ROOT:~0,-1%"

net session >nul 2>&1
if errorlevel 1 (
    echo ====================================================================
    echo  ERROR: Please right-click this file and choose:
    echo         "Run as administrator"
    echo ====================================================================
    echo.
    pause
    exit /b 1
)

echo ====================================================================
echo  STEP 2: Set NVIDIA Driver Shader Heap for velo.exe (prevents 0x887A0005)
echo ====================================================================
echo.
echo  Choose your GPU VRAM size:
echo    [1] 2048 MiB - 12 GB+ VRAM (RTX 3060 12GB, 4070/4080/4090, 5070/5080/5090)
echo    [2] 1024 MiB -  8-10 GB VRAM (RTX 3070, 3080 10GB, 4060/4060 Ti 8GB)
echo.
choice /c 12 /n /m "Press 1 or 2: "
if errorlevel 2 (
    set "HEAP_MB=1024"
) else (
    set "HEAP_MB=2048"
)

echo.
echo Applying NVIDIA profile (%HEAP_MB% MiB) to "%VELO_ROOT%\bin\velo.exe"...
"%VELO_ROOT%\bin\velo.exe" nv-profile --mb %HEAP_MB%
echo.
echo Verifying current status:
"%VELO_ROOT%\bin\velo.exe" nv-profile
echo.
echo Done! Now launch one of the Play .bat files normally (NOT as administrator).
echo.
pause