#!/usr/bin/env bash
# Builds navp.exe for Windows on Linux, for trying it in a Windows VM:
# target/x86_64-pc-windows-msvc/release/ then holds navp.exe and the FFmpeg
# DLLs beside it, ready to run from that folder.
#
# Needs: cargo-xwin (`cargo install cargo-xwin`; on first use it downloads the
# MSVC CRT and Windows SDK, under Microsoft's license), clang and lld, and
# `rustup target add x86_64-pc-windows-msvc`. The FFmpeg 9.1 shared build the
# Windows packages use is downloaded into ffmpeg-build/ if it isn't there.
#
# Needs llvm-rc too (the icon and version info, through winresource).
#
# How it differs from the release build:
# - GPUI's shaders go in as source and Windows' own d3dcompiler_47.dll
#   compiles them when the program starts (GPUI_RUNTIME_SHADERS), because
#   fxc.exe runs only on Windows.
# - The program has a console window with its log (NAVP_CONSOLE).
# - No DVD menus (Windows builds never have libdvdnav).
# Packages for Windows come from scripts/package-windows.ps1, on Windows.
set -euo pipefail
cd "$(dirname "$0")/.."

name=ffmpeg-n9.1-latest-win64-gpl-shared-9.1
ffmpeg=$PWD/ffmpeg-build/$name
if [ ! -f "$ffmpeg/include/libavcodec/avcodec.h" ]; then
    mkdir -p ffmpeg-build
    echo ">> downloading FFmpeg ($name)"
    curl -fL -o "ffmpeg-build/$name.zip" \
        "https://github.com/FFmpeg-Builds/FFmpeg-Builds/releases/download/latest/$name.zip"
    (cd ffmpeg-build && unzip -q -o "$name.zip")
fi

# GPUI's manifest (Common Controls 6, per-monitor DPI) is embedded by its
# build script only on Windows; without it the exe doesn't start
# ("TaskDialogIndirect could not be located"). lld-link embeds it here.
manifest=$PWD/third_party/gpui/resources/windows/gpui.manifest.xml
FFMPEG_DIR=$ffmpeg NAVP_NO_DVDNAV=1 GPUI_RUNTIME_SHADERS=1 NAVP_CONSOLE=1 \
    CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_RUSTFLAGS="-C link-arg=/MANIFEST:EMBED -C link-arg=/MANIFESTUAC:NO -C link-arg=/MANIFESTINPUT:$manifest" \
    cargo xwin build --release --locked --target x86_64-pc-windows-msvc "$@"

out=target/x86_64-pc-windows-msvc/release
cp "$ffmpeg"/bin/*.dll "$out/"
echo ">> $out/navp.exe (with the FFmpeg DLLs beside it)"
