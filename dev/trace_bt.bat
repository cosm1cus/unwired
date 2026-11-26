@echo off
rem Міст із трасуванням: що гра шле геймпаду (logs\trace\*_bt.txt). Спершу закрийте звичайний міст.
cd /d "%~dp0.."
start "" "%~dp0..\ds5-bridge.exe" --trace
