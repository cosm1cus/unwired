# Діагностика: чи бачить Windows донгл DH8 (33FA:0001) і з яким драйвером
$ErrorActionPreference = 'Continue'
$root = Split-Path -Parent $PSScriptRoot
Set-Location -LiteralPath $root
New-Item -ItemType Directory -Force -Path (Join-Path $root 'logs'),(Join-Path $root 'tools') | Out-Null
$log = Join-Path $root 'logs\usb_diag.txt'
[IO.File]::WriteAllText($log, "")
function L([string]$s) { Write-Host $s; [IO.File]::AppendAllText($log, "$s`r`n", [Text.Encoding]::UTF8) }
L "=== USB diag $(Get-Date -Format s) ==="

L "`n[1] Усі пристрої 33FA (і підключені, і запам'ятовані):"
Get-PnpDevice | Where-Object { $_.InstanceId -match 'VID_33FA' } | ForEach-Object {
  $svc = (Get-PnpDeviceProperty -InstanceId $_.InstanceId -KeyName DEVPKEY_Device_Service -ErrorAction SilentlyContinue).Data
  $prob = (Get-PnpDeviceProperty -InstanceId $_.InstanceId -KeyName DEVPKEY_Device_ProblemCode -ErrorAction SilentlyContinue).Data
  L ("    present={0} status={1} class={2} service={3} problem={4} | {5} | {6}" -f $_.Present, $_.Status, $_.Class, $svc, $prob, $_.FriendlyName, $_.InstanceId)
}

L "`n[2] Проблемні USB-пристрої зараз (невідомі, з помилками):"
Get-PnpDevice -PresentOnly | Where-Object { $_.Status -ne 'OK' -and ($_.InstanceId -like 'USB*' -or $_.Class -in 'USB','Bluetooth','USBDevice') } | ForEach-Object {
  L ("    status={0} class={1} | {2} | {3}" -f $_.Status, $_.Class, $_.FriendlyName, $_.InstanceId)
}

L "`n[3] Bluetooth-адаптери, які бачить Windows:"
Get-PnpDevice -PresentOnly -Class Bluetooth -ErrorAction SilentlyContinue | Where-Object { $_.InstanceId -like 'USB*' } | ForEach-Object {
  L ("    {0} | {1} | {2}" -f $_.Status, $_.FriendlyName, $_.InstanceId)
}

L "`n[4] Що бачить libusb (те, що використовує міст):"
if (Test-Path ".venv\Scripts\python.exe") {
  $py = @'
import usb1, libusb_package, ctypes
ctypes.CDLL(libusb_package.get_library_path())
with usb1.USBContext() as ctx:
    for d in ctx.getDeviceIterator(skip_on_error=True):
        mark = "  <-- DH8" if (d.getVendorID(), d.getProductID()) == (0x33FA, 0x0001) else ""
        print(f"    {d.getVendorID():04X}:{d.getProductID():04X} bus {d.getBusNumber()} port {d.getPortNumberList()}{mark}")
'@
  $tmp = Join-Path $env:TEMP 'ds5_libusb_list.py'
  [IO.File]::WriteAllText($tmp, $py)
  & .\.venv\Scripts\python.exe $tmp 2>&1 | ForEach-Object { L "$_" }
}

L "`n[5] Чи не висить старий процес моста:"
Get-CimInstance Win32_Process -Filter "Name='python.exe'" | Where-Object { $_.CommandLine -match 'ds5_' } | ForEach-Object {
  L ("    PID {0}: {1}" -f $_.ProcessId, $_.CommandLine)
}
L "`n[6] Що бачить ds5_driver (автоперемикання на WinUSB):"
if (Test-Path ".venv\Scripts\python.exe") { [Console]::OutputEncoding = [Text.Encoding]::UTF8; & .\.venv\Scripts\python.exe python\ds5_driver.py 2>&1 | ForEach-Object { L "$_" } }
L "DIAG_DONE"
