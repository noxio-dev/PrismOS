/* SPDX-License-Identifier: GPL-3.0-or-later
 * Copyright (c) 2026 noxio-dev
 *
 * The kernel module tools, one program under several names (docs/MODULES.md):
 *
 *   insmod FILE            load a module file
 *   rmmod NAME...          unload modules
 *   lsmod                  what is loaded
 *   modprobe NAME...       load by name from /lib/modules/<release>; -r unloads
 *                          (or the kernel option modules=/DIRECTORY)
 *   modinfo NAME|FILE...   what a module says about itself
 *   kmod auto [-n]         load the module of every PCI device present, then
 *                          those of /etc/modules; -n only prints them
 *
 * `kmod auto` runs at boot (kmod-load.service).  /etc/modprobe.conf may hold
 * `blacklist NAME` lines, for modules it must not load.
 */
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/utsname.h>
#include <unistd.h>

#include "prism_raw.h"

#define FILE_MAX (4 * 1024 * 1024)

static const char *self = "kmod";

struct module {
	char *bytes;
	size_t len;
	const char *info; /* the .modinfo section */
	size_t info_len;
};

static const char *why(long rc)
{
	switch (-rc) {
	case 1: return "only root may do this";
	case 2: return "no such module, or a symbol the kernel does not have (see dmesg)";
	case 8: return "not a module for this kernel (see dmesg)";
	case 12: return "out of memory";
	case 16: return "busy, or it cannot be unloaded";
	case 17: return "already loaded";
	case 38: return "this kernel has no module loader";
	default: return "it refused to start (see dmesg)";
	}
}

static uint64_t le(const char *p, int n)
{
	uint64_t v = 0;

	while (n-- > 0)
		v = v << 8 | (unsigned char)p[n];
	return v;
}

/* Find .modinfo.  The kernel checks the file again, for itself. */
static int parse(struct module *m)
{
	const char *b = m->bytes;
	uint64_t off, num, str;

	if (m->len < 64 || memcmp(b, "\177ELF\2\1", 6))
		return -1;
	off = le(b + 40, 8);
	num = le(b + 60, 2);
	str = le(b + 62, 2);
	if (off > m->len || num * 64 > m->len - off || str >= num)
		return -1;
	str = le(b + off + str * 64 + 24, 8);
	for (uint64_t i = 0; i < num; i++) {
		const char *h = b + off + i * 64;
		uint64_t name = str + le(h, 4), at = le(h + 24, 8), size = le(h + 32, 8);

		if (name < str || name > m->len || m->len - name < 9 || memcmp(b + name, ".modinfo", 9))
			continue;
		if (size == 0 || at > m->len || size > m->len - at || b[at + size - 1])
			return -1;
		m->info = b + at;
		m->info_len = size;
		return 0;
	}
	return -1;
}

static int load_file(const char *path, struct module *m)
{
	struct stat st;
	size_t got = 0;
	int fd = open(path, O_RDONLY | O_CLOEXEC);

	memset(m, 0, sizeof(*m));
	if (fd < 0 || fstat(fd, &st) < 0) {
		fprintf(stderr, "%s: %s: %s\n", self, path, strerror(errno));
		if (fd >= 0)
			close(fd);
		return -1;
	}
	if (st.st_size > 0 && st.st_size <= FILE_MAX && (m->bytes = malloc((size_t)st.st_size)) != NULL)
		while (got < (size_t)st.st_size) {
			ssize_t n = read(fd, m->bytes + got, (size_t)st.st_size - got);
			if (n <= 0)
				break;
			got += (size_t)n;
		}
	close(fd);
	m->len = got;
	if (got == 0 || got != (size_t)st.st_size || parse(m)) {
		fprintf(stderr, "%s: %s: not a kernel module\n", self, path);
		free(m->bytes);
		return -1;
	}
	return 0;
}

/* The next `key=` value after `prev` (NULL to start). */
static const char *info(const struct module *m, const char *key, const char *prev)
{
	size_t k = strlen(key);
	const char *end = m->info + m->info_len;

	for (const char *p = prev ? prev + strlen(prev) + 1 : m->info; p < end; p += strlen(p) + 1)
		if (!strncmp(p, key, k) && p[k] == '=')
			return p + k + 1;
	return NULL;
}

static int insert(const char *path, int quiet_if_loaded)
{
	struct module m;
	long rc;

	if (load_file(path, &m))
		return 1;
	rc = prism_raw3(PRISM_SYS_INIT_MODULE, (long)m.bytes, (long)m.len, 0);
	free(m.bytes);
	if (rc == 0 || (quiet_if_loaded && rc == -17))
		return 0;
	fprintf(stderr, "%s: %s: %s\n", self, path, why(rc));
	return 1;
}

static int delete(const char *name)
{
	long rc = prism_raw3(PRISM_SYS_DELETE_MODULE, (long)name, 0, 0);

	if (rc == 0)
		return 0;
	fprintf(stderr, "%s: %s: %s\n", self, name, why(rc));
	return 1;
}

static const char *directory(void)
{
	static char dir[128];
	struct utsname u;

	if (!dir[0]) {
		/* the loader names another directory for the previous kernel */
		char line[1024] = "";
		FILE *f = fopen("/proc/cmdline", "r");

		if (f) {
			if (!fgets(line, sizeof(line), f))
				line[0] = 0;
			fclose(f);
		}
		for (char *w = strtok(line, " \n"); w; w = strtok(NULL, " \n"))
			if (!strncmp(w, "modules=/", 9)) {
				snprintf(dir, sizeof(dir), "%s", w + 8);
				return dir;
			}
		if (uname(&u))
			return "/lib/modules";
		snprintf(dir, sizeof(dir), "/lib/modules/%s", u.release);
	}
	return dir;
}

