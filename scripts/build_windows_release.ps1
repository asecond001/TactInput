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
    [string]$Version = '0.9.1',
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

$daemonManifest      = Join-Path $repoRoot 'apps\windows-daemon\Cargo.toml'
$imeEngineManifest   = Join-Path $repoRoot 'apps\windows-ime-engine\Cargo.toml'
$tsfManifest         = Join-Path $repoRoot 'apps\windows-tsf\Cargo.toml'
$appManifest         = Join-Path $repoRoot 'apps\windows-app\Cargo.toml'
$installerManifest   = Join-Path $repoRoot 'apps\windows-installer\Cargo.toml'
$dictBuilderManifest = Join-Path $repoRoot 'tools\tact-dict-builder\Cargo.toml'

foreach ($m in @($daemonManifest, $imeEngineManifest, $tsfManifest, $appManifest, $installerManifest, $dictBuilderManifest)) {
    if (-not (Test-Path $m)) {
        throw "Missing required Cargo manifest: $m"
    }
}

Write-Host "=== TactInput Windows Release Pipeline (v$normalizedVersion) ==="

if (-not $SkipBuild) {
    foreach ($entry in @(
        @{ Name = 'windows-daemon';     Manifest = $daemonManifest },
        @{ Name = 'windows-ime-engine'; Manifest = $imeEngineManifest },
        @{ Name = 'windows-tsf';        Manifest = $tsfManifest },
        @{ Name = 'windows-app';        Manifest = $appManifest },
        @{ Name = 'windows-installer';  Manifest = $installerManifest },
        @{ Name = 'tact-dict-builder';  Manifest = $dictBuilderManifest }
    )) {
        Write-Host "Building release binary: $($entry.Name)..."
        & cargo build --release --manifest-path $entry.Manifest
        if ($LASTEXITCODE -ne 0) {
            throw "Release build failed for $($entry.Name) (exit code $LASTEXITCODE)"
        }
    }
}

$daemonExe      = Join-Path (Resolve-TargetDir $daemonManifest) 'release\tactinput-daemon.exe'
$imeEngineExe   = Join-Path (Resolve-TargetDir $imeEngineManifest) 'release\tactinput-ime-engine.exe'
$tsfDll         = Join-Path (Resolve-TargetDir $tsfManifest) 'release\tactinput_tsf.dll'
$appExe         = Join-Path (Resolve-TargetDir $appManifest) 'release\TactInput.exe'
$setupStub      = Join-Path (Resolve-TargetDir $installerManifest) 'release\tactinput-setup.exe'
$dictBuilderExe = Join-Path (Resolve-TargetDir $dictBuilderManifest) 'release\tact-dict-builder.exe'
$brandIco       = Join-Path $RepoRoot 'assets\icons\tactinput.ico'

foreach ($bin in @($daemonExe, $imeEngineExe, $tsfDll, $appExe, $setupStub, $dictBuilderExe, $brandIco)) {
    if (-not (Test-Path $bin)) {
        throw "Expected release artifact not found: $bin"
    }
}

# --- Mandatory Zero-Network Audit on tactinput_tsf.dll & tactinput-ime-engine.exe ---
$badPattern = '(?i)^(mio|hyper)([_-]| )|^[^ ]*(tokio|socket2|tungstenite|mdns|reqwest|ws2_32|winhttp|wininet)'
foreach ($offlineManifest in @($tsfManifest, $imeEngineManifest)) {
    Write-Host "Auditing $offlineManifest dependency tree (zero-network check)..."
    $depTree = & cargo tree --manifest-path $offlineManifest --prefix none
    if ($LASTEXITCODE -ne 0) {
        throw "cargo tree failed on $offlineManifest (exit code $LASTEXITCODE)"
    }
    $badCrates = $depTree | Select-String -Pattern $badPattern
    if ($badCrates) {
        throw "ZERO-NETWORK AUDIT FAILED — forbidden networking crate(s) in ${offlineManifest}:`n$($badCrates -join "`n")"
    }
}

$dumpbin = Find-Dumpbin
foreach ($auditBin in @($tsfDll, $imeEngineExe)) {
    Write-Host "Running mandatory dumpbin /imports zero-network audit on $auditBin..."
    $imports = & $dumpbin /imports $auditBin
    if ($LASTEXITCODE -ne 0) {
        throw "dumpbin /imports failed on $auditBin (exit code $LASTEXITCODE)"
    }
    $bannedDlls = $imports | Select-String -Pattern '(?i)\b(WS2_32|WINHTTP|WININET)\.dll\b'
    if ($bannedDlls) {
        throw "ZERO-NETWORK AUDIT FAILED — forbidden network DLL import(s) found in ${auditBin}:`n$($bannedDlls -join "`n")"
    }
    Write-Host "PASS: $auditBin contains ZERO WS2_32.dll, WINHTTP.dll, or WININET.dll imports."
}

