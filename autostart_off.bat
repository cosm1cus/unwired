@echo off
rem Removes the "Unwired" tasks, their protected copy and shortcuts (keeps the bridge and the driver).
net session >nul 2>&1
if %errorlevel% neq 0 (
  powershell -NoProfile -Command "Start-Process -FilePath '%~f0' -Verb RunAs"
  exit /b
)
schtasks /delete /tn "Unwired Autostart" /f
schtasks /delete /tn "Unwired" /f
rem protected copy that the tasks ran (see scripts\autostart.ps1)
if exist "%ProgramFiles%\Unwired\" rmdir /s /q "%ProgramFiles%\Unwired"
powershell -NoProfile -Command "Remove-Item -ErrorAction SilentlyContinue ([IO.Path]::Combine([Environment]::GetFolderPath('Desktop'),'Unwired.lnk')), ([IO.Path]::Combine([Environment]::GetFolderPath('Programs'),'Unwired.lnk'))"
echo Done.
pause
