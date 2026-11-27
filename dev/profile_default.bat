@echo off
rem Switches the running bridge back to the default latency mode Auto:
rem buffer 40 + 1 frame per packet while only haptics go over the radio, 64 + 2 frames while the controller speaker or mic is in use.
> "%~dp0..\data\live_profile.txt" echo buffer=64 jitter=2 send=lock single=0 spk=auto adaptive=1
echo Auto latency applied (within a second).
timeout /t 2 >nul
