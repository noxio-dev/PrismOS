/* SPDX-License-Identifier: GPL-3.0-or-later
 * Copyright (c) 2026 noxio-dev
 *
 * infofetch -- PrismOS system information, in fastfetch's layout: the logo
 * on the left, "key: value" lines on the right, the colour blocks below.
 *
 * Only what this system really has is shown: uname, /proc/{uptime,meminfo,
 * cpuinfo,pci,mounts}, statvfs("/"), the parent process's name and the
 * environment.  No swap, network, display or CPU clock: the kernel has none
 * of them to report, so there is no line for them.
 */

#include <stdarg.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>
#include <sys/statvfs.h>
#include <sys/utsname.h>

#define RESET  "\033[0m"
#define BOLD   "\033[1m"

/* Frame.svg colours, in 24-bit ANSI: cyan for software, orange for
 * hardware. */
#define SWCOLOR    "\033[1m\033[38;2;0;229;255m"     /* cyan   #00E5FF */
#define HWCOLOR    "\033[1m\033[38;2;255;157;0m"     /* orange #FF9D00 */
#define FLAT_L_R 0x12
#define FLAT_L_G 0x18
#define FLAT_L_B 0x28

#define PCI_IDS_PATH "/usr/share/hwdata/pci.ids"

#define MAX_LINES 40
#define LINE_SIZE 320
#define GPU_SIZE  128
#define MAX_GPUS  4

static const char *logo[] = {
    "                        @=",
    "                       @@==",
    "                      @@@===",
    "                     @@@@+===",
    "                    @@@@@+====",
    "                   @@@@@@*===++",
    "                  @@@@@@@*++++++",
    "                 @@@@@@@@#+++++++",
    "                @@@@@@@@@#++++++++",
    "               @@@@@@@@@@%+++++++++",
    "              @@@@@@@@@@@  +++++++++",
    "             @@@@@@@@@@@    +++++++++",
    "            @@@@@@@@@@@      ++++*****",
    "           @@@@@@@@@#+++++++++++*******",
    "          @@@@@@@%*++++++++++++++*******",
    "        @@@@@@%*+=++++++++++++++++********",
    "       @@@@@#+=====+++++++++++++++*********",
    "      @@@%*========++++++++++++++++*********",
    "     @@#===========++++++++++++++++********#*",
    "     *==============++++++++++++++++*********"
};

#define LOGO_ROWS ((int)(sizeof(logo) / sizeof(logo[0])))

/* Upper facet: cyan #00E5FF -> blue #1845FF gradient across rows 0..11;
 * base: orange #FF9D00 -> magenta #FF0091 across rows 12..19.
 * `out` must be at least 32 bytes. */
static const char *logo_color(int row)
{
    static char bufs[4][32];
    static int slot;
    unsigned r, g, b;

    if (row <= 11) {
        const unsigned t = (unsigned)row * 255 / 11;
        r = 0   + t * (0x18 - 0x00) / 255;
        g = 0xE5 + (int)t * ((int)0x45 - (int)0xE5) / 255;
        b = 0xFF;
    } else {
        unsigned t = (unsigned)(row - 12) * 255 / (LOGO_ROWS - 1 - 12);
        if (t > 255)
            t = 255;
        r = 0xFF;
        g = 0x9D + (int)t * (0 - (int)0x9D) / 255;
        b = t * 0x91 / 255;
    }

    char *out = bufs[slot = (slot + 1) & 3];
    snprintf(out, sizeof(bufs[0]), "\033[1m\033[38;2;%u;%u;%um", r, g, b);
    return out;
}

/* Leading spaces shared by every logo line: stripped so the artwork
 * touches the left edge of the terminal. */
static int logo_indent(void)
{
    int min = 1 << 30;

    for (int i = 0; i < LOGO_ROWS; i++) {
        int n = 0;
        while (logo[i][n] == ' ')
            n++;
        if (n < min)
            min = n;
    }
    return min;
}

/* Logo width once the shared indent is stripped. */
static int logo_art_width(void)
{
    int max = 0;

    for (int i = 0; i < LOGO_ROWS; i++) {
        int n = strlen(logo[i]) - logo_indent();
        if (n > max)
            max = n;
    }
    return max;
}

static char lines[MAX_LINES][LINE_SIZE];
static int nlines;

/* One "Key: value" row; `keycolor` picks the section colour (SWCOLOR or
 * HWCOLOR). */
static void add_color(const char *keycolor, const char *key,
                      const char *fmt, va_list ap)
{
    if (nlines >= MAX_LINES)
        return;

    char value[LINE_SIZE - 64];

    vsnprintf(value, sizeof(value), fmt, ap);
    snprintf(lines[nlines++], LINE_SIZE, "%s%s" RESET ": %s", keycolor, key, value);
}

