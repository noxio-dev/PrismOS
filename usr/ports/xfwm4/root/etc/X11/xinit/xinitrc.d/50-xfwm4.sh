# Read by xinitrc before it starts twm: with xfwm4 in the image the session is
# xfwm4's, on a session bus of its own (xfwm4 reads its settings through D-Bus).
# An ~/.xinitrc of the user's comes before all this.
if [ -x /usr/bin/xfwm4 ] && [ -x /usr/bin/dbus-run-session ]; then
	[ -s /var/lib/dbus/machine-id ] || dbus-uuidgen --ensure
	dbus-run-session -- /usr/bin/xfwm4-session
	# The accessibility bus outlives the session (its launcher counts on
	# Linux's PR_SET_PDEATHSIG): stop it, it is in our process group.
	pkill -g $$ -x dbus-daemon
	exit 0
fi
