/*
 * Pure C11 helpers for Gizlet OS early-boot initramfs (/init).
 * Kept free of Linux-specific headers so init_test.c runs on any Bazel host.
 */
#ifndef GIZLET_INITRAMFS_INIT_LOGIC_H
#define GIZLET_INITRAMFS_INIT_LOGIC_H

#include <ctype.h>
#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>

#define GIZLET_DATA_UUID "cef58f4f-a7a3-40ac-9cb3-bd8d89aab65f"

enum gizlet_os_slot {
    OS_SLOT_FACTORY = 0,
    OS_SLOT_A = 1,
    OS_SLOT_B = 2,
};

struct gizlet_init_args {
    char root_spec[128];
    enum gizlet_os_slot slot;
    bool trial;
    bool mig;
};

static inline const char *gizlet_slot_name(enum gizlet_os_slot slot) {
    switch (slot) {
    case OS_SLOT_A:
        return "a";
    case OS_SLOT_B:
        return "b";
    default:
        return "factory";
    }
}

static inline const char *gizlet_slot_rootfs_relpath(enum gizlet_os_slot slot) {
    switch (slot) {
    case OS_SLOT_A:
        return "device/os/slot_a/rootfs.sqfs";
    case OS_SLOT_B:
        return "device/os/slot_b/rootfs.sqfs";
    default:
        return NULL;
    }
}

/* Parses root=, gizlet.os_slot=, gizlet.os_trial=, and gizlet.os_mig= from /proc/cmdline.
 * Last occurrence wins for each key, matching Linux kernel semantics. */
static inline void gizlet_parse_cmdline(const char *cmdline, struct gizlet_init_args *out) {
    memset(out, 0, sizeof(*out));
    out->slot = OS_SLOT_FACTORY;
    out->trial = false;
    out->mig = false;
    if (!cmdline) return;

    const char *p = cmdline;
    while (*p) {
        while (*p == ' ' || *p == '\t' || *p == '\r' || *p == '\n') p++;
        if (!*p) break;
        const char *start = p;
        while (*p && *p != ' ' && *p != '\t' && *p != '\r' && *p != '\n') p++;
        size_t len = (size_t)(p - start);

        if (len > 5 && memcmp(start, "root=", 5) == 0) {
            size_t vlen = len - 5;
            if (vlen < sizeof(out->root_spec)) {
                memcpy(out->root_spec, start + 5, vlen);
                out->root_spec[vlen] = '\0';
            }
        } else if (len > 15 && memcmp(start, "gizlet.os_slot=", 15) == 0) {
            const char *val = start + 15;
            size_t vlen = len - 15;
            if (vlen == 1 && val[0] == 'a')
                out->slot = OS_SLOT_A;
            else if (vlen == 1 && val[0] == 'b')
                out->slot = OS_SLOT_B;
            else
                out->slot = OS_SLOT_FACTORY;
        } else if (len > 16 && memcmp(start, "gizlet.os_trial=", 16) == 0) {
            const char *val = start + 16;
            size_t vlen = len - 16;
            out->trial = (vlen == 1 && val[0] == '1');
        } else if (len > 14 && memcmp(start, "gizlet.os_mig=", 14) == 0) {
            const char *val = start + 14;
            size_t vlen = len - 14;
            out->mig = (vlen == 1 && val[0] == '1');
        }
    }
}

static inline int gizlet_hex_digit(char c) {
    if (c >= '0' && c <= '9') return c - '0';
    if (c >= 'a' && c <= 'f') return c - 'a' + 10;
    if (c >= 'A' && c <= 'F') return c - 'A' + 10;
    return -1;
}

/* Parses an MBR PARTUUID=<8-hex-disk-sig>-<2-hex-partnum> root specification. */
static inline bool gizlet_parse_partuuid_mbr(const char *root_spec, uint32_t *disk_sig, unsigned *part_num) {
    if (!root_spec || strncmp(root_spec, "PARTUUID=", 9) != 0) return false;
    const char *s = root_spec + 9;
    if (strlen(s) != 11 || s[8] != '-') return false;

    uint32_t sig = 0;
    for (int i = 0; i < 8; i++) {
        int d = gizlet_hex_digit(s[i]);
        if (d < 0) return false;
        sig = (sig << 4) | (uint32_t)d;
    }
    int hi = gizlet_hex_digit(s[9]);
    int lo = gizlet_hex_digit(s[10]);
    if (hi < 0 || lo < 0) return false;
    unsigned pn = (unsigned)((hi << 4) | lo);
    if (pn < 1 || pn > 4) return false;

    *disk_sig = sig;
    *part_num = pn;
    return true;
}

