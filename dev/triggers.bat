@echo off
rem Adaptive trigger test: sends trigger effects like a game and times how fast the controller applies them.
rem Works through Unwired and over a cable (bridge closed) - compare the two. Do not press the triggers. ~30 s.
rem Result: logs\suite\triggers-<time>.txt
start "" "%~dp0..\unwired.exe" --triggers
