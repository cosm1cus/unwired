@echo off
rem DS5 Bridge in a console window with the per-second stats table (for diagnostics).
start "" "%~dp0..\ds5-bridge.exe" --console %*
