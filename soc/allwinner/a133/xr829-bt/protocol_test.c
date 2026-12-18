// SPDX-License-Identifier: GPL-2.0
#include "protocol.h"

#include <assert.h>
#include <stdio.h>
#include <string.h>

static void test_brom_known_vectors(void)
{
	uint8_t out[64];
	int n;

	/* Reference SET_PC(0) vector verified against real XR829 boot ROM. */
	const uint8_t expect_set_pc[] = {
		0x42, 0x52, 0x4f, 0x4d, 0x04, 0x00, 0x60, 0x52,
		0x00, 0x00, 0x00, 0x05, 0x13, 0x00, 0x00, 0x00, 0x00,
	};
	uint32_t v_pc[] = { 0 };
	int nb_pc[] = { 4 };

	n = xr829_brom_mkpkt(out, XR829_BROM_CMD_SET_PC, v_pc, nb_pc, 1);
	assert(n == (int)sizeof(expect_set_pc));
	assert(memcmp(out, expect_set_pc, sizeof(expect_set_pc)) == 0);

	/* Reference SET_UART(1500000) vector verified against real XR829 boot ROM. */
	const uint8_t expect_set_uart[] = {
		0x42, 0x52, 0x4f, 0x4d, 0x04, 0x00, 0xe9, 0x6f,
		0x00, 0x00, 0x00, 0x05, 0x10, 0x03, 0x16, 0xe3, 0x60,
	};
	uint32_t v_uart[] = { XR829_BROM_UART_MODE | XR829_BROM_FAST_BAUD };
	int nb_uart[] = { 4 };

	n = xr829_brom_mkpkt(out, XR829_BROM_CMD_SET_UART, v_uart, nb_uart, 1);
	assert(n == (int)sizeof(expect_set_uart));
	assert(memcmp(out, expect_set_uart, sizeof(expect_set_uart)) == 0);

	/* SEQWR header packet: 1-byte cmd + 4-byte off + 4-byte len + 2-byte csum. */
	const uint8_t chunk[8] = { 0, 1, 2, 3, 4, 5, 6, 7 };
	uint16_t dcsum = xr829_csum_native(chunk, sizeof(chunk));
	uint32_t v_wr[3] = { 0x00000400U, sizeof(chunk), dcsum };
	int nb_wr[3] = { 4, 4, 2 };

	assert(dcsum == (uint16_t)(~(0x0100U + 0x0302U + 0x0504U + 0x0706U) & 0xffffU));
	n = xr829_brom_mkpkt(out, XR829_BROM_CMD_WRITE_CHUNK, v_wr, nb_wr, 3);
	assert(n == 12 + 11);
	assert(memcmp(out, "BROM", 4) == 0);
	assert(out[11] == 11);
	assert(out[12] == XR829_BROM_CMD_WRITE_CHUNK);
	/* Big-endian offset 0x00000400 */
	assert(out[13] == 0x00 && out[14] == 0x00 && out[15] == 0x04 && out[16] == 0x00);
	/* Big-endian length 8 */
	assert(out[17] == 0x00 && out[18] == 0x00 && out[19] == 0x00 && out[20] == 0x08);
	/* Big-endian data checksum */
	assert(out[21] == (uint8_t)(dcsum >> 8) && out[22] == (uint8_t)(dcsum & 0xff));
}

static void test_csum_odd_length(void)
{
	const uint8_t odd[3] = { 0x12, 0x34, 0x56 };
	uint16_t expected = (uint16_t)(~(0x3412U + 0x0056U) & 0xffffU);

	assert(xr829_csum_native(odd, sizeof(odd)) == expected);
}

static void test_brom_ack_status(void)
{
	const uint8_t ok[12] = { 'B', 'R', 'O', 'M', 0x06, 0, 0, 0, 0, 0, 0, 0 };
	const uint8_t err[12] = { 'B', 'R', 'O', 'M', 0x07, 0, 0, 0, 0, 0, 0, 0 };
	const uint8_t no_ack[12] = { 'B', 'R', 'O', 'M', 0x04, 0, 0, 0, 0, 0, 0, 0 };
	const uint8_t bad_magic[12] = { 'X', 'R', 'O', 'M', 0x06, 0, 0, 0, 0, 0, 0, 0 };

	assert(xr829_brom_ack_status(ok, sizeof(ok)) == 0);
	assert(xr829_brom_ack_status(err, sizeof(err)) == 1);
	assert(xr829_brom_ack_status(no_ack, sizeof(no_ack)) == -1);
	assert(xr829_brom_ack_status(bad_magic, sizeof(bad_magic)) == -1);
	assert(xr829_brom_ack_status(ok, 11) == -1);
}

static void test_bdaddr_parsing_and_derivation(void)
{
	uint8_t bd[6];
	char formatted[18];

	assert(xr829_parse_bdaddr("02:11:22:aa:bb:cc", bd) == 0);
	/* Wire order is little endian */
	assert(bd[0] == 0xcc && bd[1] == 0xbb && bd[2] == 0xaa &&
	       bd[3] == 0x22 && bd[4] == 0x11 && bd[5] == 0x02);
	xr829_format_bdaddr_le(bd, formatted);
	assert(strcmp(formatted, "02:11:22:aa:bb:cc") == 0);

	/* Trailing newline from sysfs is accepted. */
	assert(xr829_parse_bdaddr("02:11:22:AA:BB:CC\n", bd) == 0);
	assert(bd[0] == 0xcc && bd[5] == 0x02);

	/* Malformed inputs are rejected. */
	assert(xr829_parse_bdaddr(NULL, bd) == -1);
	assert(xr829_parse_bdaddr("02:11:22:aa:bb", bd) == -1);
	assert(xr829_parse_bdaddr("02:11:22:aa:bb:cc:dd", bd) == -1);
	assert(xr829_parse_bdaddr("-1:11:22:aa:bb:cc", bd) == -1);
	assert(xr829_parse_bdaddr("02-11-22-aa-bb-cc", bd) == -1);
	assert(xr829_parse_bdaddr("02:11:22:aa:bb:gg", bd) == -1);

	/* WLAN MAC -> locally-administered unicast BT MAC (+2 mod 256). */
	assert(xr829_derive_bdaddr_from_wlan_mac("02:81:c3:44:55:10\n", bd) == 0);
	xr829_format_bdaddr_le(bd, formatted);
	assert(strcmp(formatted, "02:81:c3:44:55:12") == 0);

	/* Wraparound at 0xfe -> 0x00 and 0xff -> 0x01; normalize first octet. */
	assert(xr829_derive_bdaddr_from_wlan_mac("00:11:22:33:44:fe", bd) == 0);
	xr829_format_bdaddr_le(bd, formatted);
	assert(strcmp(formatted, "02:11:22:33:44:00") == 0);

	assert(xr829_derive_bdaddr_from_wlan_mac("01:11:22:33:44:ff", bd) == 0);
	xr829_format_bdaddr_le(bd, formatted);
	assert(strcmp(formatted, "02:11:22:33:44:01") == 0);
}

int main(void)
{
	test_brom_known_vectors();
	test_csum_odd_length();
	test_brom_ack_status();
	test_bdaddr_parsing_and_derivation();
	puts("xr829-bt protocol tests passed");
	return 0;
}
