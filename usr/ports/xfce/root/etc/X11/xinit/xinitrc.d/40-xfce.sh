# Read by xinitrc before 50-xfwm4.sh: with the panel in the image the session
# is XFCE's, on a session bus of its own.  An ~/.xinitrc comes before all this.
if [ -x /usr/bin/xfce4-panel ] && [ -x /usr/bin/dbus-run-session ]; then
	[ -s /var/lib/dbus/machine-id ] || dbus-uuidgen --ensure
	dbus-run-session -- /usr/bin/xfce-session
	# as in 50-xfwm4.sh: the accessibility bus outlives the session
	pkill -g $$ -x dbus-daemon
	exit 0
fi
