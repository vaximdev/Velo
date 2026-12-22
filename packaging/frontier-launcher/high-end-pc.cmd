@echo off
powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0bin\launch.ps1" -Profile "High End PC" %*
pause
