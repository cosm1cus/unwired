@echo off
rem Automated test: start Unwired and connect the controller first; PC microphone next to the controller.
rem Takes about 1.5 minutes. Result: logs\suite\<time>\report.txt
start "" "%~dp0..\unwired.exe" --suite
