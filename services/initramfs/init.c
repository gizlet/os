/*
 * Gizlet OS embedded early-boot initramfs (/init).
 *
 * Mounts either:
 *   - factory: TF1 partition 2 (immutable SquashFS), identical to direct root= boot
 *   - slot a / b: TF1 partition 3 (GIZLETVAR ext4, mounted read-only at
 *     /run/gizlet-os-backing so gizlet-boot-guard stays read-only and
 *     gizlet-var's /var overlay never hides it), loop-mounting
 *     device/os/slot_<a|b>/rootfs.sqfs as the real / after verifying its
 *     kernel modules match uname -r.
 *
 * On OS OTA trial failure (gizlet.os_trial=1), reboots immediately so U-Boot
 * rolls back to the confirmed bank. On non-trial p3 failure, falls back to
 * factory partition 2 for recovery.
 */
#define _GNU_SOURCE
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <linux/loop.h>
#include <linux/reboot.h>
#include <stdarg.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/mount.h>
#include <sys/reboot.h>
#include <sys/stat.h>
#include <sys/utsname.h>
#include <time.h>
#include <unistd.h>

#include "init_logic.h"

static int kmsg_fd = -1;

static void log_msg(const char *fmt, ...) {
    char buf[512];
    int prefix = snprintf(buf, sizeof(buf), "<6>gizlet-init: ");
    if (prefix < 0) return;
    va_list ap;
    va_start(ap, fmt);
    int n = vsnprintf(buf + prefix, sizeof(buf) - (size_t)prefix, fmt, ap);
    va_end(ap);
    if (n < 0) return;
    size_t len = (size_t)prefix + (size_t)n;
    if (len >= sizeof(buf) - 1) len = sizeof(buf) - 2;
    buf[len++] = '\n';
    if (kmsg_fd >= 0) {
        ssize_t ignored = write(kmsg_fd, buf, len);
        (void)ignored;
    } else {
        ssize_t ignored = write(STDERR_FILENO, buf + 3, len - 3);
        (void)ignored;
    }
}

static void sleep_ms(long ms) {
    struct timespec ts;
    ts.tv_sec = ms / 1000;
    ts.tv_nsec = (ms % 1000) * 1000000L;
    nanosleep(&ts, NULL);
}

static bool read_exact_at(const char *path, off_t offset, uint8_t *buf, size_t len) {
    int fd = open(path, O_RDONLY | O_CLOEXEC);
    if (fd < 0) return false;
    size_t got = 0;
    while (got < len) {
        ssize_t r = pread(fd, buf + got, len - got, offset + (off_t)got);
        if (r <= 0) {
            if (r < 0 && errno == EINTR) continue;
            close(fd);
            return false;
        }
        got += (size_t)r;
    }
    close(fd);
    return true;
}

static bool write_text_file(const char *path, const char *text, mode_t mode) {
    int fd = open(path, O_WRONLY | O_CREAT | O_TRUNC | O_CLOEXEC, mode);
    if (fd < 0) return false;
    size_t len = strlen(text);
    size_t off = 0;
    while (off < len) {
        ssize_t w = write(fd, text + off, len - off);
        if (w < 0) {
            if (errno == EINTR) continue;
            close(fd);
            return false;
        }
        off += (size_t)w;
    }
    close(fd);
    return true;
}

static bool is_block_device(const char *path) {
    struct stat st;
    return stat(path, &st) == 0 && S_ISBLK(st.st_mode);
}

static bool is_virtual_block_name(const char *name) {
    return strncmp(name, "loop", 4) == 0 ||
           strncmp(name, "ram", 3) == 0 ||
           strncmp(name, "zram", 4) == 0 ||
           strncmp(name, "dm-", 3) == 0;
}

/* Locates the whole boot disk (e.g. /dev/mmcblk0) and partition 2 path from
 * the kernel root= parameter (PARTUUID=<mbr-sig>-<part> or /dev/<part>). */