/* Splits a direct /dev/<disk>[p]<N> partition path into whole disk path and
 * partition number (1..15). Rejects traversal or malformed names. */
static inline bool gizlet_split_dev_part(const char *dev_path, char *disk_out, size_t disk_cap, unsigned *part_out) {
    if (!dev_path || strncmp(dev_path, "/dev/", 5) != 0) return false;
    const char *name = dev_path + 5;
    size_t len = strlen(name);
    if (len < 2 || len >= 64) return false;
    for (size_t i = 0; i < len; i++) {
        unsigned char c = (unsigned char)name[i];
        if (!isalnum(c) && c != '_' && c != '-') return false;
    }

    size_t end = len;
    while (end > 0 && isdigit((unsigned char)name[end - 1])) end--;
    if (end == len || end == 0) return false;

    unsigned pn = 0;
    for (size_t i = end; i < len; i++) {
        pn = pn * 10u + (unsigned)(name[i] - '0');
        if (pn > 15u) return false;
    }
    if (pn == 0) return false;

    /* Devices ending in a digit (mmcblk0p2, nvme0n1p2) carry a 'p' separator. */
    size_t disk_name_len = end;
    if (end >= 2 && name[end - 1] == 'p' && isdigit((unsigned char)name[end - 2])) {
        disk_name_len = end - 1;
    } else if (isdigit((unsigned char)name[end - 1])) {
        return false;
    }
    if (disk_name_len == 0 || 5 + disk_name_len + 1 > disk_cap) return false;

    memcpy(disk_out, "/dev/", 5);
    memcpy(disk_out + 5, name, disk_name_len);
    disk_out[5 + disk_name_len] = '\0';
    *part_out = pn;
    return true;
}

/* Formats sibling partition path for a whole disk (/dev/mmcblk0 -> /dev/mmcblk0p3,
 * /dev/vda -> /dev/vda3). */
static inline bool gizlet_sibling_part_path(const char *disk_dev, unsigned part_num, char *out, size_t cap) {
    if (!disk_dev || !disk_dev[0] || part_num < 1 || part_num > 15) return false;
    size_t len = strlen(disk_dev);
    const char *sep = isdigit((unsigned char)disk_dev[len - 1]) ? "p" : "";
    int n = snprintf(out, cap, "%s%s%u", disk_dev, sep, part_num);
    return n > 0 && (size_t)n < cap;
}

/* Checks an MBR sector (512 bytes) for valid 0x55AA signature and extracts the
 * 32-bit little-endian disk signature at offset 440. */
static inline bool gizlet_mbr_disk_sig(const uint8_t mbr[512], uint32_t *sig_out) {
    if (!mbr || mbr[510] != 0x55 || mbr[511] != 0xAA) return false;
    *sig_out = (uint32_t)mbr[440] |
               ((uint32_t)mbr[441] << 8) |
               ((uint32_t)mbr[442] << 16) |
               ((uint32_t)mbr[443] << 24);
    return true;
}

/* Parses an ext4 superblock (1024 bytes read from offset 1024):
 * magic (0xEF53 at 0x38), s_state (at 0x3A), and formatted UUID (at 0x68). */
static inline bool gizlet_parse_ext4_sb(const uint8_t sb[1024], uint16_t *magic_out, uint16_t *state_out,
                                        char uuid_out[37]) {
    static const char hex[] = "0123456789abcdef";
    if (!sb) return false;
    uint16_t magic = (uint16_t)((uint16_t)sb[0x38] | ((uint16_t)sb[0x39] << 8));
    uint16_t state = (uint16_t)((uint16_t)sb[0x3A] | ((uint16_t)sb[0x3B] << 8));
    if (magic_out) *magic_out = magic;
    if (state_out) *state_out = state;
    if (uuid_out) {
        int o = 0;
        for (int i = 0; i < 16; i++) {
            if (i == 4 || i == 6 || i == 8 || i == 10) uuid_out[o++] = '-';
            uint8_t b = sb[0x68 + i];
            uuid_out[o++] = hex[b >> 4];
            uuid_out[o++] = hex[b & 0x0f];
        }
        uuid_out[o] = '\0';
    }
    return magic == 0xEF53;
}

/* Matches gizlet-mount-data: p3 needs offline e2fsck -p whenever EXT2_VALID_FS (1)
 * is clear (interrupted desktop write or unclean shutdown) or EXT2_ERROR_FS (2)
 * is set. */
static inline bool gizlet_ext4_needs_fsck(uint16_t state) {
    return (state & 3u) != 1u;
}

#endif
