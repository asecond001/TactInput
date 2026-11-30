<#
.SYNOPSIS
  Unregisters TactInput's pure-offline Windows TSF IME DLL (`tactinput_tsf.dll`) system-wide.
.DESCRIPTION
  Requires Administrator privileges (elevated PowerShell) so Windows TSF cleanly removes
  the active user TIP via `input.dll!InstallLayoutOrTip` (`ILOT_UNINSTALL`) and unregisters
  the system-wide `HKLM` COM CLSID and CTF TIP profiles via `regsvr32.exe /u`.
#>
[CmdletBinding()]
param(
    [string]$DllPath,
    [switch]$Silent
)

$ErrorActionPreference = 'Stop'

# Verify Administrator elevation up front — HKLM COM + TSF unregistration requires UAC elevation.
$principal = New-Object Security.Principal.WindowsPrincipal(
    [Security.Principal.WindowsIdentity]::GetCurrent()
)
if (-not $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
    Write-Error "Administrator privileges are required to unregister TactInput from Windows TSF (HKLM + CTF). Please re-run this script from an elevated PowerShell prompt (Run as Administrator)."
    exit 5
}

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

# 1. Remove the zh-CN TIP profile from the active keyboard switcher via input.dll!InstallLayoutOrTip(ILOT_UNINSTALL).
$tipString = '0804:{7A4C5419-6E10-4B8E-9C21-107A0C700001}{7A4C5419-6E10-4B8E-9C21-107A0C700002}'
$ILOT_UNINSTALL = [uint32]0x00000001
if (-not ('TactInput.NativeInputDll' -as [type])) {
    Add-Type -Namespace 'TactInput' -Name 'NativeInputDll' -MemberDefinition @'
        [System.Runtime.InteropServices.DllImport("input.dll", CharSet = System.Runtime.InteropServices.CharSet.Unicode, SetLastError = true)]
        [return: System.Runtime.InteropServices.MarshalAs(System.Runtime.InteropServices.UnmanagedType.Bool)]
        public static extern bool InstallLayoutOrTip(string psz, uint dwFlags);
'@
}

$removed = [TactInput.NativeInputDll]::InstallLayoutOrTip($tipString, $ILOT_UNINSTALL)
if ($removed) {
    Write-Host "InstallLayoutOrTip(ILOT_UNINSTALL) removed: $tipString"
}

# 2. Unregister TSF Profile/Categories + HKLM COM InprocServer32 via regsvr32.exe /u.
$argsList = @('/u')
if ($Silent) { $argsList += '/s' }
$argsList += "`"$resolved`""

$proc = Start-Process -FilePath 'regsvr32.exe' -ArgumentList $argsList -Wait -PassThru
if ($proc.ExitCode -ne 0) {
    Write-Error "regsvr32.exe /u failed with exit code $($proc.ExitCode)."
    exit $proc.ExitCode
}

Write-Host "PASS: TactInput 拼音输入法 unregistered cleanly."
