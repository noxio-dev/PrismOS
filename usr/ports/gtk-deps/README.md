# GTK3's dependencies

`make gtk-deps` cross-builds, on top of GLib (`make glib`) and the X
libraries, and installs into `build/xorg-native/sysroot`:

| package | version | what |
|---|---|---|
| expat, libxml2 | 2.7.3, 2.13.5 | XML |
| dbus | 1.16.2 | `libdbus-1`, `dbus-daemon` and its tools |
| fontconfig | 2.16.0 | finds the fonts |
| fribidi, harfbuzz | 1.0.16, 11.2.1 | right-to-left text, shaping |
| cairo | 1.18.2 | drawing: X, images, PNG, PDF, PS, SVG |
| pango | 1.56.1 | text layout |

Once built, `make` puts the libraries, the D-Bus programs, their configuration
and `/etc/fonts` in the image (`mk/image.mk`).  The only font is `yudit.ttf`,
the one feh comes with; it lacks letters such as `à` and `ê`, which show as
boxes.  `make gtk3` brings DejaVu instead.

## Test

The last stage builds `build/gtk-deps-out/gtkdeps-test`, which is not in the
image: copy it there and run, in PrismOS,

    DISPLAY=:0 dbus-run-session gtkdeps-test

It draws text in an image, a PNG, a PDF and an X pixmap, and makes a call
through the session bus.  Without a display or a bus these parts are skipped.

## Limits

- `dbus-daemon` warns that it cannot raise its file limit: the kernel allows 64
  open files per process, so about 50 programs on one bus.
- The session bus puts its socket in `/tmp`; no bus is started with X yet.