# --- Ensure V2 Base Dictionaries (`base_zh.tactdict` + `base_en.tactdict`) ---
$baseZhDict = Join-Path $repoRoot 'assets\dicts\base_zh.tactdict'
$baseEnDict = Join-Path $repoRoot 'assets\dicts\base_en.tactdict'
if (-not (Test-Path $baseZhDict) -or -not (Test-Path $baseEnDict)) {
    Write-Host "Building V2 base dictionaries via scripts/build_base_dicts.py..."
    $pyCmd = Get-Command python -ErrorAction SilentlyContinue
    if (-not $pyCmd) { $pyCmd = Get-Command python3 -ErrorAction SilentlyContinue }
    if (-not $pyCmd) {
        throw "Python 3 is required to compile missing base dictionaries ($baseZhDict / $baseEnDict)."
    }
    & $pyCmd.Source (Join-Path $repoRoot 'scripts\build_base_dicts.py')
    if ($LASTEXITCODE -ne 0) {
        throw "scripts/build_base_dicts.py failed with exit code $LASTEXITCODE"
    }
}
foreach ($dictFile in @($baseZhDict, $baseEnDict)) {
    if (-not (Test-Path $dictFile)) {
        throw "Expected compiled base dictionary not found: $dictFile"
    }
}

# --- Compile Built-in Domain Topic Dictionaries (`builtin-*.tactdict`) + Manifests ---
New-Item -ItemType Directory -Path $OutDir -Force | Out-Null
$packsSrcDir = Join-Path $repoRoot 'assets\dicts\packs'
$packsOutDir = Join-Path $OutDir 'packs'
New-Item -ItemType Directory -Path $packsOutDir -Force | Out-Null
Get-ChildItem -Path $packsOutDir -Filter '*.tactdict' -ErrorAction SilentlyContinue | Remove-Item -Force
$builtinManifestOut = Join-Path $packsOutDir 'builtin_manifest.json'
if (Test-Path $builtinManifestOut) {
    Remove-Item -Path $builtinManifestOut -Force
}

$builtinPackIds = @('builtin-games', 'builtin-tech-digital', 'builtin-ai-llm')
$compiledPackPaths = @()
foreach ($packId in $builtinPackIds) {
    $srcTxt = Join-Path $packsSrcDir "$packId.txt"
    if (-not (Test-Path $srcTxt)) {
        throw "Missing built-in dictionary source file: $srcTxt"
    }
    $outTactdict = Join-Path $packsOutDir "$packId.tactdict"
    Write-Host "Compiling built-in topic pack: $packId -> $outTactdict"
    & $dictBuilderExe compile `
        --input $srcTxt `
        --kind topic `
        --bias -1000 `
        --output $outTactdict
    if ($LASTEXITCODE -ne 0) {
        throw "tact-dict-builder compile failed for $packId (exit code $LASTEXITCODE)"
    }
    $compiledPackPaths += @{ Id = $packId; Path = $outTactdict }
}

$dictMetaJson = Join-Path $packsSrcDir 'meta.json'
$dictManifestOut = Join-Path $OutDir 'dict-manifest.json'
Write-Host "Generating remote dict-manifest.json + bundled builtin_manifest.json..."
& $dictBuilderExe build-manifest `
    --dir $packsOutDir `
    --base-url $DownloadBaseUrl `
    --out $dictManifestOut `
    --builtin-out $builtinManifestOut `
    --meta $dictMetaJson `
    --pack-version $normalizedVersion
if ($LASTEXITCODE -ne 0) {
    throw "tact-dict-builder build-manifest failed with exit code $LASTEXITCODE"
}
if (-not (Test-Path $dictManifestOut) -or -not (Test-Path $builtinManifestOut)) {
    throw "Expected dictionary manifest files were not created."
}

# --- Pack Self-Contained SFX Installer ---
$installerName = "TactInputSetup-$normalizedVersion-x64.exe"
$setupOut      = Join-Path $OutDir $installerName
$manifestOut   = Join-Path $OutDir 'manifest.json'
$sumsOut       = Join-Path $OutDir 'SHA256SUMS.txt'

$packArgs = @(
    '--pack',
    '--version', $normalizedVersion,
    '--out', $setupOut,
    '--manifest-out', $manifestOut,
    '--sums-out', $sumsOut,
    '--download-base-url', $DownloadBaseUrl,
    '--notes', $Notes,
    '--file', "TactInput.exe=$appExe",
    '--file', "tactinput-daemon.exe=$daemonExe",
    '--file', "tactinput-ime-engine.exe=$imeEngineExe",
    '--file', "tactinput_tsf.dll=$tsfDll",
    '--file', "tactinput.ico=$brandIco",
    '--file', "dicts/base_zh.tactdict=$baseZhDict",
    '--file', "dicts/base_en.tactdict=$baseEnDict",
    '--file', "dicts/packs/builtin_manifest.json=$builtinManifestOut"
)
foreach ($cp in $compiledPackPaths) {
    $packArgs += @('--file', "dicts/packs/$($cp.Id).tactdict=$($cp.Path)")
}

Write-Host "Packing self-contained SFX installer -> $setupOut"
& $setupStub @packArgs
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
Write-Host "  Installer    : $setupOut"
Write-Host "  Manifest     : $manifestOut"
Write-Host "  Checksums    : $sumsOut"
Write-Host "  DictManifest : $dictManifestOut"
foreach ($cp in $compiledPackPaths) {
    Write-Host "  DictPack     : $($cp.Path)"
}
