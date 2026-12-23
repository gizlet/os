/*
 * Shared Linux power-supply sysfs scanner for gizlet-power and
 * gizlet-boot-guard (gizlet-splash --boot-guard).
 *
 * Reads external-power state and the system battery's capacity, level,
 * status and voltage in one pass over /sys/class/power_supply (or a custom
 * directory via read_power_state_from() / GIZLET_POWER_SYSFS for tests).
 */
#ifndef GIZLET_POWER_BATTERY_H
#define GIZLET_POWER_BATTERY_H

#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

#include "idle.h"

struct power_state {
    int external;
    int battery_present;
    int charging;
    int full;
    int percent;
    long voltage_uv;
    char status[32];
    char level[32];
};

static inline int battery_read_long(const char *dir, const char *file, long *out) {
    char path[576], buf[48];
    int npath = snprintf(path, sizeof path, "%s/%s", dir, file);
    if (npath < 0 || (size_t)npath >= sizeof path) return 0;
    int fd = open(path, O_RDONLY | O_CLOEXEC);
    if (fd < 0) return 0;
    ssize_t n = read(fd, buf, sizeof buf - 1);
    close(fd);
    if (n <= 0) return 0;
    buf[n] = 0;
    char *end = NULL;
    errno = 0;
    long v = strtol(buf, &end, 10);
    if (errno != 0 || end == buf) return 0;
    while (*end == ' ' || *end == '\t' || *end == '\r' || *end == '\n') end++;
    if (*end != '\0') return 0;
    *out = v;
    return 1;
}

static inline int battery_read_int(const char *dir, const char *file) {
    long v = 0;
    return battery_read_long(dir, file, &v) ? (int)v : -1;
}

static inline int battery_read_str(const char *dir, const char *file, char *buf, size_t size) {
    char path[576];
    int npath = snprintf(path, sizeof path, "%s/%s", dir, file);
    if (npath < 0 || (size_t)npath >= sizeof path) return 0;
    int fd = open(path, O_RDONLY | O_CLOEXEC);
    if (fd < 0) return 0;
    ssize_t n = read(fd, buf, size - 1);
    close(fd);
    if (n <= 0) return 0;
    buf[n] = 0;
    buf[strcspn(buf, "\r\n")] = 0;
    return 1;
}

/* Scans ROOT (normally "/sys/class/power_supply") in alphabetical order and
 * fills OUT with external-power status and the primary system battery state. */
static inline void read_power_state_from(const char *root, int not_charging_is_external, struct power_state *out) {
    *out = (struct power_state){.percent = -1, .voltage_uv = -1};
    if (!root || !*root) return;
    struct dirent **names = NULL;
    int n = scandir(root, &names, NULL, alphasort);
    if (n < 0) return;
    for (int i = 0; i < n; i++) {
        char dir[512], type[32], scope[32], status[32];
        if (names[i]->d_name[0] != '.') {
            int ndir = snprintf(dir, sizeof dir, "%s/%.200s", root, names[i]->d_name);
            if (ndir > 0 && (size_t)ndir < sizeof dir && battery_read_str(dir, "type", type, sizeof type)) {
                int has_scope = battery_read_str(dir, "scope", scope, sizeof scope);
                int has_status = battery_read_str(dir, "status", status, sizeof status);
                if (!out->external) {
                    out->external = idle_supply_external(type, has_scope ? scope : NULL, has_status ? status : NULL,
                                                         battery_read_int(dir, "online"), not_charging_is_external);
                }
                if (!out->battery_present && strcmp(type, "Battery") == 0 &&
                    !(has_scope && strcmp(scope, "Device") == 0)) {
                    long present_val = 1;
                    int has_present = battery_read_long(dir, "present", &present_val);
                    long cap = -1, v = -1;
                    int has_cap = battery_read_long(dir, "capacity", &cap);
                    int has_lvl = battery_read_str(dir, "capacity_level", out->level, sizeof out->level);
                    int has_vol = battery_read_long(dir, "voltage_avg", &v) ||
                                  battery_read_long(dir, "voltage_now", &v);
                    if ((!has_present || present_val != 0) && (has_cap || has_lvl || has_vol)) {
                        out->battery_present = 1;
                        out->percent = has_cap ? (int)cap : -1;
                        out->voltage_uv = has_vol ? v : -1;
                        if (has_status) {
                            snprintf(out->status, sizeof out->status, "%s", status);
                            out->charging = strcmp(status, "Charging") == 0;
                            out->full = strcmp(status, "Full") == 0;
                        }
                    } else {
                        out->level[0] = '\0';
                    }
                }
            }
        }
        free(names[i]);
    }
    free(names);
}

static inline void read_power_state(int not_charging_is_external, struct power_state *out) {
    const char *root = getenv("GIZLET_POWER_SYSFS");
    if (!root || !*root) root = "/sys/class/power_supply";
    read_power_state_from(root, not_charging_is_external, out);
}

#endif
