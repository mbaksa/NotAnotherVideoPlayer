# Builds the Windows release: dist\NAVP-<ver>-windows-x64.zip (portable)
# and dist\NAVP-<ver>-windows-x64-setup.exe (Inno Setup installer).
#
# Usage (PowerShell, from the repository root):
#   scripts\package-windows.ps1 [-FfmpegDir C:\path\to\ffmpeg-shared]
#
# Without -FfmpegDir (or $env:FFMPEG_DIR) a GPL shared build of FFmpeg 9.1 is
# downloaded from https://github.com/FFmpeg-Builds/FFmpeg-Builds. Needs: Rust (MSVC),
# LLVM (for bindgen: $env:LIBCLANG_PATH) and, for the installer, Inno Setup 6.
param([string]$FfmpegDir = $env:FFMPEG_DIR)
$ErrorActionPreference = "Stop"
Set-Location (Join-Path $PSScriptRoot "..")

$version = (Select-String -Path Cargo.toml -Pattern '^version = "(.*)"' | Select-Object -First 1).Matches.Groups[1].Value
$dist = Join-Path (Get-Location) "dist"
New-Item -ItemType Directory -Force -Path $dist | Out-Null

$env:FFMPEG_DIR = & (Join-Path $PSScriptRoot "prepare-ffmpeg-windows.ps1") -FfmpegDir $FfmpegDir
Write-Host ">> FFMPEG_DIR = $env:FFMPEG_DIR"

Write-Host ">> building navp $version"
cargo build --release --locked
if ($LASTEXITCODE -ne 0) { throw "cargo build failed" }

$stage = Join-Path $dist "NAVP"
if (Test-Path $stage) { Remove-Item -Recurse -Force $stage }
New-Item -ItemType Directory -Force -Path $stage | Out-Null
Copy-Item target\release\navp.exe $stage
Copy-Item (Join-Path $env:FFMPEG_DIR "bin\*.dll") $stage
Copy-Item LICENSE, NOTICE.md, README.md $stage
Copy-Item third_party\shaders\LICENSES.txt (Join-Path $stage "SHADER-LICENSES.txt")
@"
NAVP $version for Windows

Run navp.exe. Everything it needs is in this folder; settings are kept in
%APPDATA%\NotAnotherVideoPlayer.

NAVP is free software under the GNU GPL v3 or later (see LICENSE);
source: https://github.com/mbaksa/NotAnotherVideoPlayer. The GPU shaders built into it
are MIT and LGPL-3.0 licensed (see SHADER-LICENSES.txt). The bundled FFmpeg libraries
(av*.dll, sw*.dll) are from https://github.com/FFmpeg-Builds/FFmpeg-Builds, also GPL v3;
their source code is available at https://ffmpeg.org.
"@ | Set-Content -Encoding UTF8 (Join-Path $stage "README-WINDOWS.txt")

$zipOut = Join-Path $dist "NAVP-$version-windows-x64.zip"
if (Test-Path $zipOut) { Remove-Item $zipOut }
Compress-Archive -Path "$stage\*" -DestinationPath $zipOut
Write-Host ">> $zipOut"

$iscc = Get-Command iscc -ErrorAction SilentlyContinue
if (-not $iscc) { $iscc = Get-Item "${env:ProgramFiles(x86)}\Inno Setup 6\ISCC.exe" -ErrorAction SilentlyContinue }
if ($iscc) {
    & $iscc.Source "/DAppVersion=$version" "/DSourceDir=$stage" packaging\windows\navp.iss
    if ($LASTEXITCODE -ne 0) { throw "Inno Setup failed" }
} else {
    Write-Warning "Inno Setup (iscc) not found; skipping the installer"
}
