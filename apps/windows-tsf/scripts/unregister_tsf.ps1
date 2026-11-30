<#
.SYNOPSIS
  Unregisters TactInput's pure-offline Windows TSF IME DLL (`tactinput_tsf.dll`).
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
    Write-Error "tactinput_tsf.dll not found. Specify -DllPath explicitly."
    exit 1
}

$resolved = (Resolve-Path $DllPath).Path
Write-Host "Unregistering TactInput TSF IME DLL: $resolved"

$argsList = @('/u')
if ($Silent) { $argsList += '/s' }
$argsList += $resolved

$proc = Start-Process -FilePath 'regsvr32.exe' -ArgumentList $argsList -Wait -PassThru
if ($proc.ExitCode -ne 0) {
    Write-Error "regsvr32.exe /u failed with exit code $($proc.ExitCode)."
    exit $proc.ExitCode
}

Write-Host "PASS: TactInput TSF IME unregistered cleanly."
