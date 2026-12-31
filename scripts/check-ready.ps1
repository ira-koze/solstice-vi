<#
.SYNOPSIS
    Solstice VI Windows Readiness Check (DirectX 12 Native, Agility SDK, FSR/DLSS, BIOS ReBAR/SAM).

.DESCRIPTION
    Read-only diagnostic script for any Solstice VI installation. Verifies binaries,
    redistributable SDK folders, your supplied Xbox Series title directory, and
    runs `darner.exe native-card` to confirm D3D12 Native prerequisites.

.PARAMETER RuntimeDir
    Folder containing `darner.exe` and `native\darner_native.dll` (default: script parent or current dir).

.PARAMETER GameDir
    Folder containing your supplied `game_scarlett_master.exe` (default: SOLSTICE_GAME_DIR / DARNER_GAME_DIR / solstice_paths.json / RuntimeDir).

.EXAMPLE
    powershell -NoProfile -ExecutionPolicy Bypass -File .\scripts\check-ready.ps1 -GameDir "D:\Games\MyTitle"
#>
[CmdletBinding()]
param(
    [string]$RuntimeDir = '',
    [string]$GameDir = ''
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

if (-not $RuntimeDir) {
    $parent = Split-Path -Parent $PSScriptRoot
    if (Test-Path (Join-Path $parent 'darner.exe')) {
        $RuntimeDir = $parent
    } elseif (Test-Path (Join-Path (Get-Location) 'darner.exe')) {
        $RuntimeDir = (Get-Location).Path
    } else {
        $RuntimeDir = $parent
    }
}

$pathsJson = Join-Path $RuntimeDir 'solstice_paths.json'
if (-not $GameDir) {
    if ($env:SOLSTICE_GAME_DIR) {
        $GameDir = $env:SOLSTICE_GAME_DIR
    } elseif ($env:DARNER_GAME_DIR) {
        $GameDir = $env:DARNER_GAME_DIR
    } elseif (Test-Path $pathsJson) {
        try {
            $cfg = Get-Content -Raw $pathsJson | ConvertFrom-Json
            if ($cfg.game_dir) { $GameDir = [string]$cfg.game_dir }
        } catch {}
    }
    if (-not $GameDir) { $GameDir = $RuntimeDir }
}

$failures = 0
function Report-Check([bool]$Ok, [string]$Label, [string]$Detail) {
    if ($Ok) {
        Write-Host "[OK]   $Label — $Detail" -ForegroundColor Green
    } else {
        Write-Host "[WARN] $Label — $Detail" -ForegroundColor Yellow
    }
}
function Report-Req([bool]$Ok, [string]$Label, [string]$Detail) {
    if ($Ok) {
        Write-Host "[OK]   $Label — $Detail" -ForegroundColor Green
    } else {
        Write-Host "[FAIL] $Label — $Detail" -ForegroundColor Red
        $script:failures++
    }
}

Write-Host "=== Solstice VI Readiness Check ===" -ForegroundColor Cyan
Write-Host "RuntimeDir: $RuntimeDir"
Write-Host "GameDir:    $GameDir"
Write-Host ""

$darnerExe  = Join-Path $RuntimeDir 'darner.exe'
$nativeDll  = Join-Path $RuntimeDir 'native\darner_native.dll'
$nativeExe  = Join-Path $RuntimeDir 'native\darner-native.exe'
$launcher   = Join-Path $RuntimeDir 'Solstice-Launcher.exe'
$studioPy   = Join-Path $RuntimeDir 'Solstice-Studio\solstice_studio.py'
$gameExe    = Join-Path $GameDir 'game_scarlett_master.exe'
$agilityDll = Join-Path $RuntimeDir 'D3D12\D3D12Core.dll'
$fsrDir     = Join-Path $RuntimeDir 'fsr'
$dlssDir    = Join-Path $RuntimeDir 'dlss'

Report-Req   (Test-Path $darnerExe)  'darner.exe'                $darnerExe
Report-Req   (Test-Path $nativeDll)  'native\darner_native.dll'  $nativeDll
Report-Req   (Test-Path $nativeExe)  'native\darner-native.exe'  $nativeExe
Report-Check (Test-Path $launcher)   'Solstice-Launcher.exe'     $(if (Test-Path $launcher) { 'present' } else { 'optional WebView2 shell missing' })
Report-Check (Test-Path $studioPy)   'Solstice Studio'           $(if (Test-Path $studioPy) { 'present' } else { 'not staged beside runtime' })
Report-Req   (Test-Path $gameExe)    'Supplied title executable' $(if (Test-Path $gameExe) { $gameExe } else { 'missing — set -GameDir, SOLSTICE_GAME_DIR, or solstice_paths.json' })
Report-Check (Test-Path $agilityDll) 'D3D12 Agility SDK'         $(if (Test-Path $agilityDll) { 'unpacked beside darner.exe' } else { 'will unpack automatically on first darner.exe run' })
Report-Check ((Test-Path $fsrDir) -or (Test-Path $dlssDir)) 'Upscaler SDK (FSR/DLSS)' $(
    if ((Test-Path $fsrDir) -and (Test-Path $dlssDir)) { 'fsr\ and dlss\ present' }
    elseif (Test-Path $fsrDir) { 'fsr\ present (AMD/universal FSR)' }
    elseif (Test-Path $dlssDir) { 'dlss\ present (NVIDIA DLSS)' }
    else { 'run .\darner.exe get-fsr or .\darner.exe get-dlss' }
)

if (Test-Path $darnerExe) {
    Write-Host ""
    Write-Host "--- Running darner.exe native-card ---" -ForegroundColor Cyan
    & $darnerExe native-card
    if ($LASTEXITCODE -ne 0) {
        Write-Host "[FAIL] darner.exe native-card exited with code $LASTEXITCODE" -ForegroundColor Red
        $failures++
    }
}

Write-Host ""
if ($failures -eq 0) {
    Write-Host "Solstice VI readiness check passed." -ForegroundColor Green
    exit 0
} else {
    Write-Host "Solstice VI readiness check found $failures required item(s) to resolve." -ForegroundColor Red
    exit 1
}
