# Boot picker assets

Sources of what `tools/mkgfxassets.py` packs into `boot/loader/gfx_font.h`,
`gfx_cursor.h` and `gfx_icons.h`.

**Changing an image**: replace `disk.png` or `terminal.png` (square, transparent
background, they are scaled to 128x128) and run `make`.  The Makefile notices the
newer image, runs `tools/mkgfxassets.py` (python3 + Pillow) and rebuilds the
loader.  Nothing else to do; `tools/mkgfxassets.py --only icons` does the same by
hand.

The Inter font is not in the repository: the script downloads it once (pinned
version, SHA-256 checked) into `.gfx-cache/`.  Offline, or without Pillow, the
checked-in headers are kept and the build goes on.

| File | What | Origin / licence |
|------|------|------------------|
| `fonts/Inter-LICENSE.txt` | licence of the font drawn by the picker | Inter 4.x, (c) The Inter Project Authors, SIL OFL 1.1 -- https://github.com/rsms/inter (the `.otf` itself is not kept here) |
| `cursors/left_ptr` | the pointer: Breeze cursor theme (the dark one), Xcursor file | KDE Breeze, https://github.com/KDE/breeze, `cursors/Breeze`; GPL, see `cursors/COPYING` |
| `disk.png` | boot disk icon | PrismOS |
| `terminal.png` | loader prompt icon (128 px) | supplied by the project (`Shell.icns`) |