static bool find_boot_disk(const char *root_spec, char *disk_out, size_t disk_cap,
                           char *p2_out, size_t p2_cap) {
    uint32_t want_sig = 0;
    unsigned want_part = 0;
    bool use_partuuid = gizlet_parse_partuuid_mbr(root_spec, &want_sig, &want_part);

    char direct_disk[128] = {0};
    unsigned direct_part = 0;
    bool use_direct = !use_partuuid &&
                      gizlet_split_dev_part(root_spec, direct_disk, sizeof(direct_disk), &direct_part);
    if (!use_partuuid && !use_direct) {
        log_msg("unsupported root= spec: %s", root_spec);
        return false;
    }

    for (int attempt = 0; attempt < 200; attempt++) {
        if (use_direct) {
            if (is_block_device(root_spec) && is_block_device(direct_disk)) {
                snprintf(disk_out, disk_cap, "%s", direct_disk);
                snprintf(p2_out, p2_cap, "%s", root_spec);
                return true;
            }
        } else {
            DIR *d = opendir("/sys/block");
            if (d) {
                struct dirent *ent;
                while ((ent = readdir(d)) != NULL) {
                    if (ent->d_name[0] == '.' || is_virtual_block_name(ent->d_name)) continue;
                    size_t name_len = strlen(ent->d_name);
                    if (name_len == 0 || name_len > 64) continue;
                    char dev[128];
                    memcpy(dev, "/dev/", 5);
                    memcpy(dev + 5, ent->d_name, name_len + 1);
                    uint8_t mbr[512];
                    uint32_t sig = 0;
                    if (!read_exact_at(dev, 0, mbr, sizeof(mbr))) continue;
                    if (!gizlet_mbr_disk_sig(mbr, &sig) || sig != want_sig) continue;
                    char part_dev[144];
                    if (gizlet_sibling_part_path(dev, want_part, part_dev, sizeof(part_dev)) &&
                        is_block_device(part_dev)) {
                        snprintf(disk_out, disk_cap, "%s", dev);
                        snprintf(p2_out, p2_cap, "%s", part_dev);
                        closedir(d);
                        return true;
                    }
                }
                closedir(d);
            }
        }
        sleep_ms(50);
    }
    return false;
}

static bool copy_fd_all(int src_fd, int dst_fd, off_t expected_size) {
    uint8_t buf[65536];
    off_t total = 0;
    if (lseek(src_fd, 0, SEEK_SET) != 0) return false;
    for (;;) {
        ssize_t r = read(src_fd, buf, sizeof(buf));
        if (r < 0) {
            if (errno == EINTR) continue;
            return false;
        }
        if (r == 0) break;
        ssize_t off = 0;
        while (off < r) {
            ssize_t w = write(dst_fd, buf + off, (size_t)(r - off));
            if (w < 0) {
                if (errno == EINTR) continue;
                return false;
            }
            off += w;
        }
        total += r;
    }
    return total == expected_size;
}

