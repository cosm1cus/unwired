@echo off
rem Switches the running bridge to: send locked to Windows audio, controller buffer 56
> "%~dp0..\data\live_profile.txt" echo buffer=56 jitter=2 send=lock
echo Profile l56 applied (within a second).
timeout /t 2 >nul
