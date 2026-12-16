@echo off
rem Bluetooth only: connect the controller and show the report rate. Close the bridge first.
start "" "%~dp0..\unwired.exe" --bt-test --seconds 30 %*