static void path_of(char *out, size_t size, const char *name)
{
	snprintf(out, size, "%s/%s.kmod", directory(), name);
}

static int list(void)
{
	char line[256];
	FILE *f = fopen("/proc/modules", "r");

	if (!f) {
		fprintf(stderr, "%s: /proc/modules: %s\n", self, strerror(errno));
		return 1;
	}
	printf("%-20s %8s  %s\n", "Module", "Size", "Devices");
	while (fgets(line, sizeof(line), f)) {
		char *name = strtok(line, " "), *size = strtok(NULL, " "), *used = strtok(NULL, " ");
		if (used)
			printf("%-20s %8s  %s\n", name, size, used);
	}
	fclose(f);
	return 0;
}

static int show(const char *arg)
{
	char path[256];
	struct module m;

	if (strchr(arg, '/') || strstr(arg, ".kmod"))
		snprintf(path, sizeof(path), "%s", arg);
	else
		path_of(path, sizeof(path), arg);
	if (load_file(path, &m))
		return 1;
	printf("%-13s %s\n", "filename:", path);
	for (const char *p = m.info; p < m.info + m.info_len; p += strlen(p) + 1) {
		const char *eq = strchr(p, '=');
		if (eq) {
			char key[32];
			snprintf(key, sizeof(key), "%.*s:", (int)(eq - p), p);
			printf("%-13s %s\n", key, eq + 1);
		}
	}
	free(m.bytes);
	return 0;
}

/* Is there a `blacklist NAME` line for it in /etc/modprobe.conf? */
static int blacklisted(const char *name)
{
	char line[256];
	int yes = 0;
	FILE *f = fopen("/etc/modprobe.conf", "r");

	while (f && !yes && fgets(line, sizeof(line), f)) {
		char *word = strtok(line, " \t\n"), *what = strtok(NULL, " \t\n");
		yes = word && what && !strcmp(word, "blacklist") && !strcmp(what, name);
	}
	if (f)
		fclose(f);
	return yes;
}

/* Is a device of this module's table in /proc/pci ("bb:dd.f cccc vvvv:dddd")? */
static int wanted(const struct module *m, const char *pci)
{
	for (const char *id = info(m, "pci", NULL); id; id = info(m, "pci", id)) {
		char want[32];
		snprintf(want, sizeof(want), " %s", id);
		if (strstr(pci, want))
			return 1;
	}
	return 0;
}

static int automatic(int dry)
{
	static char pci[8192];
	char path[512], line[256];
	int rc = 0, fd = open("/proc/pci", O_RDONLY | O_CLOEXEC);
	size_t len = 0;
	struct dirent *e;
	DIR *d;
	FILE *f;

	if (fd >= 0) {
		ssize_t n;
		while (len < sizeof(pci) - 1 && (n = read(fd, pci + len, sizeof(pci) - 1 - len)) > 0)
			len += (size_t)n;
		close(fd);
	}
	d = opendir(directory());
	while (d && (e = readdir(d)) != NULL) {
		size_t n = strlen(e->d_name);
		struct module m;
		const char *name;
		int take;

		if (n < 6 || strcmp(e->d_name + n - 5, ".kmod"))
			continue;
		snprintf(path, sizeof(path), "%s/%s", directory(), e->d_name);
		if (load_file(path, &m)) {
			rc = 1;
			continue;
		}
		name = info(&m, "name", NULL);
		take = name && wanted(&m, pci) && !blacklisted(name);
		free(m.bytes);
		if (take && dry)
			puts(path);
		else if (take)
			rc |= insert(path, 1);
	}
	if (d)
		closedir(d);
	f = fopen("/etc/modules", "r");
	while (f && fgets(line, sizeof(line), f)) {
		char *name = strtok(line, " \t\n");
		if (!name || *name == '#')
			continue;
		path_of(path, sizeof(path), name);
		if (dry)
			puts(path);
		else
			rc |= insert(path, 1);
	}
	if (f)
		fclose(f);
	return rc;
}

static int usage(void)
{
	fputs("usage: insmod FILE\n"
	      "       rmmod NAME...\n"
	      "       lsmod\n"
	      "       modprobe [-r] NAME...\n"
	      "       modinfo NAME|FILE...\n"
	      "       kmod auto [-n]\n",
	      stderr);
	return 2;
}

int main(int argc, char **argv)
{
	const char *base = argc > 0 ? strrchr(argv[0], '/') : NULL;
	int rc = 0, i = 1;

	self = base ? base + 1 : argc > 0 ? argv[0] : self;
	if (!strcmp(self, "kmod")) {
		if (argc < 2)
			return usage();
		self = argv[i++];
	}
	if (!strcmp(self, "auto"))
		return automatic(i < argc && !strcmp(argv[i], "-n"));
	if (!strcmp(self, "lsmod") || !strcmp(self, "list"))
		return list();
	if (!strcmp(self, "insmod") && i + 1 == argc)
		return insert(argv[i], 0);
	if (!strcmp(self, "modprobe") && i + 1 < argc && !strcmp(argv[i], "-r")) {
		self = "rmmod";
		i++;
	}
	if (i >= argc || argv[i][0] == '-')
		return usage();
	for (; i < argc; i++) {
		char path[256];

		if (!strcmp(self, "rmmod")) {
			rc |= delete(argv[i]);
		} else if (!strcmp(self, "modinfo")) {
			rc |= show(argv[i]);
		} else if (!strcmp(self, "modprobe")) {
			path_of(path, sizeof(path), argv[i]);
			rc |= insert(path, 1);
		} else {
			return usage();
		}
	}
	return rc;
}
