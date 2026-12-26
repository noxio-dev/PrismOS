# xfce

`make xfce` cross-builds XFCE's desktop on top of `make xfwm4`:

| package | version | what |
|---|---|---|
| garcon | 4.20.0 | the applications menu |
| exo | 4.20.0 | XFCE's older widgets, `exo-open` |
| libdisplay-info | 0.2.0 | reads what a monitor says of itself |
| libxfce4windowing | 4.20.7 | windows and workspaces, X11 only |
| xfce4-panel | 4.20.9 | the bar: menu, launchers, window list, workspaces, tray, clock |
| xfce4-settings | 4.20.5 | `xfsettingsd` and the settings windows |
| xfdesktop | 4.20.3 | only its default wallpaper, `xfce-x` |
| hicolor-icon-theme, elementary-xfce | 0.18, 0.23 | the icons |

Every archive is checked against a sha256.  Once built, `make` puts it all in
the image (`mk/image.mk`) and X starts with it.

## The session

`root/` holds the files written for the image:

- `/etc/X11/xinit/xinitrc.d/40-xfce.sh`, read before the one of xfwm4: starts
  the session on a D-Bus session bus;
- `/usr/bin/xfce-session`: the wallpaper, `xfsettingsd`, xfwm4 (twm if it
  fails), the panel and a terminal.  "Log Out" in the menu ends it.  What the
  programs say goes to `~/.xsession-errors`;
- the layout of the panel, the menu entries of xterm, htop, btop, nano, xcalc
  and glxgears, and the names of the themes that GTK has inside.

An `~/.xinitrc` replaces all this.

## How it is built

- `icons.py` draws the icon theme as PNG on the host: PrismOS has no SVG
  loader (librsvg).
- `-lm` is dropped: the functions are in our libc, and a plugin would find the
  host's `libm.so.6`.  `verify` refuses a binary tied to a library of the host.

## Limits

- No desktop icons (`xfdesktop`), session manager (`xfce4-session`), file
  manager (Thunar) or XFCE terminal yet.
- No inotify: the menu and the launchers do not notice a new `.desktop` file
  until the panel restarts (`xfce4-panel -r`).
- No keyboard layout page (libxklavier): use `setxkbmap`.  No notifications.
