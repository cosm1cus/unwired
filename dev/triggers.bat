@echo off
rem Adaptive trigger test: sends trigger effects like a game and times how fast the controller applies them.
rem Works through DS5 Bridge and over a cable (bridge closed) - compare the two. Do not press the triggers. ~30 s.
rem Result: logs\suite	riggers-<time>.txt
start "" "%~dp0..\ds5-bridge.exe" --triggers
