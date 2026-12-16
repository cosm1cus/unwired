@echo off
rem Measures several controller buffer sizes in a row (about 9 min).
rem Start Unwired first and connect the controller; the bridge switches profiles on the fly.
start "" "%~dp0..\unwired.exe" --measure-sweep
