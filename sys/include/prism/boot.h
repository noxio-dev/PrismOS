/* SPDX-License-Identifier: GPL-3.0-or-later */
/* Copyright (c) 2026 noxio-dev */
/*
 * PrismOS boot protocol: what the loader hands to the kernel.
 *
 * The kernel is an ELF64 executable linked in the top 2 GiB of the address
 * space (KERNBASE).  The loader enters it in 64-bit long mode with:
 *
 *   rdi = physical address of struct prism_bootinfo
 *   cs  = 0x08 (64-bit code), ds/es/ss = 0x10, interrupts disabled
 *   paging enabled: identity map of the first 4 GiB (2 MiB pages) plus the
 *     kernel image mapped at its link address
 *   rsp = a 64 KiB stack inside boot data (reclaimable memory)
 *
 * Every pointer in these structures is a physical address; all of them are
 * reachable through the identity map.  Memory typed PRISM_MEM_LOADER holds
 * the boot info, page tables and stack and may be reclaimed once the kernel
 * has copied what it needs and switched to its own page tables.
 *
 * The Rust mirror of these definitions is sys/kern/src/boot.rs.
 */
#ifndef PRISM_BOOT_H
#define PRISM_BOOT_H

#include <stdint.h>

#define PRISM_BOOT_MAGIC    0x4F4F424D53495250ULL      /* "PRISMBOO" */
#define PRISM_BOOT_VERSION  1

#define PRISM_FW_BIOS       1
#define PRISM_FW_UEFI       2

#define PRISM_FLAG_FB       (1u << 0)   /* linear framebuffer valid */
#define PRISM_FLAG_VGATEXT  (1u << 1)   /* VGA text mode at 0xB8000 */
#define PRISM_FLAG_DISPLAY  (1u << 2)   /* struct prism_display (bootinfo tail) is valid */
#define PRISM_FLAG_ROOT     (1u << 3)   /* struct prism_root (bootinfo tail) is valid */

#define PRISM_MEM_USABLE    1
#define PRISM_MEM_RESERVED  2
#define PRISM_MEM_ACPI_RECL 3
#define PRISM_MEM_ACPI_NVS  4
#define PRISM_MEM_BAD       5
#define PRISM_MEM_LOADER    6           /* reclaimable: loader, boot data */
#define PRISM_MEM_KERNEL    7           /* kernel image and modules */

struct prism_mmap_entry {
    uint64_t base;
    uint64_t length;
    uint32_t type;
    uint32_t reserved;
};

struct prism_module {
    uint64_t phys;
    uint64_t size;
    char     name[32];
    char     type[16];
};

struct prism_framebuffer {
    uint64_t addr;
    uint32_t width;
    uint32_t height;
    uint32_t pitch;                     /* bytes per scan line */
    uint32_t bpp;
    uint8_t  red_shift, red_bits;
    uint8_t  green_shift, green_bits;
    uint8_t  blue_shift, blue_bits;
    uint16_t reserved;
};

/*
 * Display hand-off ("boot-time KMS").  The loader enumerates the modes the
 * firmware can drive (UEFI GOP, or VESA VBE on BIOS), picks one according to
 * loader.conf (kms_resolution & co, see docs/DISPLAY.md), sets it, and tells
 * the kernel what it did: the mode list, the mode in use, and the monitor's
 * EDID when the firmware exposes one.  The kernel's DRM/KMS layer can use it
 * to advertise real modes and the connector's preferred (native) mode instead
 * of a single frozen framebuffer.
 *
 * The mode table and the EDID live in loader memory (PRISM_MEM_LOADER, like
 * the rest of the boot info): copy what you need before reclaiming it.
 * The table is only meaningful when PRISM_FLAG_DISPLAY is set and bootinfo.size
 * covers the whole structure; `fb` above stays the authority for the
 * framebuffer actually in use.
 */
#define PRISM_DISPLAY_MAX_MODES 256
#define PRISM_EDID_MAX          512     /* base block + up to 3 extensions */
#define PRISM_DISP_NONE         0xFFFFFFFFu

#define PRISM_DMODE_CURRENT     (1u << 0)   /* the mode in use at hand-off */
#define PRISM_DMODE_NATIVE      (1u << 1)   /* the monitor's preferred mode (EDID) */

struct prism_display_mode {
    uint32_t id;                        /* firmware mode: GOP mode number or VBE mode */
    uint32_t width;
    uint32_t height;
    uint32_t bpp;                       /* always 32: the only depth the loader hands over */
    uint32_t pitch;                     /* bytes per scan line */
    uint32_t flags;                     /* PRISM_DMODE_* */
    uint8_t  red_shift, red_bits;
    uint8_t  green_shift, green_bits;
    uint8_t  blue_shift, blue_bits;
    uint16_t reserved;
};

