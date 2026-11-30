<#
.SYNOPSIS
  Builds, audits, packs, and verifies the self-contained Windows release installer for TactInput.

.DESCRIPTION
  1. Builds release artifacts for windows-daemon, windows-tsf, windows-app, and windows-installer.
  2. Runs the mandatory zero-network audit on tactinput_tsf.dll (`cargo tree` + `dumpbin /imports`),
     aborting immediately if WS2_32.dll, WINHTTP.dll, or WININET.dll appears.
  3. Packs TactInput.exe, tactinput-daemon.exe, and tactinput_tsf.dll into:
       - dist\TactInputSetup-<Version>-x64.exe
       - dist\manifest.json
       - dist\SHA256SUMS.txt
  4. Executes `dist\TactInputSetup-<Version>-x64.exe --verify` to validate end-to-end SFX integrity.
#>
[CmdletBinding()]
param(
    [string]$Version = '0.1.0',
    [string]$OutDir,
    [string]$DownloadBaseUrl,
    [string]$Notes,
    [switch]$SkipBuild
)

$ErrorActionPreference = 'Stop'

# Ensure Cargo is on PATH in fresh shells.
$cargoBin = Join-Path $env:USERPROFILE '.cargo\bin'
if ((Test-Path $cargoBin) -and ($env:PATH -notlike "*$cargoBin*")) {
    $env:PATH = "$cargoBin;$env:PATH"
}

$repoRoot = Split-Path -Parent $PSScriptRoot
if (-not $OutDir) {
    $OutDir = Join-Path $repoRoot 'dist'
}

$normalizedVersion = $Version.Trim().TrimStart('v')
$tag = "v$normalizedVersion"
if (-not $DownloadBaseUrl) {
    $DownloadBaseUrl = "https://github.com/asecond001/TactInput/releases/download/$tag"
}
if (-not $Notes) {
    $Notes = "TactInput Windows $tag release — pure-offline TSF IME + E2EE clipboard sync."
}

function Resolve-TargetDir {
    param([Parameter(Mandatory)][string]$ManifestPath)
    $metaJson = & cargo metadata --manifest-path $ManifestPath --no-deps --format-version 1
    if ($LASTEXITCODE -ne 0) {
        throw "cargo metadata failed for $ManifestPath (exit code $LASTEXITCODE)"
    }
    $meta = $metaJson | ConvertFrom-Json
    return $meta.target_directory
}

function Find-Dumpbin {
    $cmd = Get-Command 'dumpbin.exe' -ErrorAction SilentlyContinue
    if ($cmd) {
        return $cmd.Source
    }

    $vswhere = Join-Path ${env:ProgramFiles(x86)} 'Microsoft Visual Studio\Installer\vswhere.exe'
    if (Test-Path $vswhere) {
        $vsPath = & $vswhere -latest -products * -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath
        if ($LASTEXITCODE -eq 0 -and $vsPath) {
            $msvcRoot = Join-Path $vsPath 'VC\Tools\MSVC'
            if (Test-Path $msvcRoot) {
                $found = Get-ChildItem -Path $msvcRoot -Directory |
                    Sort-Object Name -Descending |
                    ForEach-Object { Join-Path $_.FullName 'bin\Hostx64\x64\dumpbin.exe' } |
                    Where-Object { Test-Path $_ } |
                    Select-Object -First 1
                if ($found) {
                    return $found
                }
            }
        }
    }

    $known = 'C:\Program Files\Microsoft Visual Studio\2022\Community\VC\Tools\MSVC\14.44.35207\bin\Hostx64\x64\dumpbin.exe'
    if (Test-Path $known) {
        return $known
    }

    throw 'Unable to locate MSVC dumpbin.exe required for mandatory zero-network TSF DLL audit.'
}

$daemonManifest    = Join-Path $repoRoot 'apps\windows-daemon\Cargo.toml'
$tsfManifest       = Join-Path $repoRoot 'apps\windows-tsf\Cargo.toml'
$appManifest       = Join-Path $repoRoot 'apps\windows-app\Cargo.toml'
$installerManifest = Join-Path $repoRoot 'apps\windows-installer\Cargo.toml'

foreach ($m in @($daemonManifest, $tsfManifest, $appManifest, $installerManifest)) {
    if (-not (Test-Path $m)) {
        throw "Missing required Cargo manifest: $m"
    }
}

Write-Host "=== TactInput Windows Release Pipeline (v$normalizedVersion) ==="