static bool mount_os_slot_from_p3(const char *disk_dev, enum gizlet_os_slot slot,
                                  bool mig, bool *using_ramroot_out) {
    *using_ramroot_out = false;
    const char *rel = gizlet_slot_rootfs_relpath(slot);
    if (!rel) return false;

    char p3_dev[144];
    if (!gizlet_sibling_part_path(disk_dev, 3, p3_dev, sizeof(p3_dev))) return false;
    for (int i = 0; i < 40 && !is_block_device(p3_dev); i++) sleep_ms(50);
    if (!is_block_device(p3_dev)) {
        log_msg("p3 block device missing: %s", p3_dev);
        return false;
    }

    uint8_t sb[1024];
    uint16_t magic = 0, state = 0;
    char uuid[37];
    if (!read_exact_at(p3_dev, 1024, sb, sizeof(sb)) ||
        !gizlet_parse_ext4_sb(sb, &magic, &state, uuid) ||
        strcmp(uuid, GIZLET_DATA_UUID) != 0) {
        log_msg("p3 ext4 superblock check failed on %s", p3_dev);
        return false;
    }
    /* Whenever EXT2_VALID_FS (1) is clear (e.g. interrupted desktop write or
     * unclean shutdown) or EXT2_ERROR_FS (2) is set, p3 must stay unmounted so
     * gizlet-mount-data can run full offline e2fsck -p. Mount p3 read-only with
     * noload (zero writes/journal replay), stage the slot rootfs in tmpfs, and
     * unmount p3 before switch_root. If p3 is too damaged to read rootfs.sqfs,
     * this returns false and falls back to factory p2 (which also runs e2fsck). */
    bool needs_fsck = gizlet_ext4_needs_fsck(state);
    bool use_ramroot = mig || needs_fsck;
    if (needs_fsck) {
        log_msg("p3 superblock state 0x%x requires offline e2fsck; staging rootfs in ramroot", state);
    }

    mkdir("/mnt", 0755);
    mkdir("/mnt/p3", 0700);
    const char *mount_opts = needs_fsck ? "noload" : NULL;
    if (mount(p3_dev, "/mnt/p3", "ext4", MS_RDONLY | MS_NODEV | MS_NOSUID | MS_NOATIME, mount_opts) != 0) {
        log_msg("failed to mount %s ro%s: %s", p3_dev, needs_fsck ? ",noload" : "", strerror(errno));
        return false;
    }

    char sqfs_path[256];
    snprintf(sqfs_path, sizeof(sqfs_path), "/mnt/p3/%s", rel);
    int sqfs_fd = open(sqfs_path, O_RDONLY | O_NOFOLLOW | O_CLOEXEC);
    if (sqfs_fd < 0) {
        log_msg("cannot open %s: %s", sqfs_path, strerror(errno));
        umount2("/mnt/p3", 0);
        return false;
    }

    uint8_t sq_magic[4];
    if (pread(sqfs_fd, sq_magic, 4, 0) != 4 || memcmp(sq_magic, "hsqs", 4) != 0) {
        log_msg("invalid SquashFS magic in %s", sqfs_path);
        close(sqfs_fd);
        umount2("/mnt/p3", 0);
        return false;
    }

    /* When an offline storage-v2 migration is pending (gizlet.os_mig=1) or p3
     * needs offline e2fsck -p, copy the slot rootfs into a temporary tmpfs and
     * unmount p3 so gizlet-mount-data can run offline e2fsck/resize2fs while
     * keeping this slot's matching kernel+rootfs pair. */
    bool ramroot = false;
    if (use_ramroot) {
        struct stat st;
        if (fstat(sqfs_fd, &st) != 0 || st.st_size <= 0 || st.st_size > (off_t)(256 * 1024 * 1024)) {
            log_msg("invalid rootfs size for migration ramroot");
            close(sqfs_fd);
            umount2("/mnt/p3", 0);
            return false;
        }
        mkdir("/mnt/ramroot", 0700);
        char opts[64];
        snprintf(opts, sizeof(opts), "mode=0700,size=%llu",
                 (unsigned long long)st.st_size + (4ULL * 1024ULL * 1024ULL));
        if (mount("tmpfs", "/mnt/ramroot", "tmpfs", MS_NOSUID | MS_NODEV, opts) != 0) {
            log_msg("failed to mount ramroot tmpfs: %s", strerror(errno));
            close(sqfs_fd);
            umount2("/mnt/p3", 0);
            return false;
        }
        int ram_fd = open("/mnt/ramroot/rootfs.sqfs", O_RDWR | O_CREAT | O_TRUNC | O_CLOEXEC, 0400);
        if (ram_fd < 0 || !copy_fd_all(sqfs_fd, ram_fd, st.st_size)) {
            log_msg("failed to copy rootfs to ramroot for migration: %s", strerror(errno));
            if (ram_fd >= 0) close(ram_fd);
            unlink("/mnt/ramroot/rootfs.sqfs");
            umount2("/mnt/ramroot", 0);
            close(sqfs_fd);
            umount2("/mnt/p3", 0);
            return false;
        }
        close(ram_fd);
        close(sqfs_fd);
        if (umount2("/mnt/p3", 0) != 0) {
            log_msg("failed to unmount p3 after ramroot copy: %s", strerror(errno));
            unlink("/mnt/ramroot/rootfs.sqfs");
            umount2("/mnt/ramroot", 0);
            return false;
        }
        sqfs_fd = open("/mnt/ramroot/rootfs.sqfs", O_RDONLY | O_NOFOLLOW | O_CLOEXEC);
        if (sqfs_fd < 0) {
            log_msg("cannot reopen ramroot sqfs: %s", strerror(errno));
            unlink("/mnt/ramroot/rootfs.sqfs");
            umount2("/mnt/ramroot", 0);
            return false;
        }
        ramroot = true;
    }

    const char *backing_mnt = ramroot ? "/mnt/ramroot" : "/mnt/p3";
    int ctl = open("/dev/loop-control", O_RDWR | O_CLOEXEC);
    if (ctl < 0) {
        log_msg("cannot open /dev/loop-control: %s", strerror(errno));
        close(sqfs_fd);
        umount2(backing_mnt, 0);
        return false;
    }
    int loop_num = ioctl(ctl, LOOP_CTL_GET_FREE);
    close(ctl);
    if (loop_num < 0) {
        log_msg("LOOP_CTL_GET_FREE failed: %s", strerror(errno));
        close(sqfs_fd);
        umount2(backing_mnt, 0);
        return false;
    }

    char loop_dev[64];
    snprintf(loop_dev, sizeof(loop_dev), "/dev/loop%d", loop_num);
    for (int i = 0; i < 20 && !is_block_device(loop_dev); i++) sleep_ms(25);
    int loop_fd = open(loop_dev, O_RDWR | O_CLOEXEC);
    if (loop_fd < 0) loop_fd = open(loop_dev, O_RDONLY | O_CLOEXEC);
    if (loop_fd < 0) {
        log_msg("cannot open %s: %s", loop_dev, strerror(errno));
        close(sqfs_fd);
        umount2(backing_mnt, 0);
        return false;
    }

    if (ioctl(loop_fd, LOOP_SET_FD, sqfs_fd) != 0) {
        log_msg("LOOP_SET_FD failed on %s: %s", loop_dev, strerror(errno));
        close(loop_fd);
        close(sqfs_fd);
        umount2(backing_mnt, 0);
        return false;
    }

    struct loop_info64 li;
    memset(&li, 0, sizeof(li));
    li.lo_flags = LO_FLAGS_READ_ONLY | LO_FLAGS_AUTOCLEAR;
    if (ramroot) {
        snprintf((char *)li.lo_file_name, LO_NAME_SIZE, "/run/gizlet-os-ramroot/rootfs.sqfs");
    } else {
        snprintf((char *)li.lo_file_name, LO_NAME_SIZE, "/run/gizlet-os-backing/%s", rel);
    }
    if (ioctl(loop_fd, LOOP_SET_STATUS64, &li) != 0) {
        log_msg("LOOP_SET_STATUS64 failed on %s: %s", loop_dev, strerror(errno));
        ioctl(loop_fd, LOOP_CLR_FD, 0);
        close(loop_fd);
        close(sqfs_fd);
        umount2(backing_mnt, 0);
        return false;
    }

    mkdir("/newroot", 0755);
    if (mount(loop_dev, "/newroot", "squashfs", MS_RDONLY, NULL) != 0) {
        log_msg("failed to mount %s at /newroot: %s", loop_dev, strerror(errno));
        ioctl(loop_fd, LOOP_CLR_FD, 0);
        close(loop_fd);
        close(sqfs_fd);
        umount2(backing_mnt, 0);
        return false;
    }
    /* The squashfs mount holds its own reference on the loop device. */
    close(loop_fd);
    close(sqfs_fd);

    /* Verify init exists (lstat handles absolute symlinks like /sbin/init ->
     * /lib/systemd/systemd before chroot) and kernel modules match uname -r. */
    struct utsname uts;
    if (uname(&uts) != 0) {
        umount2("/newroot", 0);
        umount2(backing_mnt, 0);
        return false;
    }
    struct stat init_st;
    char mod_dep[256];
    snprintf(mod_dep, sizeof(mod_dep), "/newroot/usr/lib/modules/%s/modules.dep", uts.release);
    bool has_init = lstat("/newroot/sbin/init", &init_st) == 0 ||
                    lstat("/newroot/usr/sbin/init", &init_st) == 0;
    bool has_systemd = access("/newroot/usr/lib/systemd/systemd", X_OK) == 0 ||
                       access("/newroot/lib/systemd/systemd", X_OK) == 0;
    if (!has_init || !has_systemd || access(mod_dep, R_OK) != 0) {
        log_msg("rootfs validation failed (init or %s missing)", mod_dep);
        umount2("/newroot", 0);
        umount2(backing_mnt, 0);
        return false;
    }

    *using_ramroot_out = ramroot;
    log_msg("mounted OS slot %s%s (%s)", gizlet_slot_name(slot), ramroot ? " via ramroot" : "", uts.release);
    return true;
}

