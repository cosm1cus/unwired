@echo off
cd /d "%~dp0.."
rem USB diagnostics -> logs\usb_diag.txt
powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0..\scripts\diag_usb.ps1"
pause
