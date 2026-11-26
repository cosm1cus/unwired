@echo off
rem Switches the running bridge to: send locked to Windows audio, controller buffer 64
> "%~dp0..\data\live_profile.txt" echo buffer=64 jitter=2 send=lock
echo Profile l64 applied (within a second).
timeout /t 2 >nul
