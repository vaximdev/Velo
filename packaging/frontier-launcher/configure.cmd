@echo off
powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0bin\configure.ps1" %*
pause