/* Frees initramfs tmpfs entries before switch_root, staying strictly on root_dev
 * and skipping /newroot. */
static void clean_initramfs_dir(const char *dir_path, dev_t root_dev) {
    DIR *d = opendir(dir_path);
    if (!d) return;
    struct dirent *ent;
    while ((ent = readdir(d)) != NULL) {
        if (strcmp(ent->d_name, ".") == 0 || strcmp(ent->d_name, "..") == 0) continue;
        size_t dlen = strlen(dir_path);
        size_t nlen = strlen(ent->d_name);
        char child[512];
        if (strcmp(dir_path, "/") == 0) {
            if (strcmp(ent->d_name, "newroot") == 0) continue;
            if (1 + nlen >= sizeof(child)) continue;
            child[0] = '/';
            memcpy(child + 1, ent->d_name, nlen + 1);
        } else {
            if (dlen + 1 + nlen >= sizeof(child)) continue;
            memcpy(child, dir_path, dlen);
            child[dlen] = '/';
            memcpy(child + dlen + 1, ent->d_name, nlen + 1);
        }
        struct stat st;
        if (lstat(child, &st) != 0 || st.st_dev != root_dev) continue;
        if (S_ISDIR(st.st_mode)) {
            clean_initramfs_dir(child, root_dev);
            rmdir(child);
        } else {
            unlink(child);
        }
    }
    closedir(d);
}

