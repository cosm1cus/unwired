@echo off
rem Switches the running bridge to Reliable: controller buffer 64, 2 frames per packet, always.
rem (About 25 ms more latency than a cable; for far from the dongle or lots of Wi-Fi.) Restart or profile_default.bat to undo.
> "%~dp0..\data\live_profile.txt" echo buffer=64 jitter=2 send=lock single=0 spk=auto
echo Reliable profile applied (within a second).
timeout /t 2 >nul
