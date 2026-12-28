#include <assert.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>

#include "init_logic.h"

static void test_parse_cmdline(void) {
    struct gizlet_init_args args;

    gizlet_parse_cmdline("console=ttyS2,1500000n8 root=PARTUUID=36335030-02 rootfstype=squashfs ro", &args);
    assert(strcmp(args.root_spec, "PARTUUID=36335030-02") == 0);
    assert(args.slot == OS_SLOT_FACTORY);
    assert(!args.trial);

    gizlet_parse_cmdline("root=/dev/mmcblk1p2 gizlet.os_slot=b gizlet.os_trial=1", &args);
    assert(strcmp(args.root_spec, "/dev/mmcblk1p2") == 0);
    assert(args.slot == OS_SLOT_B);
    assert(args.trial);

    /* Last occurrence wins, invalid slot falls back to factory. */
    gizlet_parse_cmdline("root=/dev/vda2 gizlet.os_slot=b gizlet.os_slot=a gizlet.os_trial=1 gizlet.os_trial=0", &args);
    assert(args.slot == OS_SLOT_A);
    assert(!args.trial);

    gizlet_parse_cmdline("root=/dev/vda2 gizlet.os_slot=../evil", &args);
    assert(args.slot == OS_SLOT_FACTORY);
    assert(!args.mig);

    gizlet_parse_cmdline("root=/dev/mmcblk0p2 gizlet.os_slot=b gizlet.os_trial=0 gizlet.os_mig=1", &args);
    assert(args.slot == OS_SLOT_B);
    assert(!args.trial);
    assert(args.mig);

    gizlet_parse_cmdline("root=/dev/mmcblk0p2 gizlet.os_slot=b gizlet.os_mig=1 gizlet.os_mig=0", &args);
    assert(!args.mig);
}

static void test_partuuid_and_dev_paths(void) {
    uint32_t sig = 0;
    unsigned pn = 0;
    assert(gizlet_parse_partuuid_mbr("PARTUUID=36335030-02", &sig, &pn));
    assert(sig == 0x36335030u && pn == 2u);
    assert(gizlet_parse_partuuid_mbr("PARTUUID=48373030-02", &sig, &pn));
    assert(sig == 0x48373030u && pn == 2u);
    assert(!gizlet_parse_partuuid_mbr("PARTUUID=36335030-00", &sig, &pn));
    assert(!gizlet_parse_partuuid_mbr("PARTUUID=36335030-05", &sig, &pn));
    assert(!gizlet_parse_partuuid_mbr("PARTUUID=zzzzzzzz-02", &sig, &pn));
    assert(!gizlet_parse_partuuid_mbr("/dev/mmcblk0p2", &sig, &pn));

    char disk[64];
    assert(gizlet_split_dev_part("/dev/mmcblk1p2", disk, sizeof(disk), &pn));
    assert(strcmp(disk, "/dev/mmcblk1") == 0 && pn == 2u);
    assert(gizlet_split_dev_part("/dev/vda2", disk, sizeof(disk), &pn));
    assert(strcmp(disk, "/dev/vda") == 0 && pn == 2u);
    assert(!gizlet_split_dev_part("/dev/../etc/passwd", disk, sizeof(disk), &pn));
    assert(!gizlet_split_dev_part("/dev/mmcblk0", disk, sizeof(disk), &pn));

    char sib[64];
    assert(gizlet_sibling_part_path("/dev/mmcblk0", 3, sib, sizeof(sib)));
    assert(strcmp(sib, "/dev/mmcblk0p3") == 0);
    assert(gizlet_sibling_part_path("/dev/vda", 3, sib, sizeof(sib)));
    assert(strcmp(sib, "/dev/vda3") == 0);
}

static void test_mbr_and_ext4_sb(void) {
    uint8_t mbr[512];
    memset(mbr, 0, sizeof(mbr));
    uint32_t sig = 0;
    assert(!gizlet_mbr_disk_sig(mbr, &sig));
    mbr[510] = 0x55;
    mbr[511] = 0xAA;
    mbr[440] = 0x30;
    mbr[441] = 0x50;
    mbr[442] = 0x33;
    mbr[443] = 0x36;
    assert(gizlet_mbr_disk_sig(mbr, &sig) && sig == 0x36335030u);

    uint8_t sb[1024];
    memset(sb, 0, sizeof(sb));
    uint16_t magic = 0, state = 0;
    char uuid[37];
    assert(!gizlet_parse_ext4_sb(sb, &magic, &state, uuid));
    sb[0x38] = 0x53;
    sb[0x39] = 0xEF;
    sb[0x3A] = 0x01;
    sb[0x3B] = 0x00;
    const uint8_t raw_uuid[16] = {
        0xce, 0xf5, 0x8f, 0x4f, 0xa7, 0xa3, 0x40, 0xac,
        0x9c, 0xb3, 0xbd, 0x8d, 0x89, 0xaa, 0xb6, 0x5f,
    };
    memcpy(sb + 0x68, raw_uuid, 16);
    assert(gizlet_parse_ext4_sb(sb, &magic, &state, uuid));
    assert(magic == 0xEF53 && state == 1);
    assert(strcmp(uuid, GIZLET_DATA_UUID) == 0);

    assert(!gizlet_ext4_needs_fsck(1));  /* EXT2_VALID_FS cleanly set */
    assert(!gizlet_ext4_needs_fsck(5));  /* EXT2_VALID_FS + EXT4_ORPHAN_FS */
    assert(gizlet_ext4_needs_fsck(0));   /* interrupted desktop write / unclean */
    assert(gizlet_ext4_needs_fsck(2));   /* EXT2_ERROR_FS */
    assert(gizlet_ext4_needs_fsck(3));   /* EXT2_VALID_FS | EXT2_ERROR_FS */
    assert(gizlet_ext4_needs_fsck(4));   /* EXT2_VALID_FS clear + orphan bit */

    assert(strcmp(gizlet_slot_rootfs_relpath(OS_SLOT_A), "device/os/slot_a/rootfs.sqfs") == 0);
    assert(strcmp(gizlet_slot_rootfs_relpath(OS_SLOT_B), "device/os/slot_b/rootfs.sqfs") == 0);
    assert(gizlet_slot_rootfs_relpath(OS_SLOT_FACTORY) == NULL);
}

int main(void) {
    test_parse_cmdline();
    test_partuuid_and_dev_paths();
    test_mbr_and_ext4_sb();
    puts("init_test: all assertions passed");
    return 0;
}
