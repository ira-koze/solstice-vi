<#
.SYNOPSIS
    Import and optimize Solstice VI in-game screenshots or F11 forensics captures for docs/images/screenshots/.

.DESCRIPTION
    Converts a user-supplied screenshot (or the latest F11 forensics burst from your local cache)
    into a clean, metadata-stripped, web-optimized JPEG under docs/images/screenshots/ so you can
    drop real in-game FPS, F1 menu, F4 trainer, or driving captures straight into README.md.

.PARAMETER Slot
    Target showcase slot name (default: gameplay-city).
    Suggested slots: gameplay-city, f1-menu, f3-telemetry, f4-trainer, f11-heatmap

.PARAMETER Source
    Optional path to an input PNG/JPG/BMP image or a burst_* capture directory.
    When omitted, uses the most recent F11 burst directory in your configured cache folder.

.PARAMETER MaxWidth
    Maximum output width in pixels (default: 1600, preserves aspect ratio).

.PARAMETER Quality
    JPEG quality 1-100 (default: 90).

.EXAMPLE
    powershell -NoProfile -ExecutionPolicy Bypass -File .\scripts\capture-showcase.ps1 -Slot gameplay-city

.EXAMPLE
    powershell -NoProfile -ExecutionPolicy Bypass -File .\scripts\capture-showcase.ps1 -Slot f4-trainer -Source "D:\Captures\trainer.png"
#>
[CmdletBinding()]
param(
    [ValidatePattern('^[a-z0-9][a-z0-9_-]{1,48}$')]
    [string]$Slot = 'gameplay-city',
    [string]$Source = '',
    [int]$MaxWidth = 1600,
    [ValidateRange(60, 98)]
    [int]$Quality = 90
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$repoRoot = Split-Path -Parent $PSScriptRoot
$outDir = Join-Path $repoRoot 'docs\images\screenshots'
New-Item -ItemType Directory -Force -Path $outDir | Out-Null

function Resolve-CacheDir {
    if ($env:SOLSTICE_CACHE_DIR) { return $env:SOLSTICE_CACHE_DIR }
    if ($env:DARNER_CACHE_DIR)   { return $env:DARNER_CACHE_DIR }
    $pathsJson = Join-Path $repoRoot 'solstice_paths.json'
    if (Test-Path $pathsJson) {
        try {
            $cfg = Get-Content -Raw $pathsJson | ConvertFrom-Json
            if ($cfg.cache_dir) { return [string]$cfg.cache_dir }
        } catch {}
    }
    if ($env:LOCALAPPDATA) {
        return (Join-Path $env:LOCALAPPDATA 'darner\cache')
    }
    return ''
}

$inputFile = ''
if ($Source) {
    if (Test-Path -Path $Source -PathType Container) {
        $prefer = if ($Slot -like '*heatmap*') { 'jumpiness_heatmap.png' } else { 'frame_00.png' }
        $candidate = Join-Path $Source $prefer
        if (Test-Path $candidate) {
            $inputFile = $candidate
        } else {
            $firstImg = Get-ChildItem -Path $Source -File | Where-Object { $_.Extension -in @('.png', '.jpg', '.jpeg', '.bmp') } | Sort-Object Name | Select-Object -First 1
            if ($firstImg) { $inputFile = $firstImg.FullName }
        }
    } elseif (Test-Path -Path $Source -PathType Leaf) {
        $inputFile = (Resolve-Path $Source).Path
    } else {
        throw "Source path not found: $Source"
    }
} else {
    $cacheDir = Resolve-CacheDir
    $capturesRoot = if ($cacheDir) { Join-Path $cacheDir 'captures' } else { '' }
    if (-not $capturesRoot -or -not (Test-Path $capturesRoot)) {
        throw "No -Source given and no captures folder found. Press F11 in-game first, or pass -Source <path-to-image>."
    }
    $latestBurst = Get-ChildItem -Path $capturesRoot -Directory -Filter 'burst_*' | Sort-Object LastWriteTime -Descending | Select-Object -First 1
    if (-not $latestBurst) {
        throw "No F11 burst_* folders found in $capturesRoot. Press F11 in-game or pass -Source <path-to-image>."
    }
    $prefer = if ($Slot -like '*heatmap*') { 'jumpiness_heatmap.png' } else { 'frame_00.png' }
    $candidate = Join-Path $latestBurst.FullName $prefer
    if (-not (Test-Path $candidate)) {
        throw "Expected $prefer inside $($latestBurst.FullName)"
    }
    $inputFile = $candidate
}

Add-Type -AssemblyName System.Drawing

$outPath = Join-Path $outDir "$Slot.jpg"
$srcImg = [System.Drawing.Image]::FromFile($inputFile)
try {
    $newW = $srcImg.Width
    $newH = $srcImg.Height
    if ($MaxWidth -gt 0 -and $newW -gt $MaxWidth) {
        $scale = [double]$MaxWidth / [double]$newW
        $newW = $MaxWidth
        $newH = [int][Math]::Round($srcImg.Height * $scale)
    }

    # Redraw onto a fresh 24bpp RGB bitmap to strip any EXIF/source metadata cleanly.
    $bmp = New-Object System.Drawing.Bitmap($newW, $newH, [System.Drawing.Imaging.PixelFormat]::Format24bppRgb)
    try {
        $gfx = [System.Drawing.Graphics]::FromImage($bmp)
        try {
            $gfx.CompositingQuality = [System.Drawing.Drawing2D.CompositingQuality]::HighQuality
            $gfx.InterpolationMode  = [System.Drawing.Drawing2D.InterpolationMode]::HighQualityBicubic
            $gfx.SmoothingMode      = [System.Drawing.Drawing2D.SmoothingMode]::HighQuality
            $gfx.DrawImage($srcImg, 0, 0, $newW, $newH)
        } finally {
            $gfx.Dispose()
        }

        $codec = [System.Drawing.Imaging.ImageCodecInfo]::GetImageEncoders() | Where-Object { $_.MimeType -eq 'image/jpeg' } | Select-Object -First 1
        $encParams = New-Object System.Drawing.Imaging.EncoderParameters(1)
        $encParams.Param[0] = New-Object System.Drawing.Imaging.EncoderParameter([System.Drawing.Imaging.Encoder]::Quality, [long]$Quality)
        $bmp.Save($outPath, $codec, $encParams)
    } finally {
        $bmp.Dispose()
    }
} finally {
    $srcImg.Dispose()
}

$kb = [Math]::Round((Get-Item $outPath).Length / 1KB, 1)
Write-Host "[OK] Saved docs/images/screenshots/$Slot.jpg (${newW}x${newH}, ${kb} KB, metadata stripped)" -ForegroundColor Green
Write-Host ""
Write-Host "Markdown snippet for README.md:" -ForegroundColor Cyan
Write-Host "![Solstice VI — $Slot](docs/images/screenshots/$Slot.jpg)"
