@echo off
rem Haptics measurement through Unwired. Unplug the cable, start the bridge, connect the controller.
rem   measure_bt.bat        -> logs\measure\bt3
rem   measure_bt.bat j1     -> logs\measure\bt-j1 (label the run, e.g. after a profile_*.bat)
set L=bt3
if not "%~1"=="" set L=bt-%~1
start "" "%~dp0..\unwired.exe" --measure %L%