/* Software rows: cyan. */
static void add(const char *key, const char *fmt, ...)
    __attribute__((format(printf, 2, 3)));

static void add(const char *key, const char *fmt, ...)
{
    va_list ap;
    va_start(ap, fmt);
    add_color(SWCOLOR, key, fmt, ap);
    va_end(ap);
}

/* Hardware rows: orange. */
static void add_hw(const char *key, const char *fmt, ...)
    __attribute__((format(printf, 2, 3)));

static void add_hw(const char *key, const char *fmt, ...)
{
    va_list ap;
    va_start(ap, fmt);
    add_color(HWCOLOR, key, fmt, ap);
    va_end(ap);
}

static void add_raw(const char *text)
{
    if (nlines < MAX_LINES)
        snprintf(lines[nlines++], LINE_SIZE, "%s", text);
}

/* ---------------------------------------------------------
 * Helpers
 * --------------------------------------------------------- */

/* kibibytes -> "17.57 GiB" / "243.00 MiB" (fastfetch's two decimals). */
static void fmt_size(char *out, size_t size, double kib)
{
    if (kib >= 1024.0 * 1024.0)
        snprintf(out, size, "%.2f GiB", kib / (1024.0 * 1024.0));
    else if (kib >= 1024.0)
        snprintf(out, size, "%.2f MiB", kib / 1024.0);
    else
        snprintf(out, size, "%.2f KiB", kib);
}

static void plural(char *out, size_t size, unsigned long n, const char *unit)
{
    snprintf(out, size, "%lu %s%s", n, unit, n == 1 ? "" : "s");
}

static void format_uptime(char *buffer, size_t size)
{
    FILE *fp = fopen("/proc/uptime", "r");
    double value = 0.0;

    if (fp) {
        if (fscanf(fp, "%lf", &value) != 1)
            value = 0.0;
        fclose(fp);
    }

    unsigned long sec = (unsigned long)value;
    unsigned long days = sec / 86400;
    unsigned long hours = (sec % 86400) / 3600;
    unsigned long mins = (sec % 3600) / 60;
    char part[48];

    buffer[0] = '\0';

    if (days) {
        plural(part, sizeof(part), days, "day");
        snprintf(buffer, size, "%s", part);
    }
    if (hours) {
        plural(part, sizeof(part), hours, "hour");
        size_t n = strlen(buffer);
        snprintf(buffer + n, size - n, "%s%s", n ? ", " : "", part);
    }
    if (mins || (!days && !hours && sec >= 60)) {
        plural(part, sizeof(part), mins, "min");
        size_t n = strlen(buffer);
        snprintf(buffer + n, size - n, "%s%s", n ? ", " : "", part);
    }
    if (!buffer[0]) {
        plural(part, sizeof(part), sec, "sec");
        snprintf(buffer, size, "%s", part);
    }
}

static int read_memory(unsigned long *total, unsigned long *avail)
{
    FILE *fp = fopen("/proc/meminfo", "r");
    char line[128];

    *total = 0;
    *avail = 0;

    if (!fp)
        return 0;

    while (fgets(line, sizeof(line), fp)) {
        if (sscanf(line, "MemTotal: %lu kB", total) == 1)
            continue;
        sscanf(line, "MemAvailable: %lu kB", avail);
    }

    fclose(fp);

    if (*avail > *total)
        *avail = *total;

    return *total != 0;
}

static int read_cpu(char *buffer, size_t size)
{
    FILE *fp = fopen("/proc/cpuinfo", "r");
    char line[256];
    int found = 0;

    if (!fp)
        return 0;

    while (fgets(line, sizeof(line), fp)) {
        if (strncmp(line, "model name", 10) != 0 &&
            strncmp(line, "Hardware", 8) != 0)
            continue;

        char *colon = strchr(line, ':');

        if (!colon)
            continue;

        colon++;
        while (*colon == ' ' || *colon == '\t')
            colon++;

        colon[strcspn(colon, "\r\n")] = '\0';
        snprintf(buffer, size, "%s", colon);
        found = 1;
        break;
    }

    fclose(fp);
    return found;
}

