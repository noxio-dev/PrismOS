# xfwm4

`make xfwm4` cross-builds XFCE's window manager on top of `make gtk3`:

| package | version | what |
|---|---|---|
| libxfce4util | 4.20.1 | XFCE's base library |
| xfconf | 4.20.0 | the settings: `xfconfd` (over D-Bus), `xfconf-query` |
| libxfce4ui | 4.20.3 | XFCE's widgets and keyboard shortcuts |
| libwnck | 43.3 | lists windows and workspaces |
| xfwm4 | 4.20.0 | the window manager, its compositor (XRender) and its settings windows |

Every archive is checked against a sha256.  Once built, `make` puts it all in
the image (`mk/image.mk`) and X starts with it.

## The session

`root/` holds two files for the image:

- `/etc/X11/xinit/xinitrc.d/50-xfwm4.sh`, read by `xinitrc`: creates the
  machine id once and starts the session on a D-Bus session bus;
- `/usr/bin/xfwm4-session`: xfwm4, a clock and three terminals.  Leaving the
  `login` terminal ends it.  If xfwm4 fails, twm takes over.

An image without `make xfwm4` starts twm, as before.

## Try it

    xfwm4-settings
    xfconf-query -c xfwm4 -p /general/theme -s Daloa

Alt+F4 closes a window, Alt+F10 maximizes it, Alt+Tab changes window.

## How it is built

- `shared-cc` links with the shared libraries of the port sysroot, where
  `prism-dyncc` prefers the static ones: one GLib per program.
- `defaults.py` ships in `/etc/xdg` the settings xfwm4 would write one by one
  on its first start, which took 4 seconds.
- `xfwm4-4.20.0.patch`: xfwm4 died of a client whose icon does not exist (xcalc).
  It also never painted the whole screen when it started, which left the background black.

## Limits

- No OpenGL in the compositor (Mesa is software here), no startup notification.
- No icon theme before `make xfce`: windows without an icon of their own have none.
