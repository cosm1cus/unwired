# Diagnostics: does Windows see the DH8 dongle (33FA:0001), and with which driver
$ErrorActionPreference = 'Continue'
$root = Split-Path -Parent $PSScriptRoot
Set-Location -LiteralPath $root
New-Item -ItemType Directory -Force -Path (Join-Path $root 'logs'),(Join-Path $root 'tools') | Out-Null
$log = Join-Path $root 'logs\usb_diag.txt'
[IO.File]::WriteAllText($log, "")
function L([string]$s) { Write-Host $s; [IO.File]::AppendAllText($log, "$s`r`n", [Text.Encoding]::UTF8) }
L "=== USB diag $(Get-Date -Format s) ==="

L "`n[1] All 33FA devices (connected and remembered):"
Get-PnpDevice | Where-Object { $_.InstanceId -match 'VID_33FA' } | ForEach-Object {
  $svc = (Get-PnpDeviceProperty -InstanceId $_.InstanceId -KeyName DEVPKEY_Device_Service -ErrorAction SilentlyContinue).Data
  $prob = (Get-PnpDeviceProperty -InstanceId $_.InstanceId -KeyName DEVPKEY_Device_ProblemCode -ErrorAction SilentlyContinue).Data
  L ("    present={0} status={1} class={2} service={3} problem={4} | {5} | {6}" -f $_.Present, $_.Status, $_.Class, $svc, $prob, $_.FriendlyName, $_.InstanceId)
}

L "`n[2] USB devices with problems right now (unknown, with errors):"
Get-PnpDevice -PresentOnly | Where-Object { $_.Status -ne 'OK' -and ($_.InstanceId -like 'USB*' -or $_.Class -in 'USB','Bluetooth','USBDevice') } | ForEach-Object {
  L ("    status={0} class={1} | {2} | {3}" -f $_.Status, $_.Class, $_.FriendlyName, $_.InstanceId)
}

L "`n[3] Bluetooth adapters Windows sees:"
Get-PnpDevice -PresentOnly -Class Bluetooth -ErrorAction SilentlyContinue | Where-Object { $_.InstanceId -like 'USB*' } | ForEach-Object {
  L ("    {0} | {1} | {2}" -f $_.Status, $_.FriendlyName, $_.InstanceId)
}

L "`n[4] Is an old bridge process still running:"
Get-CimInstance Win32_Process -Filter "Name='unwired.exe' OR Name='ds5-bridge.exe'" | ForEach-Object {
  L ("    PID {0}: {1}" -f $_.ProcessId, $_.CommandLine)
}
L "DIAG_DONE"
