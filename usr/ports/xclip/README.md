# xclip

The X clipboard from the shell: **xclip** 0.13, a static PIE in `/usr/bin`.
`make xclip` builds it; it is part of the image with `WITH_XORG=1`.

    ls | xclip -selection clipboard       # copy
    xclip -o -selection clipboard         # paste

Without `-selection clipboard` it uses the mouse selection (middle click).
In `xterm`, Ctrl+Shift+C and Ctrl+Shift+V copy and paste the same clipboard.
A copied text lives as long as the program that owns it: xclip stays in the
background for that.
