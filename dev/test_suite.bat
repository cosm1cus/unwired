@echo off
rem Automated test: start DS5 Bridge and connect the controller first; PC microphone next to the controller.
rem Takes about 1.5 minutes. Result: logs\suite\<time>\report.txt
start "" "%~dp0..\ds5-bridge.exe" --suite
