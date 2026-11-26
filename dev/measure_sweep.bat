@echo off
rem Measures several controller buffer sizes in a row (about 9 min).
rem Start DS5 Bridge first and connect the controller; the bridge switches profiles on the fly.
start "" "%~dp0..\ds5-bridge.exe" --measure-sweep
