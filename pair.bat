@echo off
rem Pairs a new DualSense without the window (the window has a "Pair controller" button).
rem Hold CREATE + PS until the light bar blinks fast. Close the bridge first.
start "" "%~dp0ds5-bridge.exe" --pair %*
