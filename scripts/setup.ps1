# Unwired - first-time setup for Windows
# Checks the Bluetooth dongle driver (downloads Zadig if it is not WinUSB yet)
# and usbip-win2 (downloads the installer if it is missing).
# Everything is logged to setup_log.txt next to this script.
$ErrorActionPreference = 'Continue'
$ProgressPreference = 'SilentlyContinue'
$root = Split-Path -Parent $PSScriptRoot
Set-Location -LiteralPath $root
New-Item -ItemType Directory -Force -Path (Join-Path $root 'logs'),(Join-Path $root 'tools') | Out-Null
$log = Join-Path $root 'logs\setup_log.txt'
[IO.File]::WriteAllText($log, "")
function L([string]$s) { Write-Host $s; [IO.File]::AppendAllText($log, "$s`r`n", [Text.Encoding]::UTF8) }
function Run([string]$exe, [string[]]$a) {
  L ">>> $exe $($a -join ' ')"
  & $exe @a 2>&1 | ForEach-Object { L "    $_" }
  L "    (exit code $LASTEXITCODE)"
  return $LASTEXITCODE
}

L "=== Unwired setup $(Get-Date -Format s) ==="
L "Windows: $([Environment]::OSVersion.VersionString)"

# ---------- 1. Dongle ----------
L "[1/3] Bluetooth dongle (USB 33FA:0001)"
$dev = Get-CimInstance Win32_PnPEntity -Filter "PNPDeviceID LIKE 'USB\\VID_33FA&PID_0001%'" -ErrorAction SilentlyContinue
$needZadig = $true
if (-not $dev) {
  L "    dongle NOT found - plug it in (via the extension cable) and run this again"
} else {
  foreach ($d in $dev) { L "    $($d.Name) | service=$($d.Service) | status=$($d.Status) | $($d.PNPDeviceID)" }
  if (($dev | Where-Object { $_.Service -eq 'WinUSB' })) { L "    driver: WinUSB - OK"; $needZadig = $false }
  else { L "    driver is NOT WinUSB yet -> Zadig step needed" }
}

# ---------- 2. Zadig ----------
if ($needZadig) {
  L "[2/3] Downloading Zadig ..."
  try {
    $rel = Invoke-RestMethod -UseBasicParsing "https://api.github.com/repos/pbatard/libwdi/releases/latest" `
           -Headers @{ "User-Agent" = "unwired-setup" }
    $asset = $rel.assets | Where-Object { $_.name -match '^zadig-[\d.]+\.exe$' } | Select-Object -First 1
    if ($asset) {
      $dst = Join-Path $root "tools\$($asset.name)"
      Invoke-WebRequest -UseBasicParsing $asset.browser_download_url -OutFile $dst
      L "    saved $dst"
      $sig = Get-AuthenticodeSignature $dst
      if ($sig.Status -ne 'Valid' -or $sig.SignerCertificate.Subject -notmatch 'Akeo') {
        Remove-Item -LiteralPath $dst -Force
        L "    !! Zadig is not signed by Akeo - deleted. Get it from https://zadig.akeo.ie"
      }
    } else { L "    zadig asset not found in latest release; get it from https://zadig.akeo.ie" }
  } catch { L "    download failed: $_ ; get it from https://zadig.akeo.ie" }
} else { L "[2/3] Zadig not needed" }

# ---------- usbip-win2 ----------
if (-not (Test-Path (Join-Path $env:ProgramFiles 'USBip\usbip.exe'))) {
  L "[3/3] usbip-win2 is not installed - downloading to tools\ ..."
  & (Join-Path $PSScriptRoot 'get_tools.ps1')
  L "    Install it: run tools\USBip-*-x64.exe"
} else { L "[3/3] usbip-win2: OK" }

L "SETUP_DONE"
