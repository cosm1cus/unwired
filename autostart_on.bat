@echo off
cd /d "%~dp0"
rem Creates the "DS5 Bridge" task (runs as admin without a UAC prompt) + shortcuts.
rem   autostart_on.bat          - start with Windows
rem   autostart_on.bat noauto   - shortcuts only, no autostart
net session >nul 2>&1
if %errorlevel% neq 0 (
  powershell -NoProfile -Command "Start-Process -FilePath '%~f0' -ArgumentList '%*' -Verb RunAs"
  exit /b
)
set EXTRA=
if /i "%1"=="noauto" set EXTRA=-NoAutostart
powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0scripts\autostart.ps1" %EXTRA%
pause
