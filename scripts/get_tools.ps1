# Downloads usbip-win2 (USB/IP client for Windows) and UsbTreeView into .\tools
$ErrorActionPreference = 'Continue'
$ProgressPreference = 'SilentlyContinue'
$root = Split-Path -Parent $PSScriptRoot
Set-Location -LiteralPath $root
New-Item -ItemType Directory -Force -Path (Join-Path $root 'logs'),(Join-Path $root 'tools') | Out-Null
$log = Join-Path $root 'logs\tools_log.txt'
[IO.File]::WriteAllText($log, "")
function L([string]$s) { Write-Host $s; [IO.File]::AppendAllText($log, "$s`r`n", [Text.Encoding]::UTF8) }
$tools = Join-Path $root 'tools'
New-Item -ItemType Directory -Force -Path $tools | Out-Null
L "=== get_tools $(Get-Date -Format s) ==="

# --- usbip-win2 ---
$existing = Join-Path $env:ProgramFiles 'USBip\usbip.exe'
if (Test-Path $existing) {
  L "[usbip-win2] already installed: $existing"
  & $existing --version 2>&1 | ForEach-Object { L "    $_" }
} else {
  try {
    $rel = Invoke-RestMethod -UseBasicParsing "https://api.github.com/repos/vadimgrn/usbip-win2/releases/latest" `
           -Headers @{ "User-Agent" = "unwired-setup" }
    L "[usbip-win2] latest release: $($rel.tag_name) ($($rel.published_at))"
    $rel.assets | ForEach-Object { L "    asset: $($_.name)" }
    $asset = $rel.assets | Where-Object { $_.name -match 'x64.*\.exe$' -and $_.name -notmatch 'arm64' } |
             Select-Object -First 1
    if ($asset) {
      $dst = Join-Path $tools $asset.name
      Invoke-WebRequest -UseBasicParsing $asset.browser_download_url -OutFile $dst
      L "    saved $dst"
      $sig = Get-AuthenticodeSignature $dst
      L "    signature: $($sig.Status) / $($sig.SignerCertificate.Subject)"
      if ($sig.Status -ne 'Valid') {
        Remove-Item -LiteralPath $dst -Force
        L "    !! the installer is not validly signed - deleted. Download it by hand from https://github.com/vadimgrn/usbip-win2/releases"
      }
    } else { L "    !! x64 installer not found in release assets" }
  } catch { L "    !! download failed: $_" }
}

# --- UsbTreeView ---
try {
  $zip = Join-Path $tools 'UsbTreeView_x64.zip'
  Invoke-WebRequest -UseBasicParsing "https://www.uwe-sieber.de/files/UsbTreeView_x64.zip" -OutFile $zip
  Expand-Archive -Force -Path $zip -DestinationPath (Join-Path $tools 'UsbTreeView')
  L "[UsbTreeView] extracted to tools\UsbTreeView"
} catch { L "[UsbTreeView] !! download failed: $_" }

L "TOOLS_DONE"
