/* What apps ask of gizlet-power (lease.h). */
#include "lease.h"

#include <stdio.h>

static int failures;

static void check(int ok, const char *what) {
    if (!ok) {
        fprintf(stderr, "FAIL: %s\n", what);
        failures++;
    }
}

int main(void) {
    check(lease_parse("awake\n") == REQUEST_AWAKE, "awake");
    check(lease_parse("screen off\r\n") == REQUEST_SCREEN_OFF, "screen off with CRLF");
    check(lease_parse("  screen on ") == REQUEST_SCREEN_ON, "screen on with blanks");
    check(lease_parse("release") == REQUEST_RELEASE, "release");
    check(lease_parse("sleep\n") == REQUEST_SLEEP, "sleep");
    check(lease_parse("screen") == REQUEST_UNKNOWN, "a prefix");
    check(lease_parse("awakeness") == REQUEST_UNKNOWN, "a longer word");
    check(lease_parse("") == REQUEST_UNKNOWN, "empty");

    enum lease l = LEASE_NONE;
    l = lease_apply(l, REQUEST_AWAKE);
    check(l == LEASE_AWAKE && lease_keeps_awake(l) && !lease_blanks(l), "awake holds the idle timer");
    check(!lease_takes_power_key(l), "awake leaves the power key to sleep");
    l = lease_apply(l, REQUEST_SCREEN_OFF);
    check(l == LEASE_DARK && lease_blanks(l) && lease_takes_power_key(l), "screen off blanks and takes the key");
    l = lease_apply(l, REQUEST_SLEEP);
    check(l == LEASE_DARK, "sleep keeps the lease");
    l = lease_apply(l, REQUEST_UNKNOWN);
    check(l == LEASE_DARK, "an unknown line keeps the lease");
    l = lease_apply(l, REQUEST_SCREEN_ON);
    check(l == LEASE_LIT && !lease_blanks(l) && lease_takes_power_key(l), "screen on lights and keeps the key");
    l = lease_apply(l, REQUEST_AWAKE);
    check(l == LEASE_AWAKE && !lease_takes_power_key(l), "awake gives the key back");
    l = lease_apply(l, REQUEST_RELEASE);
    check(l == LEASE_NONE && !lease_keeps_awake(l), "release");

    check(lease_combine(LEASE_AWAKE, LEASE_DARK) == LEASE_DARK, "the darkest lease wins");
    check(lease_combine(LEASE_NONE, LEASE_AWAKE) == LEASE_AWAKE, "any lease holds");
    check(lease_combine(LEASE_NONE, LEASE_NONE) == LEASE_NONE, "no lease");

    check(lease_battery_low(0, 3), "3 % on battery");
    check(!lease_battery_low(0, 4), "4 % on battery");
    check(!lease_battery_low(1, 1), "charging");
    check(!lease_battery_low(0, -1), "unknown charge");

    if (failures) return 1;
    puts("lease_test: ok");
    return 0;
}
