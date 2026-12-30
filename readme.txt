milk
====

A small Wayland screenshot tool aimed at Sway 1.12+.
It uses ext-image-copy-capture-v1 and does not support wlr-screencopy-v1.

Included features:

- Capture all outputs, a single output, a region, or a foreign toplevel
- Read region geometry from standard input (compatible with slurp)
- Freeze-frame interactive selection with window hover highlight, click to
  capture a window, and drag to select a region
- Optional cursor inclusion and delayed capture
- Output formats: PNG, JXL, JPEG, UltraHDR Gain Map JPEG, and PPM
- Optional 10/16-bit HDR preservation with BT.2390, clip, or AgX tone mapping
- Adjustable PNG compression level, JPEG quality, and JXL speed/quality
- Background clipboard copy via ext-data-control-v1
- Standard output and timestamped default filenames
- Basic capture, transform, and encode timing output
- Square-pixel PNG pHYs and sRGB/cICP color metadata

See `milk --help` or the `milk(1)` manual page for usage details.
