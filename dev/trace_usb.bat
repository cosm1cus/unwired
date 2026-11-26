@echo off
rem Запис справжнього USB через USBPcap (потрібні права адміністратора). DualSense — кабелем, міст закритий.
powershell -NoProfile -Command "Start-Process -FilePath '%~dp0..\ds5-bridge.exe' -ArgumentList '--usb-trace','90' -WorkingDirectory '%~dp0..' -Verb RunAs"