static void reboot_now(const char *reason) {
    log_msg("%s; rebooting", reason);
    sync();
    sleep_ms(100);
    reboot(LINUX_REBOOT_CMD_RESTART);
    for (;;) pause();
}

int main(int argc, char **argv) {
    (void)argc;
    mkdir("/dev", 0755);
    mkdir("/proc", 0555);
    mkdir("/sys", 0555);
    mkdir("/newroot", 0755);

    if (mount("devtmpfs", "/dev", "devtmpfs", 0, NULL) != 0 && errno != EBUSY) {
        /* devtmpfs may already be mounted by CONFIG_DEVTMPFS_MOUNT */
    }
    (void)mount("proc", "/proc", "proc", MS_NOSUID | MS_NOEXEC | MS_NODEV, NULL);
    (void)mount("sysfs", "/sys", "sysfs", MS_NOSUID | MS_NOEXEC | MS_NODEV, NULL);

    kmsg_fd = open("/dev/kmsg", O_WRONLY | O_CLOEXEC);

    char cmdline[2048] = {0};
    int cmd_fd = open("/proc/cmdline", O_RDONLY | O_CLOEXEC);
    if (cmd_fd >= 0) {
        ssize_t n = read(cmd_fd, cmdline, sizeof(cmdline) - 1);
        if (n > 0) cmdline[n] = '\0';
        close(cmd_fd);
    }

    struct gizlet_init_args args;
    gizlet_parse_cmdline(cmdline, &args);

    char disk_dev[128] = {0};
    char p2_dev[144] = {0};
    if (!find_boot_disk(args.root_spec, disk_dev, sizeof(disk_dev), p2_dev, sizeof(p2_dev))) {
        reboot_now("boot disk not found");
    }

    enum gizlet_os_slot active_slot = args.slot;
    bool using_p3 = false;
    bool using_ramroot = false;
    if (active_slot == OS_SLOT_A || active_slot == OS_SLOT_B) {
        if (mount_os_slot_from_p3(disk_dev, active_slot, args.mig, &using_ramroot)) {
            using_p3 = true;
        } else if (args.trial) {
            reboot_now("OS OTA trial mount failed");
        } else {
            log_msg("falling back to factory root partition %s", p2_dev);
            active_slot = OS_SLOT_FACTORY;
        }
    }

    if (!using_p3) {
        if (mount(p2_dev, "/newroot", "squashfs", MS_RDONLY, NULL) != 0) {
            log_msg("failed to mount factory %s: %s", p2_dev, strerror(errno));
            reboot_now("factory root mount failed");
        }
    }

    /* Seed /run inside /newroot; systemd preserves an already-mounted tmpfs /run. */
    if (mount("tmpfs", "/newroot/run", "tmpfs", MS_NOSUID | MS_NODEV, "mode=0755") != 0) {
        log_msg("failed to mount /newroot/run: %s", strerror(errno));
        reboot_now("run tmpfs mount failed");
    }
    char line[160];
    snprintf(line, sizeof(line), "%s\n", disk_dev);
    (void)write_text_file("/newroot/run/gizlet-boot-disk", line, 0644);
    snprintf(line, sizeof(line), "%s\n", gizlet_slot_name(active_slot));
    (void)write_text_file("/newroot/run/gizlet-os-slot", line, 0644);
    if (args.trial) {
        (void)write_text_file("/newroot/run/gizlet-os-trial", "1\n", 0644);
    }

    if (using_p3 && using_ramroot) {
        mkdir("/newroot/run/gizlet-os-ramroot", 0700);
        if (mount("/mnt/ramroot", "/newroot/run/gizlet-os-ramroot", NULL, MS_MOVE, NULL) != 0) {
            log_msg("failed to move ramroot into /newroot/run/gizlet-os-ramroot: %s", strerror(errno));
            reboot_now("ramroot mount move failed");
        }
    } else if (using_p3) {
        mkdir("/newroot/run/gizlet-os-backing", 0700);
        if (mount("/mnt/p3", "/newroot/run/gizlet-os-backing", NULL, MS_MOVE, NULL) != 0) {
            log_msg("failed to move p3 mount into /newroot/run/gizlet-os-backing: %s", strerror(errno));
            reboot_now("p3 mount move failed");
        }
    }

    if (mount("/dev", "/newroot/dev", NULL, MS_MOVE, NULL) != 0) {
        log_msg("failed to move /dev: %s", strerror(errno));
    }
    (void)umount2("/proc", 0);
    (void)umount2("/sys", 0);

    if (kmsg_fd >= 0) {
        close(kmsg_fd);
        kmsg_fd = -1;
    }

    struct stat root_st;
    if (stat("/", &root_st) == 0) {
        clean_initramfs_dir("/", root_st.st_dev);
    }

    if (chdir("/newroot") != 0 ||
        mount(".", "/", NULL, MS_MOVE, NULL) != 0 ||
        chroot(".") != 0 ||
        chdir("/") != 0) {
        reboot_now("switch_root failed");
    }

    int con_fd = open("/dev/console", O_RDWR | O_NOCTTY);
    if (con_fd >= 0) {
        (void)dup2(con_fd, STDIN_FILENO);
        (void)dup2(con_fd, STDOUT_FILENO);
        (void)dup2(con_fd, STDERR_FILENO);
        if (con_fd > STDERR_FILENO) close(con_fd);
    }

    argv[0] = "/sbin/init";
    execv("/sbin/init", argv);
    reboot_now("execv /sbin/init failed");
    return 1;
}
