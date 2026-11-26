@echo off
cd /d "%~dp0"
rem First-time setup: checks the dongle driver (Zadig) and usbip-win2
powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0scripts\setup.ps1"
echo.
echo Log: %~dp0logs\setup_log.txt
pause
