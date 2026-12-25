/*-
 * SPDX-License-Identifier: GPL-3.0-or-later
 * Copyright (c) 2026 noxio-dev
 *
 * evdevtest -- the smoke test of the xinput port (libevdev + mtdev):
 * open one evdev node the way xf86-input-evdev will, through libevdev,
 * grab it, feed every event through mtdev the way the driver does, and
 * report what arrived.  It is the in-guest proof that the kernel's
 * evdev ABI (sys/kern/src/input/mod.rs) speaks libevdev's ioctl
 * dialect: EVIOCGVERSION/NAME/BIT, EVIOCGRAB, read/poll, SYN_DROPPED
 * resync.
 *
 *   evdevtest [/dev/input/eventN] [timeout-seconds]
 *
 * Prints `evdevtest: N/N checks passed` and exits 0 when every check
 * (including at least one event inside the timeout) passed.
 */
#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>
#include <unistd.h>

#include <libevdev/libevdev.h>
#include <mtdev.h>
#include <mtdev-plumbing.h>

static int checks, passed;

static void report(const char *what, int ok)
{
	checks++;
	if (ok)
		passed++;
	printf("%s %s\n", ok ? "ok  " : "FAIL", what);
	fflush(stdout);
}

int main(int argc, char **argv)
{
	const char *path = argc > 1 ? argv[1] : "/dev/input/event1";
	int timeout = argc > 2 ? atoi(argv[2]) : 10;
	struct libevdev *dev = NULL;
	struct mtdev *mt = NULL;
	struct input_event ev;
	int fd, rc, grab = 0;
	long nkey = 0, nrel = 0, nsyn = 0, nmt = 0, nother = 0;
	time_t deadline;

	printf("evdevtest: %s (timeout %ds)\n", path, timeout);
	fflush(stdout);

	fd = open(path, O_RDWR | O_NONBLOCK);
	report("open", fd >= 0);
	if (fd < 0) {
		printf("evdevtest: open: %s\n", strerror(errno));
		goto out;
	}

	rc = libevdev_new_from_fd(fd, &dev);
	report("libevdev_new_from_fd", rc == 0 && dev != NULL);
	if (rc != 0 || !dev) {
		printf("evdevtest: libevdev_new_from_fd: %s\n", strerror(-rc));
		goto out;
	}

	{
		const char *name = libevdev_get_name(dev);
		printf("evdevtest: name=\"%s\" bustype=0x%x vendor=0x%x product=0x%x\n",
		       name ? name : "(null)",
		       libevdev_get_id_bustype(dev),
		       libevdev_get_id_vendor(dev),
		       libevdev_get_id_product(dev));
		printf("evdevtest: SYN=%d KEY=%d REL=%d ABS=%d\n",
		       libevdev_has_event_type(dev, EV_SYN),
		       libevdev_has_event_type(dev, EV_KEY),
		       libevdev_has_event_type(dev, EV_REL),
		       libevdev_has_event_type(dev, EV_ABS));
		fflush(stdout);
		report("device name", name != NULL && name[0] != '\0');
		report("EV_SYN capability", libevdev_has_event_type(dev, EV_SYN));
	}

	mt = mtdev_new_open(libevdev_get_fd(dev));
	report("mtdev_new_open", mt != NULL);
	if (mt)
		printf("evdevtest: mtdev has_mtdata=%d\n",
		       mtdev_has_mt_event(mt, ABS_MT_POSITION_X));
	fflush(stdout);

	rc = libevdev_grab(dev, LIBEVDEV_GRAB);
	grab = rc == 0;
	report("libevdev_grab", grab);

	deadline = time(NULL) + timeout;
	for (;;) {
		struct pollfd pfd = { .fd = libevdev_get_fd(dev),
				      .events = POLLIN };
		int pr = poll(&pfd, 1, 250);

		if (pr < 0 && errno == EINTR)
			break;
		if (pr > 0 && (pfd.revents & POLLIN)) {
			for (;;) {
				rc = libevdev_next_event(dev,
				    LIBEVDEV_READ_FLAG_NORMAL, &ev);
				if (rc == LIBEVDEV_READ_STATUS_SUCCESS) {
					switch (ev.type) {
					case EV_KEY:
						nkey++;
						break;
					case EV_REL:
						nrel++;
						break;
					case EV_SYN:
						nsyn++;
						break;
					default:
						nother++;
						break;
					}
					printf("evdevtest: event type=%u code=%u value=%d\n",
					       ev.type, ev.code, ev.value);
					fflush(stdout);
					if (mt) {
						mtdev_put_event(mt, &ev);
						while (!mtdev_empty(mt)) {
							struct input_event e;
							mtdev_get_event(mt, &e);
							nmt++;
						}
					}
					continue;
				}
				if (rc == LIBEVDEV_READ_STATUS_SYNC) {
					/* SYN_DROPPED: resync the state. */
					printf("evdevtest: SYN_DROPPED, resyncing\n");
					fflush(stdout);
					rc = libevdev_next_event(dev,
					    LIBEVDEV_READ_FLAG_SYNC, &ev);
					while (rc == LIBEVDEV_READ_STATUS_SYNC)
						rc = libevdev_next_event(dev,
						    LIBEVDEV_READ_FLAG_SYNC, &ev);
					continue;
				}
				break; /* -EAGAIN: drained */
			}
		}
		if (time(NULL) >= deadline)
			break;
	}

	printf("evdevtest: events key=%ld rel=%ld syn=%ld other=%ld mtdev=%ld\n",
	       nkey, nrel, nsyn, nother, nmt);
	fflush(stdout);
	report("events received", nkey + nrel + nother > 0);

	if (grab) {
		rc = libevdev_grab(dev, LIBEVDEV_UNGRAB);
		report("libevdev_ungrab", rc == 0);
	}

out:
	if (mt)
		mtdev_close_delete(mt);
	if (dev)
		libevdev_free(dev);
	if (fd >= 0)
		close(fd);
	printf("evdevtest: %d/%d checks passed\n", passed, checks);
	fflush(stdout);
	return passed == checks && checks > 0 ? 0 : 1;
}
