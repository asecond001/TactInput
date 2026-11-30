<#
.SYNOPSIS
  Registers TactInput's pure-offline Windows TSF IME DLL (`tactinput_tsf.dll`) system-wide.
.DESCRIPTION
  Requires Administrator privileges (elevated PowerShell) so Windows TSF registers COM
  InprocServer32 (`HKLM`) and CTF TIP profiles (`{7A4C5419-6E10-4B8E-9C21-107A0C700001}` /
  `{7A4C5419-6E10-4B8E-9C21-107A0C700002}`), grants `ALL APPLICATION PACKAGES` (`*S-1-15-2-1`)
  read+execute ACLs on the DLL directory for UWP/AppContainer apps (Windows 11 Notepad, Edge,
  Terminal, Settings), runs `regsvr32.exe`, and invokes `input.dll!InstallLayoutOrTip` so
  "TactInput 拼音输入法" appears immediately in Windows Settings and `Win + Space`.
#>
[CmdletBinding()]
param(
    [string]$DllPath,
    [switch]$Silent
)

$ErrorActionPreference = 'Stop'

# Verify Administrator elevation up front — HKLM COM + TSF registration requires UAC elevation.
$principal = New-Object Security.Principal.WindowsPrincipal(
    [Security.Principal.WindowsIdentity]::GetCurrent()
)
if (-not $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
    Write-Error "Administrator privileges are required to register TactInput as a system Windows TSF IME (HKLM + CTF). Please re-run this script from an elevated PowerShell prompt (Run as Administrator)."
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
    Write-Error "tactinput_tsf.dll not found. Build first with: cargo build --release --manifest-path apps/windows-tsf/Cargo.toml"
    exit 1
}

$resolved = (Resolve-Path $DllPath).Path
$dllDir = Split-Path -Parent $resolved
Write-Host "Registering TactInput TSF IME DLL: $resolved"

# 1. Grant ALL APPLICATION PACKAGES (AppContainer SID *S-1-15-2-1) RX access so modern UWP/Win11
#    apps (Notepad, Edge, Settings, Terminal) can load tactinput_tsf.dll.
Write-Host "Granting ALL APPLICATION PACKAGES (*S-1-15-2-1) RX permissions on: $dllDir"
& icacls.exe $dllDir /grant '*S-1-15-2-1:(OI)(CI)RX' /Q | Out-Null
if ($LASTEXITCODE -ne 0) {
    Write-Warning "icacls on directory returned exit code $LASTEXITCODE; continuing with file ACL..."
}
& icacls.exe $resolved /grant '*S-1-15-2-1:(RX)' /Q | Out-Null
if ($LASTEXITCODE -ne 0) {
    Write-Warning "icacls on DLL returned exit code $LASTEXITCODE; UWP apps may need manual RX ACL."
}

# 2. Register COM InprocServer32 (HKLM) + TSF Profile/Categories via regsvr32.exe.
$argsList = @()
if ($Silent) { $argsList += '/s' }
$argsList += "`"$resolved`""

$proc = Start-Process -FilePath 'regsvr32.exe' -ArgumentList $argsList -Wait -PassThru
if ($proc.ExitCode -ne 0) {
    Write-Error "regsvr32.exe failed with exit code $($proc.ExitCode)."
    exit $proc.ExitCode
}

# 3. Activate the zh-CN TIP profile in Windows Settings & Win+Space via input.dll!InstallLayoutOrTip.
$tipString = '0804:{7A4C5419-6E10-4B8E-9C21-107A0C700001}{7A4C5419-6E10-4B8E-9C21-107A0C700002}'
if (-not ('TactInput.NativeInputDll' -as [type])) {
    Add-Type -Namespace 'TactInput' -Name 'NativeInputDll' -MemberDefinition @'
        [System.Runtime.InteropServices.DllImport("input.dll", CharSet = System.Runtime.InteropServices.CharSet.Unicode, SetLastError = true)]
        [return: System.Runtime.InteropServices.MarshalAs(System.Runtime.InteropServices.UnmanagedType.Bool)]
        public static extern bool InstallLayoutOrTip(string psz, uint dwFlags);
'@
}

$installed = [TactInput.NativeInputDll]::InstallLayoutOrTip($tipString, 0)
if (-not $installed) {
    Write-Warning "InstallLayoutOrTip returned false (if running under a separate UAC admin account, also open TactInput.exe in your desktop session to enable it for your user profile)."
} else {
    Write-Host "InstallLayoutOrTip activated: $tipString"
}

Write-Host "PASS: TactInput 拼音输入法 registered successfully. Press Win + Space to switch."
