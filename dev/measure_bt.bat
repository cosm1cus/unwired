@echo off
rem Haptics measurement through DS5 Bridge. Unplug the cable, start the bridge, connect the controller.
rem   measure_bt.bat        -> logs\measure\bt3
rem   measure_bt.bat j1     -> logs\measure\bt-j1 (name the profile from bridge_test.bat)
set L=bt3
if not "%~1"=="" set L=bt-%~1
start "" "%~dp0..\ds5-bridge.exe" --measure %L%
