# xkbtools

The X keyboard tools: **setxkbmap** 1.3.5 (choose a layout) and **xmodmap**
1.0.12 (remap single keys), static PIEs in `/usr/bin`.  `make xkbtools` builds
them; they are part of the image with `WITH_XORG=1`.

    setxkbmap fr                                          # AZERTY, at once
    setxkbmap -layout us,fr -option grp:alt_shift_toggle  # Alt+Shift switches
    setxkbmap -query                                      # what is loaded
    xmodmap -e 'keycode 24 = x X'                         # one key

The layouts are the files of `/usr/share/X11/xkb/symbols`.  A change lasts as
long as the X session.  To have it in every session, put it in an executable
`/etc/X11/xinit/xinitrc.d/10-keyboard.sh`:

    #!/bin/sh
    setxkbmap fr

`xmodmap` settings can go in `~/.Xmodmap`, which xinitrc loads.  The text
consoles are separate: `/etc/keymap`.

- `setxkbmap-no-xrandr.patch`: drops the Xwayland warning, the only use of
  libXrandr (not ported).
- Dead keys compose (`^` then `e` gives `ê`): mlibc's C locale is UTF-8, and
  the image declares it to libX11 as an alias of `en_US.UTF-8`
  (`locale.alias`, see mk/image.mk).