/* The shell is the parent process: /proc/<ppid>/cmdline, argv[0]'s basename. */
static int read_shell(char *buffer, size_t size)
{
    char path[48];
    char arg0[128] = "";

    snprintf(path, sizeof(path), "/proc/%d/cmdline", (int)getppid());

    FILE *fp = fopen(path, "r");

    if (fp) {
        size_t n = fread(arg0, 1, sizeof(arg0) - 1, fp);
        arg0[n] = '\0';
        fclose(fp);
    }

    if (!arg0[0]) {
        const char *env = getenv("SHELL");

        if (!env || !*env)
            return 0;

        snprintf(arg0, sizeof(arg0), "%s", env);
    }

    const char *name = arg0;
    const char *slash = strrchr(arg0, '/');

    if (slash)
        name = slash + 1;
    while (*name == '-')
        name++;

    if (!*name)
        return 0;

    /* BusyBox's ash answers to "sh". */
    if (!strcmp(name, "sh") || !strcmp(name, "ash"))
        name = "ash";

    snprintf(buffer, size, "%s", name);
    return 1;
}

/* The file system type of "/" from /proc/mounts: "src / ext4 rw 0 0". */
static void root_fstype(char *buffer, size_t size)
{
    FILE *fp = fopen("/proc/mounts", "r");
    char line[256];

    buffer[0] = '\0';

    if (!fp)
        return;

    while (fgets(line, sizeof(line), fp)) {
        char src[64], path[64], type[32];

        if (sscanf(line, "%63s %63s %31s", src, path, type) == 3 &&
            !strcmp(path, "/")) {
            snprintf(buffer, size, "%s", type);
            break;
        }
    }

    fclose(fp);
}

/* ---------------------------------------------------------
 * PCI database and GPU detection
 * --------------------------------------------------------- */

static const char *gpu_vendor(unsigned vendor)
{
    switch (vendor) {
    case 0x10de: return "NVIDIA";
    case 0x1002: return "AMD";
    case 0x8086: return "Intel";
    case 0x1af4: return "Red Hat virtio";
    case 0x1234: return "QEMU";
    case 0x15ad: return "VMware";
    default:     return "Unknown vendor";
    }
}

/*
 * Search a PCI device in pci.ids:
 *
 * 10de  NVIDIA Corporation
 *     2684  AD102 [GeForce RTX 4090]
 */
static int pci_device_name(unsigned vendor, unsigned device,
                           char *name, size_t size)
{
    FILE *fp = fopen(PCI_IDS_PATH, "r");

    if (!fp)
        return 0;

    char line[512];
    int in_vendor = 0;

    while (fgets(line, sizeof(line), fp)) {
        if (line[0] == '#' || line[0] == '\n')
            continue;

        if (line[0] != '\t') {
            char *end;
            unsigned id = (unsigned)strtoul(line, &end, 16);

            if (end == line || (*end != ' ' && *end != '\t')) {
                in_vendor = 0;
                continue;
            }

            in_vendor = (id == vendor);
            continue;
        }

        if (in_vendor && line[1] != '\t') {
            char *p = line + 1;
            char *end;
            unsigned id = (unsigned)strtoul(p, &end, 16);

            if (end == p || (*end != ' ' && *end != '\t') || id != device)
                continue;

            p = end;
            while (*p == ' ' || *p == '\t')
                p++;

            p[strcspn(p, "\r\n")] = '\0';
            snprintf(name, size, "%s", p);

            fclose(fp);
            return 1;
        }
    }

    fclose(fp);
    return 0;
}

static int find_gpus(char gpus[][GPU_SIZE], int max)
{
    FILE *fp = fopen("/proc/pci", "r");

    if (!fp)
        return 0;

    char line[256];
    int count = 0;

    while (count < max && fgets(line, sizeof(line), fp)) {
        unsigned bus, dev, func, cls, vendor, device;

        if (sscanf(line, "%x:%x.%u %x %x:%x",
                   &bus, &dev, &func, &cls, &vendor, &device) != 6)
            continue;

        if ((cls >> 8) != 0x03)         /* display controller */
            continue;

        char model[96];

        if (pci_device_name(vendor, device, model, sizeof(model)))
            snprintf(gpus[count], GPU_SIZE, "%s %s", gpu_vendor(vendor), model);
        else
            snprintf(gpus[count], GPU_SIZE, "%s [%04x:%04x]",
                     gpu_vendor(vendor), vendor, device);

        count++;
    }

    fclose(fp);
    return count;
}

/* ---------------------------------------------------------
 * Output
 * --------------------------------------------------------- */

/* fastfetch's two rows of colour blocks (normal, then bright). */
static void add_colour_blocks(void)
{
    char row[LINE_SIZE];
    int n;

    n = 0;
    for (int c = 40; c <= 47; c++)
        n += snprintf(row + n, sizeof(row) - n, "\033[%dm   ", c);
    snprintf(row + n, sizeof(row) - n, RESET);
    add_raw(row);

    n = 0;
    for (int c = 100; c <= 107; c++)
        n += snprintf(row + n, sizeof(row) - n, "\033[%dm   ", c);
    snprintf(row + n, sizeof(row) - n, RESET);
    add_raw(row);
}

