#!/usr/bin/env bash
# Regenerates the raster app icons from the NAVP icon (SVG).
# Needs: rsvg-convert (or Inkscape), python3 with Pillow.
set -euo pipefail
cd "$(dirname "$0")/.."
SVG=packaging/linux/io.github.mbaksa.NotAnotherVideoPlayer.svg
OUT=packaging/icons
mkdir -p "$OUT"
render() { # size, output
  if command -v rsvg-convert >/dev/null; then
    rsvg-convert -w "$1" -h "$1" "$SVG" -o "$2"
  else
    inkscape --export-type=png -w "$1" -h "$1" -o "$2" "$SVG" 2>/dev/null
  fi
}
for s in 16 22 24 32 48 64 128 256 512 1024; do
  render $s "$OUT/navp-$s.png"
done
python3 - <<'PY'
from PIL import Image
base = "packaging/icons/navp-{}.png"
imgs = {s: Image.open(base.format(s)).convert("RGBA") for s in (16, 24, 32, 48, 64, 128, 256, 512, 1024)}
imgs[256].save("packaging/windows/navp.ico", sizes=[(s, s) for s in (16, 24, 32, 48, 64, 128, 256)])
imgs[1024].save("packaging/macos/NAVP.icns")
PY
echo "icons written to $OUT, packaging/windows/navp.ico, packaging/macos/NAVP.icns"