#define PRISM_DISP_DRIVER_NONE  0       /* no display was found (or kms_resolution=off) */
#define PRISM_DISP_DRIVER_GOP   1       /* UEFI Graphics Output Protocol */
#define PRISM_DISP_DRIVER_VBE   2       /* VESA BIOS Extensions */

#define PRISM_DISP_EDID_VALID    (1u << 0)  /* edid_phys/edid_size hold a checksummed EDID */
#define PRISM_DISP_EDID_OVERRIDE (1u << 1)  /* ... read from kms_edid=<file>, not the monitor */
#define PRISM_DISP_MODESET       (1u << 2)  /* the loader changed the mode (not the firmware's own) */
#define PRISM_DISP_FALLBACK      (1u << 3)  /* the requested/native mode was unavailable */

struct prism_display {
    uint32_t size;                      /* sizeof(struct prism_display) */
    uint32_t driver;                    /* PRISM_DISP_DRIVER_* */
    uint32_t flags;                     /* PRISM_DISP_* */
    uint32_t current;                   /* modes[] index in use, PRISM_DISP_NONE if none */
    uint32_t native;                    /* modes[] index of the EDID preferred mode, or NONE */
    uint32_t mode_count;
    uint32_t mode_entry_size;           /* sizeof(struct prism_display_mode) */
    uint32_t edid_size;                 /* bytes at edid_phys (multiple of 128), 0 if none */
    uint64_t modes_phys;                /* struct prism_display_mode[] */
    uint64_t edid_phys;
};

/*
 * The ext4 volume the loader read the kernel from: the kernel mounts that one
 * on "/" and no other, whatever else is plugged in (another system's root has
 * an /sbin/init too).  Not set when the kernel came from a FAT volume.
 */
struct prism_root {
    uint8_t  uuid[16];                  /* s_uuid of its superblock */
    uint64_t lba;                       /* its first 512-byte sector: tells copies apart */
};

struct prism_bootinfo {
    uint64_t magic;
    uint32_t version;
    uint32_t size;                      /* sizeof(struct prism_bootinfo) */
    uint32_t firmware;                  /* PRISM_FW_* */
    uint32_t flags;                     /* PRISM_FLAG_* */
    uint64_t kernel_phys;               /* physical base of the kernel image */
    uint64_t kernel_virt;               /* virtual base it is mapped at */
    uint64_t kernel_size;
    uint64_t mmap_phys;                 /* struct prism_mmap_entry[] */
    uint32_t mmap_count;
    uint32_t mmap_entry_size;
    uint64_t modules_phys;              /* struct prism_module[] */
    uint32_t module_count;
    uint32_t module_entry_size;
    uint64_t cmdline_phys;              /* NUL terminated kernel arguments */
    uint64_t env_phys;                  /* "name=value\0...\0\0" */
    uint64_t rsdp_phys;                 /* ACPI RSDP, 0 if none */
    uint64_t smbios_phys;               /* SMBIOS entry point, 0 if none */
    uint64_t efi_system_table;          /* EFI system table, 0 on BIOS */
    uint64_t pml4_phys;                 /* page table root in use */
    struct prism_framebuffer fb;
    /* --- appended after protocol version 1 shipped: older kernels simply
     * ignore the tail (they only require size >= their own sizeof) ------- */
    struct prism_display display;       /* valid iff flags & PRISM_FLAG_DISPLAY */
    struct prism_root root;             /* valid iff flags & PRISM_FLAG_ROOT */
};

#if defined(__STDC_VERSION__) && __STDC_VERSION__ >= 201112L
_Static_assert(sizeof(struct prism_framebuffer) == 32, "prism_framebuffer layout");
_Static_assert(sizeof(struct prism_display_mode) == 32, "prism_display_mode layout");
_Static_assert(sizeof(struct prism_display) == 48, "prism_display layout");
/* the Rust mirror's BootInfo (sys/kern/src/boot.rs) ends here: 160 bytes */
_Static_assert(__builtin_offsetof(struct prism_bootinfo, display) == 160, "bootinfo tail offset");
_Static_assert(__builtin_offsetof(struct prism_bootinfo, root) == 208, "bootinfo root offset");
_Static_assert(sizeof(struct prism_root) == 24, "prism_root layout");
#endif

#endif