int main(void)
{
    struct utsname uts;
    char host[128] = "prismos";
    const char *user = getenv("USER");
    char buf[LINE_SIZE / 2];

    if (!user || !*user)
        user = "root";

    if (uname(&uts) != 0) {
        memset(&uts, 0, sizeof(uts));
        strcpy(uts.sysname, "PrismOS");
        strcpy(uts.release, "Unknown");
        strcpy(uts.machine, "Unknown");
    } else if (uts.nodename[0]) {
        snprintf(host, sizeof(host), "%s", uts.nodename);
    }

    /* title and its underline */
    char identity[256];
    snprintf(identity, sizeof(identity), "%s@%s", user, host);

    char title[LINE_SIZE];
    snprintf(title, sizeof(title), SWCOLOR "%s" RESET, identity);
    add_raw(title);

    /* Solid rule (U+2500), no spaces, right under the identity. */
    char dashes[256];
    size_t id_len = strlen(identity);
    if (id_len > sizeof(dashes) / 3 - 1)
        id_len = sizeof(dashes) / 3 - 1;
    for (size_t i = 0; i < id_len; i++)
        memcpy(dashes + i * 3, "\xe2\x94\x80", 3);
    dashes[id_len * 3] = '\0';

    char rule[320];
    snprintf(rule, sizeof(rule), SWCOLOR "%s" RESET, dashes);
    add_raw(rule);

    add("OS", "PrismOS -> %s", uts.machine);
    add("Kernel", "%s -> %s", uts.sysname, uts.release);

    format_uptime(buf, sizeof(buf));
    add("Uptime", "%s", buf);

    if (read_shell(buf, sizeof(buf)))
        add("Shell", "%s", buf);

    const char *term = getenv("TERM");
    if (term && *term)
        add("Terminal", "%s", term);

    if (read_cpu(buf, sizeof(buf)))
        add_hw("CPU", "%s", buf);

    char gpus[MAX_GPUS][GPU_SIZE];
    int gpu_count = find_gpus(gpus, MAX_GPUS);

    for (int i = 0; i < gpu_count; i++) {
        if (gpu_count == 1) {
            add_hw("GPU", "%s", gpus[i]);
        } else {
            char key[16];
            snprintf(key, sizeof(key), "GPU %d", i + 1);
            add_hw(key, "%s", gpus[i]);
        }
    }

    unsigned long total, avail;
    if (read_memory(&total, &avail)) {
        char used_s[32], total_s[32];
        unsigned long used = total - avail;

        fmt_size(used_s, sizeof(used_s), (double)used);
        fmt_size(total_s, sizeof(total_s), (double)total);
        add_hw("Memory", "%s / %s (%lu%%)", used_s, total_s, used * 100 / total);
    }

    struct statvfs sv;
    if (statvfs("/", &sv) == 0 && sv.f_blocks) {
        double frs = sv.f_frsize ? (double)sv.f_frsize : (double)sv.f_bsize;
        double total_kib = (double)sv.f_blocks * frs / 1024.0;
        double used_kib = ((double)sv.f_blocks - (double)sv.f_bfree) * frs / 1024.0;
        char used_s[32], total_s[32], type[32];

        fmt_size(used_s, sizeof(used_s), used_kib);
        fmt_size(total_s, sizeof(total_s), total_kib);
        root_fstype(type, sizeof(type));

        if (type[0])
            add_hw("Disk (/)", "%s / %s (%.0f%%) -> %s",
                   used_s, total_s, used_kib * 100.0 / total_kib, type);
        else
            add_hw("Disk (/)", "%s / %s (%.0f%%)",
                   used_s, total_s, used_kib * 100.0 / total_kib);
    }

    const char *lang = getenv("LANG");
    if (lang && *lang)
        add("Locale", "%s", lang);

    add_raw("");
    add_colour_blocks();

    /* logo and info side by side, artwork flush with the left edge */
    int rows = nlines > LOGO_ROWS ? nlines : LOGO_ROWS;
    const int trim = logo_indent();
    const int art_w = logo_art_width();
    const int gap = 3;

    printf("\n");

    for (int i = 0; i < rows; i++) {
        if (i < LOGO_ROWS)
            printf("%s%-*s" RESET, logo_color(i), art_w, logo[i] + trim);
        else
            printf("%-*s", art_w, "");

        printf("%*s%s\n", gap, "", i < nlines ? lines[i] : "");
    }

    printf("\n");

    return 0;
}