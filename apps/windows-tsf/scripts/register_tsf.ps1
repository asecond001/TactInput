<#
.SYNOPSIS
  Registers TactInput's pure-offline Windows TSF IME DLL (`tactinput_tsf.dll`).
.DESCRIPTION
  Locates the compiled release (or debug) `tactinput_tsf.dll` and invokes `regsvr32.exe`
  to register the COM InprocServer32 CLSID (`{7A4C5419-6E10-4B8E-9C21-107A0C700001}`),
  the Simplified Chinese (`zh-CN`) TSF profile, and keyboard capability categories.
  Run from an elevated PowerShell prompt for system-wide (`HKLM`) registration;
  without elevation, `DllRegisterServer` automatically falls back to per-user (`HKCU`).
#>
[CmdletBinding()]
param(
    [string]$DllPath,
    [switch]$Silent
)

$ErrorActionPreference = 'Stop'
$crateDir = Split-Path -Parent $PSScriptRoot
$repoRoot = Split-Path -Parent (Split-Path -Parent $crateDir)

if (-not $DllPath) {
    $candidates = @()
    if ($env:CARGO_TARGET_DIR) {
        $candidates += (Join-Path $env:CARGO_TARGET_DIR 'release\tactinput_tsf.dll')
        $candidates += (Join-Path $env:CARGO_TARGET_DIR 'debug\tactinput_tsf.dll')
    }
    $candidates += @(
        (Join-Path $repoRoot 'target\release\tactinput_tsf.dll'),
        (Join-Path $crateDir 'target\release\tactinput_tsf.dll'),
        (Join-Path $repoRoot 'target\debug\tactinput_tsf.dll'),
        (Join-Path $crateDir 'target\debug\tactinput_tsf.dll')
    )
    foreach ($c in $candidates) {
        if (Test-Path $c) {
            $DllPath = $c
            break
        }
    }
}

if (-not $DllPath -or -not (Test-Path $DllPath)) {
    Write-Error "tactinput_tsf.dll not found. Build first with: cargo build --release --manifest-path apps/windows-tsf/Cargo.toml"
    exit 1
}

$resolved = (Resolve-Path $DllPath).Path
Write-Host "Registering TactInput TSF IME DLL: $resolved"

$argsList = @()
if ($Silent) { $argsList += '/s' }
$argsList += $resolved

$proc = Start-Process -FilePath 'regsvr32.exe' -ArgumentList $argsList -Wait -PassThru
if ($proc.ExitCode -ne 0) {
    Write-Error "regsvr32.exe failed with exit code $($proc.ExitCode). For system-wide TSF registration, run PowerShell as Administrator."
    exit $proc.ExitCode
}

Write-Host "PASS: TactInput TSF IME registered successfully."
