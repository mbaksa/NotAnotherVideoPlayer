# Notices

## Not Another Video Player

Copyright © 2026 NAVP contributors.

NAVP is free software: you can redistribute it and/or modify it under the
terms of the GNU General Public License as published by the Free Software
Foundation, either version 3 of the License, or (at your option) any later
version. It is distributed in the hope that it will be useful, but WITHOUT ANY
WARRANTY; without even the implied warranty of MERCHANTABILITY or FITNESS FOR
A PARTICULAR PURPOSE. See [LICENSE](LICENSE) for details.

## Origin

NAVP began in December 2026 as a fork of **MavPlayer**
(<https://github.com/Drogobo/mavplayer>), version 0.4.0, by Drogobo and the
MavPlayer contributors, licensed under the GNU GPL v3 or later.

Portions copyright © 2026 MavPlayer contributors.

NAVP has been modified extensively since the fork and is developed
independently; it is not affiliated with or endorsed by the MavPlayer project.
Notes in the source code that mark code as coming from MavPlayer, or as
MavPlayer's patches to third-party crates, are kept as they were.

## Third-party components

- **FFmpeg** (<https://ffmpeg.org>): linked as libraries; GPL builds are used.
- **GPUI** (Zed Industries, Apache-2.0) and **blade-graphics**/**blade-util**
  (MIT), **ksni** (Unlicense), **souvlaki** (MIT) and **xattr** (MIT/Apache-2.0)
  are vendored with local patches under `third_party/`. Each patched crate
  keeps its license and lists its changes in `NAVP-PATCH.md`;
  `third_party/patches/` records them as patches against the published
  releases.
- **GPU shaders** in `third_party/shaders/` (MIT and LGPL-3.0-or-later): their
  sources are listed in `third_party/shaders/README.md` and their license texts
  in `third_party/shaders/LICENSES.txt`, installed as `SHADER-LICENSES.txt`.
- **Papirus icon theme** (GPL-3.0), compiled in from the
  `third_party/papirus-icon-theme` submodule as the fallback icon set.
- **Open Sans** (© 2020 The Open Sans Project Authors, SIL Open Font
  License 1.1, `assets/fonts/OFL.txt`), the bundled subtitle font.
- Rust crates from crates.io, under their own licenses as recorded in
  `Cargo.lock` and each crate's metadata.
