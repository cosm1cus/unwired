@echo off
rem Removes the "DS5 Bridge" tasks, their protected copy and shortcuts (keeps the bridge and the driver).
net session >nul 2>&1
if %errorlevel% neq 0 (
  powershell -NoProfile -Command "Start-Process -FilePath '%~f0' -Verb RunAs"
  exit /b
)
schtasks /delete /tn "DS5 Bridge Autostart" /f
schtasks /delete /tn "DS5 Bridge" /f
rem protected copy that the tasks ran (see scripts\autostart.ps1)
if exist "%ProgramFiles%\DS5 Bridge\" rmdir /s /q "%ProgramFiles%\DS5 Bridge"
powershell -NoProfile -Command "Remove-Item -ErrorAction SilentlyContinue ([IO.Path]::Combine([Environment]::GetFolderPath('Desktop'),'DS5 Bridge.lnk')), ([IO.Path]::Combine([Environment]::GetFolderPath('Programs'),'DS5 Bridge.lnk'))"
echo Done.
pause
