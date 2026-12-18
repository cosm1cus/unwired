@echo off
rem Bridge with tracing: what the game sends to the controller (logs\trace\*_bt.txt). Quit the normal bridge first.
cd /d "%~dp0.."
start "" "%~dp0..\unwired.exe" --trace
