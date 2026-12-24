#!/bin/sh

prefix="/usr"
exec_prefix="${prefix}"
xrdb="xrdb"
xinitdir="/etc/X11/xinit"
xclock="xclock"
xeyes="xeyes"
glxgears="glxgears"
xdpyinfo="xdpyinfo"
xauth="xauth"
xterm="/usr/bin/xterm"
twm="/usr/bin/twm"
xmodmap="xmodmap"

userresources="$HOME/.Xresources"
usermodmap="$HOME/.Xmodmap"
sysresources="$xinitdir/.Xresources"
sysmodmap="$xinitdir/.Xmodmap"

# merge in defaults and keymaps

if [ -f "$sysresources" ]; then
    if [ -x /usr/bin/cpp ] ; then
        "$xrdb" -merge "$sysresources"
    else
        "$xrdb" -nocpp -merge "$sysresources"
    fi
fi

if [ -f "$sysmodmap" ]; then
    "$xmodmap" "$sysmodmap"
fi

if [ -f "$userresources" ]; then
    if [ -x /usr/bin/cpp ] ; then
        "$xrdb" -merge "$userresources"
    else
        "$xrdb" -nocpp -merge "$userresources"
    fi
fi

if [ -f "$usermodmap" ]; then
    "$xmodmap" "$usermodmap"
fi

# start some nice programs

if [ -d "$xinitdir"/xinitrc.d ] ; then
        for f in "$xinitdir/xinitrc.d"/?*.sh ; do
                [ -x "$f" ] && . "$f"
        done
        unset f
fi

if command -v "$xauth" >/dev/null 2>&1; then
    "$xauth" list >>/tmp/xinit-apps.log 2>&1 || true
fi

if command -v "$xdpyinfo" >/dev/null 2>&1; then
    "$xdpyinfo" >>/tmp/xinit-apps.log 2>&1 || true
fi

"$twm" &
"$xclock" -geometry 180x180-1+1 &
if command -v "$xeyes" >/dev/null 2>&1; then
    "$xeyes" -geometry 220x120-200+1 &
fi
if command -v "$glxgears" >/dev/null 2>&1; then
    "$glxgears" -geometry 320x240+494+51 &
fi
"$xterm" -geometry 80x20+494-0 &
exec "$xterm" -geometry 80x66+0+0 -name login