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
    check(lease_parse("inhibit-sleep\n") == REQUEST_INHIBIT_SLEEP, "inhibit-sleep");
    check(lease_parse("  inhibit-sleep \r\n") == REQUEST_INHIBIT_SLEEP, "inhibit-sleep with whitespace");
    check(lease_parse("inhibit") == REQUEST_UNKNOWN, "inhibit prefix");
    check(lease_parse("awake\n") == REQUEST_AWAKE, "awake");
    check(lease_parse("screen off\r\n") == REQUEST_SCREEN_OFF, "screen off with CRLF");
    check(lease_parse("  screen on ") == REQUEST_SCREEN_ON, "screen on with blanks");
    check(lease_parse("release") == REQUEST_RELEASE, "release");
    check(lease_parse("sleep\n") == REQUEST_SLEEP, "sleep");
    check(lease_parse("screen") == REQUEST_UNKNOWN, "a prefix");
    check(lease_parse("awakeness") == REQUEST_UNKNOWN, "a longer word");
    check(lease_parse("") == REQUEST_UNKNOWN, "empty");

    enum lease l = LEASE_NONE;
    l = lease_apply(l, REQUEST_INHIBIT_SLEEP);
    check(l == LEASE_INHIBIT_SLEEP && !lease_keeps_screen_on(l) && lease_inhibits_deep_sleep(l) && !lease_blanks(l),
          "inhibit-sleep allows screen-off while inhibiting automatic deep sleep");
    check(!lease_takes_power_key(l), "inhibit-sleep leaves the power key to sleep");
    check(lease_blocks_auto_sleep(l, 0, 0), "inhibit-sleep blocks automatic deep sleep");
    check(!lease_blocks_auto_sleep(l, 0, 1), "battery low overrides inhibit-sleep");
    check(!lease_blocks_manual_sleep(0, 0), "inhibit-sleep never blocks manual sleep");
    check(lease_blocks_manual_sleep(1, 0), "playing keeps lock-screen playback on manual sleep");
    check(!lease_blocks_manual_sleep(1, 1), "battery low overrides playing on manual sleep");
    l = lease_apply(l, REQUEST_AWAKE);
    check(l == LEASE_AWAKE && lease_keeps_screen_on(l) && lease_inhibits_deep_sleep(l) && !lease_blanks(l), "awake holds the idle timer");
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
    check(l == LEASE_NONE && !lease_keeps_screen_on(l) && !lease_inhibits_deep_sleep(l), "release");

    check(lease_combine(LEASE_NONE, LEASE_INHIBIT_SLEEP) == LEASE_INHIBIT_SLEEP, "inhibit-sleep beats none");
    check(lease_combine(LEASE_INHIBIT_SLEEP, LEASE_AWAKE) == LEASE_AWAKE, "awake beats inhibit-sleep");
    check(lease_combine(LEASE_AWAKE, LEASE_DARK) == LEASE_DARK, "the darkest lease wins");
    check(lease_combine(LEASE_NONE, LEASE_AWAKE) == LEASE_AWAKE, "any lease holds");
    check(lease_combine(LEASE_NONE, LEASE_NONE) == LEASE_NONE, "no lease");

    check(lease_battery_low(0, 3), "3 % on battery");
    check(!lease_battery_low(0, 4), "4 % on battery");
    check(!lease_battery_low(1, 1), "charging");
    check(!lease_battery_low(0, -1), "unknown charge");

    check(lease_parse("playing\n") == REQUEST_PLAYING, "playing");
    check(lease_parse("not playing") == REQUEST_NOT_PLAYING, "not playing");
    check(lease_parse("playing loud") == REQUEST_UNKNOWN, "playing with more words");
    check(lease_parse("watch-screen\n") == REQUEST_WATCH_SCREEN, "watch-screen");
    check(lease_apply(LEASE_AWAKE, REQUEST_WATCH_SCREEN) == LEASE_AWAKE, "watch-screen leaves the lease");
    check(lease_playing_apply(1, REQUEST_WATCH_SCREEN) == 1, "watch-screen leaves playing");
    int playing = 0;
    playing = lease_playing_apply(playing, REQUEST_PLAYING);
    check(playing, "playing sets the flag");
    check(lease_apply(LEASE_AWAKE, REQUEST_PLAYING) == LEASE_AWAKE, "playing leaves the lease");
    check(lease_playing_apply(playing, REQUEST_AWAKE), "a lease word leaves the flag");
    check(!lease_playing_apply(playing, REQUEST_NOT_PLAYING), "not playing clears it");
    check(!lease_playing_apply(playing, REQUEST_RELEASE), "release clears it");

    unsigned char keys[96] = {0};
    check(!lease_volume_only(keys, sizeof keys), "no keys");
    keys[114 / 8] |= 1u << (114 % 8);
    keys[115 / 8] |= 1u << (115 % 8);
    check(lease_volume_only(keys, sizeof keys), "volume down and up");
    keys[116 / 8] |= 1u << (116 % 8);
    check(!lease_volume_only(keys, sizeof keys), "with the power key");

    check(lease_request_allowed(REQUEST_SLEEP, 1), "root may request sleep");
    check(!lease_request_allowed(REQUEST_SLEEP, 0), "non-root may not request sleep");
    check(lease_request_allowed(REQUEST_INHIBIT_SLEEP, 0), "non-root may hold inhibit-sleep lease");
    check(lease_request_allowed(REQUEST_AWAKE, 0), "non-root may hold awake lease");
    check(lease_request_allowed(REQUEST_SCREEN_OFF, 0), "non-root may blank screen");
    check(lease_request_allowed(REQUEST_PLAYING, 0), "non-root may send playing");
    check(lease_request_allowed(REQUEST_WATCH_SCREEN, 0), "non-root may watch screen");

    check(lease_inhibit_wait_ms(100000, 0, 60000, 0, 2000) == 2000, "no grace or ota retry keeps max_wait");
    check(lease_inhibit_wait_ms(159500, 100000, 60000, 0, 2000) == 500, "active grace bounds wait");
    check(lease_inhibit_wait_ms(160500, 100000, 60000, 0, 2000) == 0, "expired grace without ota retry wakes immediately");
    check(lease_inhibit_wait_ms(160500, 100000, 60000, 162500, 2000) == 2000, "expired grace does not busy-loop during ota retry");
    check(lease_inhibit_wait_ms(161700, 100000, 60000, 162500, 2000) == 800, "ota retry remaining bounds wait");
    check(lease_inhibit_wait_ms(163000, 100000, 60000, 162500, 2000) == 0, "elapsed ota retry wakes immediately");

    if (failures) return 1;
    puts("lease_test: ok");
    return 0;
}