if (-not $SkipBuild) {
    foreach ($entry in @(
        @{ Name = 'windows-daemon';    Manifest = $daemonManifest },
        @{ Name = 'windows-tsf';       Manifest = $tsfManifest },
        @{ Name = 'windows-app';       Manifest = $appManifest },
        @{ Name = 'windows-installer'; Manifest = $installerManifest }
    )) {
        Write-Host "Building release binary: $($entry.Name)..."
        & cargo build --release --manifest-path $entry.Manifest
        if ($LASTEXITCODE -ne 0) {
            throw "Release build failed for $($entry.Name) (exit code $LASTEXITCODE)"
        }
    }
}

$daemonExe = Join-Path (Resolve-TargetDir $daemonManifest) 'release\tactinput-daemon.exe'
$tsfDll    = Join-Path (Resolve-TargetDir $tsfManifest) 'release\tactinput_tsf.dll'
$appExe    = Join-Path (Resolve-TargetDir $appManifest) 'release\TactInput.exe'
$setupStub = Join-Path (Resolve-TargetDir $installerManifest) 'release\tactinput-setup.exe'

foreach ($bin in @($daemonExe, $tsfDll, $appExe, $setupStub)) {
    if (-not (Test-Path $bin)) {
        throw "Expected release artifact not found: $bin"
    }
}

# --- Mandatory Zero-Network Audit on tactinput_tsf.dll ---
Write-Host "Auditing apps/windows-tsf dependency tree (zero-network check)..."
$tsfTree = & cargo tree --manifest-path $tsfManifest --prefix none
if ($LASTEXITCODE -ne 0) {
    throw "cargo tree failed on $tsfManifest (exit code $LASTEXITCODE)"
}
$badCrates = $tsfTree | Select-String -Pattern '(?i)^(mio|hyper)([_-]| )|^[^ ]*(tokio|socket2|tungstenite|mdns|reqwest|ws2_32|winhttp|wininet)'
if ($badCrates) {
    throw "ZERO-NETWORK AUDIT FAILED — forbidden networking crate(s) in windows-tsf:`n$($badCrates -join "`n")"
}

Write-Host "Running mandatory dumpbin /imports zero-network audit on $tsfDll..."
$dumpbin = Find-Dumpbin
$imports = & $dumpbin /imports $tsfDll
if ($LASTEXITCODE -ne 0) {
    throw "dumpbin /imports failed on $tsfDll (exit code $LASTEXITCODE)"
}
$bannedDlls = $imports | Select-String -Pattern '(?i)\b(WS2_32|WINHTTP|WININET)\.dll\b'
if ($bannedDlls) {
    throw "ZERO-NETWORK AUDIT FAILED — forbidden network DLL import(s) found in ${tsfDll}:`n$($bannedDlls -join "`n")"
}
Write-Host "PASS: $tsfDll contains ZERO WS2_32.dll, WINHTTP.dll, or WININET.dll imports."

# --- Pack Self-Contained SFX Installer ---
New-Item -ItemType Directory -Path $OutDir -Force | Out-Null
$installerName = "TactInputSetup-$normalizedVersion-x64.exe"
$setupOut      = Join-Path $OutDir $installerName
$manifestOut   = Join-Path $OutDir 'manifest.json'
$sumsOut       = Join-Path $OutDir 'SHA256SUMS.txt'

Write-Host "Packing self-contained SFX installer -> $setupOut"
& $setupStub --pack `
    --version $normalizedVersion `
    --out $setupOut `
    --manifest-out $manifestOut `
    --sums-out $sumsOut `
    --download-base-url $DownloadBaseUrl `
    --notes $Notes `
    --file "TactInput.exe=$appExe" `
    --file "tactinput-daemon.exe=$daemonExe" `
    --file "tactinput_tsf.dll=$tsfDll"
if ($LASTEXITCODE -ne 0) {
    throw "tactinput-setup --pack failed with exit code $LASTEXITCODE"
}

# --- Verify Self-Contained Integrity ---
Write-Host "Verifying packed SFX installer integrity: $setupOut --verify"
& $setupOut --verify
if ($LASTEXITCODE -ne 0) {
    throw "SFX integrity verification failed for $setupOut (exit code $LASTEXITCODE)"
}

Write-Host ''
Write-Host '=== Windows Release Packaging Complete ==='
Write-Host "  Installer : $setupOut"
Write-Host "  Manifest  : $manifestOut"
Write-Host "  Checksums : $sumsOut"
