/*
 * Host unit tests for the shared power-supply sysfs scanner (battery.h).
 */
#define _GNU_SOURCE
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

#include "battery.h"

static int failures;

#define CHECK(cond)                                                                                                    \
    do {                                                                                                               \
        if (!(cond)) {                                                                                                 \
            fprintf(stderr, "%s:%d: %s\n", __FILE__, __LINE__, #cond);                                                 \
            failures++;                                                                                                \
        }                                                                                                              \
    } while (0)

static void write_file(const char *dir, const char *name, const char *content) {
    char path[512];
    snprintf(path, sizeof path, "%s/%s", dir, name);
    FILE *f = fopen(path, "w");
    CHECK(f != NULL);
    if (!f) return;
    fputs(content, f);
    fclose(f);
}

static void mk_supply(const char *root, const char *name, char *out, size_t cap) {
    snprintf(out, cap, "%s/%s", root, name);
    CHECK(mkdir(out, 0755) == 0);
}

static void rm_tree(const char *path) {
    DIR *d = opendir(path);
    if (!d) return;
    struct dirent *e;
    while ((e = readdir(d)) != NULL) {
        if (!strcmp(e->d_name, ".") || !strcmp(e->d_name, "..")) continue;
        char child[512];
        snprintf(child, sizeof child, "%s/%s", path, e->d_name);
        struct stat st;
        if (lstat(child, &st) == 0 && S_ISDIR(st.st_mode))
            rm_tree(child);
        else
            unlink(child);
    }
    closedir(d);
    rmdir(path);
}

static void make_tmpdir(char *tmpl) {
    const char *base = getenv("TEST_TMPDIR");
    if (!base || !*base) base = "/tmp";
    snprintf(tmpl, 256, "%s/battery-test-XXXXXX", base);
    CHECK(mkdtemp(tmpl) != NULL);
}

static void test_empty_and_missing(void) {
    struct power_state ps;
    read_power_state_from("/nonexistent-gizlet-power-supply", 0, &ps);
    CHECK(ps.external == 0);
    CHECK(ps.battery_present == 0);
    CHECK(ps.percent == -1);
    CHECK(ps.voltage_uv == -1);

    char root[256];
    make_tmpdir(root);
    read_power_state_from(root, 0, &ps);
    CHECK(ps.external == 0 && ps.battery_present == 0 && ps.percent == -1 && ps.voltage_uv == -1);
    rm_tree(root);
}

static void test_axp717_charging_and_low(void) {
    char root[256], bat[384], usb[384];
    make_tmpdir(root);
    mk_supply(root, "axp20x-battery", bat, sizeof bat);
    mk_supply(root, "axp20x-usb", usb, sizeof usb);

    write_file(usb, "type", "USB\n");
    write_file(usb, "online", "1\n");
    write_file(bat, "type", "Battery\n");
    write_file(bat, "present", "1\n");
    write_file(bat, "status", "Charging\n");
    write_file(bat, "capacity", "42\n");
    write_file(bat, "voltage_now", "3910000\n");

    struct power_state ps;
    read_power_state_from(root, 0, &ps);
    CHECK(ps.external == 1);
    CHECK(ps.battery_present == 1);
    CHECK(ps.charging == 1);
    CHECK(ps.full == 0);
    CHECK(ps.percent == 42);
    CHECK(ps.voltage_uv == 3910000);
    CHECK(strcmp(ps.status, "Charging") == 0);

    /* Unplugged low battery with uncalibrated fuel gauge (missing capacity). */
    write_file(usb, "online", "0\n");
    write_file(bat, "status", "Discharging\n");
    char cap_path[512];
    snprintf(cap_path, sizeof cap_path, "%s/capacity", bat);
    unlink(cap_path);
    write_file(bat, "voltage_now", "3410000\n");

    read_power_state_from(root, 0, &ps);
    CHECK(ps.external == 0);
    CHECK(ps.battery_present == 1);
    CHECK(ps.charging == 0);
    CHECK(ps.percent == -1);
    CHECK(ps.voltage_uv == 3410000);

    /* Full status and GIZLET_POWER_SYSFS override. */
    write_file(usb, "online", "1\n");
    write_file(bat, "status", "Full\n");
    write_file(bat, "capacity", "100\n");
    setenv("GIZLET_POWER_SYSFS", root, 1);
    read_power_state(0, &ps);
    unsetenv("GIZLET_POWER_SYSFS");
    CHECK(ps.external == 1 && ps.battery_present == 1 && ps.full == 1 && ps.percent == 100);

    rm_tree(root);
}

static void test_rk817_not_charging_and_device_scope(void) {
    char root[256], dev_bat[384], sys_bat[384];
    make_tmpdir(root);

    /* Alphabetically earlier peripheral battery must be ignored. */
    mk_supply(root, "00-gamepad", dev_bat, sizeof dev_bat);
    write_file(dev_bat, "type", "Battery\n");
    write_file(dev_bat, "scope", "Device\n");
    write_file(dev_bat, "status", "Charging\n");
    write_file(dev_bat, "capacity", "5\n");

    mk_supply(root, "rk817-battery", sys_bat, sizeof sys_bat);
    write_file(sys_bat, "type", "Battery\n");
    write_file(sys_bat, "present", "1\n");
    write_file(sys_bat, "status", "Not charging\n");
    write_file(sys_bat, "capacity", "100\n");
    write_file(sys_bat, "capacity_level", "Full\n");
    write_file(sys_bat, "voltage_avg", "4180000\n");
    write_file(sys_bat, "voltage_now", "4100000\n");

    struct power_state ps;
    read_power_state_from(root, 0, &ps);
    CHECK(ps.external == 0);
    CHECK(ps.battery_present == 1);
    CHECK(ps.percent == 100);
    CHECK(ps.voltage_uv == 4180000); /* voltage_avg preferred over voltage_now */
    CHECK(strcmp(ps.level, "Full") == 0);

    /* With RK817 board quirk enabled, "Not charging" counts as external power. */
    read_power_state_from(root, 1, &ps);
    CHECK(ps.external == 1);
    CHECK(ps.battery_present == 1);

    /* present=0 battery is treated as absent. */
    write_file(sys_bat, "present", "0\n");
    read_power_state_from(root, 0, &ps);
    CHECK(ps.battery_present == 0);

    rm_tree(root);
}

int main(void) {
    test_empty_and_missing();
    test_axp717_charging_and_low();
    test_rk817_not_charging_and_device_scope();
    if (failures) {
        fprintf(stderr, "%d checks failed\n", failures);
        return 1;
    }
    puts("battery: all checks passed");
    return 0;
}
