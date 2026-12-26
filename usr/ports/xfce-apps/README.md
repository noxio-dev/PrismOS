# xfce-apps

`make xfce-apps` cross-builds the programs of the desktop on top of `make xfce`:

| program | version | what |
|---|---|---|
| xfce4-terminal | 1.1.5 | the terminal: tabs, 256 colours and more, search (on VTE 0.76.6) |
| Thunar | 4.20.11 | the file manager |
| xfdesktop | 4.20.3 | the wallpaper and the icons on it |
| Geany | 2.1 | the code editor: symbols, build commands, a terminal |
| Mousepad | 0.6.5 | the text editor (on GtkSourceView 4.8.4) |
| xfce4-taskmanager | 1.5.8 | processes, CPU and memory |
| Ristretto | 0.13.4 | the picture viewer |
| Tumbler | 4.20.2 | makes the thumbnails of the last two and of Thunar |
| shared-mime-info | 2.4 | which file is of which type |

They need lz4, libyaml and libexif, built here too.  Every archive is checked
against a sha256.  Once built, `make` puts it all in the image and the XFCE
session starts with it.

`root/` holds the files written for the image: the panel with the new
launchers, the program that opens each type of file (`/etc/xdg/mimeapps.list`),
the preferred terminal and file manager (`helpers.rc`), a login shell in the
terminal, and colours and line numbers in Mousepad.

## How it is built

- `cc` (also called `c++`) is the cross GCC itself plus the paths and the
  segment layout it does not know: programs and libraries, C and C++, link
  with the shared libraries.  It drops `-L/usr/lib`, which libtool adds when it
  installs a plugin: that is the host's.
- `vte-0.76.6.patch`: VTE asks `getrlimit` how many descriptors to close before
  `exec`, and does not warn in each terminal that there is no GnuTLS.
- VTE reads its pseudoterminal in packet mode: `TIOCPKT` in the kernel.

## Limits

- No GVfs: a deleted file goes to `~/.local/share/Trash`, but `trash:///` does
  not open, and there is no network place.
- No GnuTLS: VTE writes long scrollbacks to `/tmp` unencrypted.
- No SVG picture (librsvg is in Rust), no PDF reader, no spell checker.
