# One-shot release build: workspace binaries + the WiX MSI installer.
#
# Invoked via build-release.cmd; can also be run directly:
#   powershell -NoProfile -ExecutionPolicy Bypass -File build-release.ps1
#
# Resolves WiX Toolset v3 (candle.exe/light.exe) in this order: a previously-downloaded
# wix\bin, the WIX environment variable (set by a Chocolatey/manual install), then PATH.
# If none of those have it, downloads the portable wix314-binaries.zip (see wix/README.md
# for why v3 rather than the paid-EULA v4+ toolchain) into wix\bin and uses that.

$ErrorActionPreference = 'Stop'
$RepoRoot = Split-Path -Parent $MyInvocation.MyCommand.Path
Set-Location $RepoRoot

function Invoke-Checked {
    param(
        [Parameter(Mandatory)][string]$Exe,
        [Parameter(Mandatory)][string[]]$CmdArgs,
        [Parameter(Mandatory)][string]$Description
    )
    Write-Host "==> $Description" -ForegroundColor Cyan
    & $Exe @CmdArgs
    if ($LASTEXITCODE -ne 0) {
        throw "$Description failed (exit code $LASTEXITCODE): $Exe $($CmdArgs -join ' ')"
    }
}

function Test-WixBin([string]$Dir) {
    (Test-Path (Join-Path $Dir 'candle.exe')) -and (Test-Path (Join-Path $Dir 'light.exe'))
}

# 1. Release binaries (lockwatcher-svc.exe, lockwatcher-tray.exe) -----------
Invoke-Checked -Exe 'cargo' -CmdArgs @('build', '--release') -Description 'cargo build --release'

# 2. cargo-wix subcommand ----------------------------------------------------
& cargo wix --version | Out-Null
if ($LASTEXITCODE -ne 0) {
    Invoke-Checked -Exe 'cargo' -CmdArgs @('install', 'cargo-wix') -Description 'cargo install cargo-wix'
}

# 3. WiX Toolset v3 binaries --------------------------------------------------
$WixBinDir = Join-Path $RepoRoot 'wix\bin'
$wixBinPath = $null

if (Test-WixBin $WixBinDir) {
    $wixBinPath = $WixBinDir
} elseif ($env:WIX -and (Test-WixBin (Join-Path $env:WIX 'bin'))) {
    $wixBinPath = Join-Path $env:WIX 'bin'
} else {
    $candleOnPath = Get-Command candle.exe -ErrorAction SilentlyContinue
    $lightOnPath = Get-Command light.exe -ErrorAction SilentlyContinue
    if ($candleOnPath -and $lightOnPath) {
        $wixBinPath = Split-Path -Parent $candleOnPath.Source
    }
}

if (-not $wixBinPath) {
    Write-Host '==> WiX Toolset v3 not found (checked wix\bin, WIX env var, PATH) - downloading portable binaries' -ForegroundColor Cyan
    $zipUrl = 'https://github.com/wixtoolset/wix3/releases/download/wix3141rtm/wix314-binaries.zip'
    $zipPath = Join-Path $env:TEMP 'wix314-binaries.zip'
    Invoke-WebRequest -Uri $zipUrl -OutFile $zipPath -UseBasicParsing
    New-Item -ItemType Directory -Force -Path $WixBinDir | Out-Null
    Expand-Archive -Path $zipPath -DestinationPath $WixBinDir -Force
    Remove-Item $zipPath -Force
    if (-not (Test-WixBin $WixBinDir)) {
        throw "Downloaded WiX zip did not produce candle.exe/light.exe directly under $WixBinDir - inspect the archive layout at $zipUrl"
    }
    $wixBinPath = $WixBinDir
}
Write-Host "==> Using WiX Toolset at $wixBinPath" -ForegroundColor DarkGray

# 4. MSI ----------------------------------------------------------------------
$msiOut = Join-Path $RepoRoot 'target\wix\LockWatcher.msi'
Invoke-Checked -Exe 'cargo' -CmdArgs @(
    'wix', '-p', 'lockwatcher-svc', '--no-build',
    '--bin-path', $wixBinPath,
    '--target-bin-dir', 'target\release',
    '-I', 'wix\main.wxs',
    '-n', 'LockWatcher',
    '-o', $msiOut
) -Description 'cargo wix (build MSI)'

Write-Host ''
Write-Host 'Build complete:' -ForegroundColor Green
Write-Host '  Service: target\release\lockwatcher-svc.exe'
Write-Host '  Tray:    target\release\lockwatcher-tray.exe'
Write-Host "  MSI:     $msiOut"
