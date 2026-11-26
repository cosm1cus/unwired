# One-time setup: run the bridge as administrator without a UAC prompt + optional start with Windows.
# (The bridge also creates these tasks itself the first time it runs as administrator.)
param([switch]$NoAutostart)
$ErrorActionPreference = 'Stop'
$dir  = Split-Path -Parent $PSScriptRoot
$exe  = Join-Path $dir 'ds5-bridge.exe'
New-Item -ItemType Directory -Force -Path (Join-Path $dir 'logs') | Out-Null
$log  = Join-Path $dir 'logs\autostart_log.txt'
[IO.File]::WriteAllText($log, "")
function L([string]$s) { Write-Host $s; [IO.File]::AppendAllText($log, "$s`r`n", [Text.Encoding]::UTF8) }
$user = "$env:USERDOMAIN\$env:USERNAME"
try {
  # The tasks run a protected copy in Program Files, not $exe: the bridge folder is writable
  # without admin rights, so swapping $exe there would give silent admin through the task.
  # home.txt next to the copy tells it where data\ and logs\ are (see rust\src\elevate.rs).
  $secureDir = Join-Path ([Environment]::GetFolderPath('ProgramFiles')) 'DS5 Bridge'
  $secureExe = Join-Path $secureDir 'ds5-bridge.exe'
  New-Item -ItemType Directory -Force -Path $secureDir | Out-Null
  Copy-Item -LiteralPath $exe -Destination $secureExe -Force
  [IO.File]::WriteAllText((Join-Path $secureDir 'home.txt'), $dir, (New-Object Text.UTF8Encoding $false))
  L "Protected copy: $secureExe"
  $principal = New-ScheduledTaskPrincipal -UserId $user -LogonType Interactive -RunLevel Highest
  $settings = New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries `
    -ExecutionTimeLimit ([TimeSpan]::Zero) -MultipleInstances IgnoreNew -Priority 4
  $run = New-ScheduledTaskAction -Execute $secureExe -Argument '--from-task' -WorkingDirectory $secureDir
  Register-ScheduledTask -TaskName 'DS5 Bridge' -Action $run -Principal $principal -Settings $settings -Force | Out-Null
  L "Task 'DS5 Bridge' created (start as administrator without a prompt)."
  if ($NoAutostart) {
    Unregister-ScheduledTask -TaskName 'DS5 Bridge Autostart' -Confirm:$false -ErrorAction SilentlyContinue
  } else {
    $auto = New-ScheduledTaskAction -Execute $secureExe -Argument '--minimized --from-task' -WorkingDirectory $secureDir
    $trigger = New-ScheduledTaskTrigger -AtLogOn -User $user
    $trigger.Delay = 'PT10S'
    Register-ScheduledTask -TaskName 'DS5 Bridge Autostart' -Action $auto -Trigger $trigger -Principal $principal -Settings $settings -Force | Out-Null
    L "Task 'DS5 Bridge Autostart' created: starts minimized 10 s after $user signs in."
  }
  $ws = New-Object -ComObject WScript.Shell
  foreach ($p in @([Environment]::GetFolderPath('Desktop'), [Environment]::GetFolderPath('Programs'))) {
    $lnk = $ws.CreateShortcut((Join-Path $p 'DS5 Bridge.lnk'))
    $lnk.TargetPath = $exe
    $lnk.WorkingDirectory = $dir
    $lnk.IconLocation = "$env:WINDIR\System32\joy.cpl,0"
    $lnk.Description = 'DS5 Bridge'
    $lnk.Save()
    L "Shortcut: $(Join-Path $p 'DS5 Bridge.lnk')"
  }
  L "SETUP_DONE"
} catch {
  L "!! Error: $($_.Exception.Message)"
}
