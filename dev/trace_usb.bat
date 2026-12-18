@echo off
rem Records real USB through USBPcap (needs administrator rights). DualSense on a cable, bridge closed.
powershell -NoProfile -Command "Start-Process -FilePath '%~dp0..\unwired.exe' -ArgumentList '--usb-trace','90' -WorkingDirectory '%~dp0..' -Verb RunAs"
