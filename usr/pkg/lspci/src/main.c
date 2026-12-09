
/* SPDX-License-Identifier: GPL-3.0-or-later
 * Copyright (c) 2026 noxio-dev
 *
 * lspci -- PCI device listing for PrismOS.
 * Reads the kernel's /proc/pci interface.
 */

#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#define PCI_PATH "/proc/pci"
#define PCI_IDS_PATH "/usr/share/hwdata/pci.ids"

#define NAME_SIZE 192
#define LINE_SIZE 512

static const char *class_name(unsigned cls)
{
    switch (cls) {
    case 0x00: return "Unclassified device";
    case 0x01: return "Mass storage controller";
    case 0x02: return "Network controller";
    case 0x03: return "VGA compatible controller";
    case 0x04: return "Multimedia controller";
    case 0x05: return "Memory controller";
    case 0x06: return "Bridge";
    case 0x07: return "Communication controller";
    case 0x08: return "System peripheral";
    case 0x09: return "Input controller";
    case 0x0a: return "Docking station";
    case 0x0b: return "Processor";
    case 0x0c: return "Serial bus controller";
    case 0x0d: return "Wireless controller";
    case 0x0e: return "Intelligent controller";
    case 0x0f: return "Satellite controller";
    case 0x10: return "Encryption controller";
    case 0x11: return "Signal processing controller";
    default:   return "Unknown device";
    }
}

static void trim(char *s)
{
    s[strcspn(s, "\r\n")] = '\0';
}

/* Resolve vendor and device names using pci.ids. */
static void lookup_names(unsigned vendor, unsigned device,
                         char *vendor_out, size_t vendor_size,
                         char *device_out, size_t device_size)
{
    snprintf(vendor_out, vendor_size, "Unknown vendor");
    snprintf(device_out, device_size, "Unknown device");

    FILE *fp = fopen(PCI_IDS_PATH, "r");
    if (!fp)
        return;

    char line[LINE_SIZE];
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

            if (in_vendor) {
                while (*end == ' ' || *end == '\t')
                    end++;

                trim(end);
                snprintf(vendor_out, vendor_size, "%s", end);
            }

            continue;
        }

        /* One tab = device, two tabs = subsystem. */
        if (in_vendor && line[1] != '\t') {
            char *p = line + 1;
            char *end;
            unsigned id = (unsigned)strtoul(p, &end, 16);

            if (end == p || id != device ||
                (*end != ' ' && *end != '\t'))
                continue;

            while (*end == ' ' || *end == '\t')
                end++;

            trim(end);
            snprintf(device_out, device_size, "%s", end);
            break;
        }
    }

    fclose(fp);
}

int main(int argc, char **argv)
{
    int numeric_only = 0;
    int show_ids = 0;

    for (int i = 1; i < argc; i++) {
        if (!strcmp(argv[i], "-n")) {
            numeric_only = 1;
        } else if (!strcmp(argv[i], "-nn")) {
            show_ids = 1;
        } else if (!strcmp(argv[i], "--help") ||
                   !strcmp(argv[i], "-h")) {
            puts("Usage: lspci [-n|-nn]");
            puts("  -n   Numeric IDs only");
            puts("  -nn  Show names and numeric IDs");
            return 0;
        } else {
            fprintf(stderr, "lspci: unknown option: %s\n", argv[i]);
            return 1;
        }
    }

    FILE *fp = fopen(PCI_PATH, "r");

    if (!fp) {
        perror("lspci: cannot open /proc/pci");
        return 1;
    }

    char line[LINE_SIZE];
    unsigned count = 0;

    while (fgets(line, sizeof(line), fp)) {
        unsigned bus, dev, func;
        unsigned cls, vendor, device;

        if (sscanf(line, "%x:%x.%u %x %x:%x",
                   &bus, &dev, &func, &cls, &vendor, &device) != 6)
            continue;

        char vendor_name[NAME_SIZE];
        char device_name[NAME_SIZE];

        if (!numeric_only) {
            lookup_names(vendor, device,
                         vendor_name, sizeof(vendor_name),
                         device_name, sizeof(device_name));
        }

        printf("%04x:%02x:%02x.%x ", 0, bus, dev, func);

        if (numeric_only) {
            printf("%s [%04x] [%04x:%04x]\n",
                   class_name((cls >> 8) & 0xff),
                   cls, vendor, device);
        } else if (show_ids) {
            printf("%s: %s %s [%04x:%04x]\n",
                   class_name((cls >> 8) & 0xff),
                   vendor_name, device_name, vendor, device);
        } else {
            printf("%s: %s %s\n",
                   class_name((cls >> 8) & 0xff),
                   vendor_name, device_name);
        }

        count++;
    }

    fclose(fp);

    if (count == 0)
        puts("No PCI devices found.");

    return 0;
}
