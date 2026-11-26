@echo off
rem Removes the "DS5 Bridge" tasks and shortcuts (keeps the bridge and the driver).
net session >nul 2>&1
if %errorlevel% neq 0 (
  powershell -NoProfile -Command "Start-Process -FilePath '%~f0' -Verb RunAs"
  exit /b
)
schtasks /delete /tn "DS5 Bridge Autostart" /f
schtasks /delete /tn "DS5 Bridge" /f
powershell -NoProfile -Command "Remove-Item -ErrorAction SilentlyContinue ([IO.Path]::Combine([Environment]::GetFolderPath('Desktop'),'DS5 Bridge.lnk')), ([IO.Path]::Combine([Environment]::GetFolderPath('Programs'),'DS5 Bridge.lnk'))"
echo Done.
pause
