@echo off
rem Haptics latency/dropout test: start DS5 Bridge, connect the controller and leave it still.
rem   haptics_ab.bat           10 profiles (buffer 64/56/48/40, 1 or 2 frames per packet, with/without speaker), ~5 min
rem   haptics_ab.bat adaptive  Auto vs Reliable, ~2 min
rem   haptics_ab.bat stress    load test (speaker, controller mic), ~5 min
rem   haptics_ab.bat heavy     Auto vs Reliable under full load, 3 rounds each, ~3 min
rem Result: logs\suite\haptics-ab-<time>.txt
start "" "%~dp0..\ds5-bridge.exe" --haptics-ab %1
