# GTK3

`make gtk3` cross-builds, on top of GLib (`make glib`) and `make gtk-deps`:

| package | version | what |
|---|---|---|
| libXrandr, libXcomposite, libXdamage, libXinerama, libXres | | the X libraries GTK3 and xfwm4 still missed |
| libepoxy | 1.5.10 | OpenGL entry points (GLX) |
| gdk-pixbuf | 2.42.12 | images: PNG, JPEG, GIF, built in; no SVG |
| at-spi2-core | 2.54.1 | ATK, the accessibility bus |
| GTK | 3.24.43 | X11 only; prints to a file |
| DejaVu fonts | 2.37 | Sans, Sans Mono, Serif |

Every archive is checked against a sha256.  Once built, `make` puts it all in
the image (`mk/image.mk`), with `gtk3-demo` and `gtk3-widget-factory`.

## Try it

In an xterm of the desktop:

    dbus-run-session gtk3-widget-factory

With xfwm4 (`make xfwm4`) the session has its bus already: just
`gtk3-widget-factory`.  twm shows the outline of a new window: click where it
should go.

## Test

The last stage builds `build/gtk3-out/gtktest`, which is not in the image: copy
it there and run `DISPLAY=:0 gtktest`.  It opens a window, clicks a button,
types in an entry and looks at the pixels.

## Limits

- No icon theme but the few icons inside GTK, and no SVG loader (librsvg is in
  Rust): the bullet of a menu is missing.
- Directories are not watched (no inotify), and mlibc does not know the first
  day of the week: GTK says so on stderr.
