// SPDX-License-Identifier: GPL-2.0
/*
 * Pure protocol helpers for the XRadio XR829 Bluetooth UART boot ROM (BROM)
 * uploader and deterministic BD address derivation.
 *
 * Adapted from leow149/trimui-a133-mainline-port (tools/bt/xr829_bt_up.c).
 */
#ifndef GIZLET_XR829_BT_PROTOCOL_H
#define GIZLET_XR829_BT_PROTOCOL_H

#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>

/* BROM packet command IDs */
#define XR829_BROM_CMD_WRITE_CHUNK	0x09
#define XR829_BROM_CMD_SET_UART		0x10
#define XR829_BROM_CMD_SET_PC		0x13

/* Mode bits in SET_UART argument (8N1, matching vendor rtk_hciattach) */
#define XR829_BROM_UART_MODE		0x03000000U
#define XR829_BROM_FAST_BAUD		1500000U
#define XR829_BROM_CHUNK_SIZE		1024
#define XR829_BROM_MAX_IMAGE		(4 * 1024 * 1024)

/*
 * Checksum used by the XR829 boot ROM: one's-complement sum over 16-bit
 * little-endian words (with any trailing odd byte added as the low byte).
 */
static inline uint16_t xr829_csum_native(const uint8_t *b, size_t n)
{
	uint32_t s = 0;

	for (size_t i = 0; i + 1 < n; i += 2)
		s += (uint32_t)b[i] | ((uint32_t)b[i + 1] << 8);
	if (n & 1)
		s += b[n - 1];
	return (uint16_t)(~s & 0xffffU);
}

/*
 * Build a BROM command packet from `na` arguments of `nb[i]` bytes each.
 * Wire payload stores multi-byte integers big-endian, while the checksum is
 * computed over the header + payload with all integers in little-endian order.
 * Returns packet length (12 + payload_len), or -1 if arguments exceed buffer.
 */
static inline int xr829_brom_mkpkt(uint8_t *out, uint8_t cmd,
				   const uint32_t *v, const int *nb, int na)
{
	uint8_t pay[32];
	uint8_t nat[32];
	uint8_t h[64];
	int len = 0;
	int nlen = 0;
	uint16_t c;

	pay[len++] = cmd;
	nat[nlen++] = cmd;
	for (int i = 0; i < na; i++) {
		if (nb[i] <= 0 || nb[i] > 4 || len + nb[i] > (int)sizeof(pay))
			return -1;
		for (int k = 0; k < nb[i]; k++)
			pay[len++] = (uint8_t)(v[i] >> (8 * (nb[i] - 1 - k)));
		for (int k = 0; k < nb[i]; k++)
			nat[nlen++] = (uint8_t)(v[i] >> (8 * k));
	}

	memcpy(h, "BROM", 4);
	h[4] = 4;
	h[5] = 0;
	h[6] = 0;
	h[7] = 0;
	h[8] = (uint8_t)(len & 0xff);
	h[9] = (uint8_t)((len >> 8) & 0xff);
	h[10] = 0;
	h[11] = 0;
	memcpy(h + 12, nat, (size_t)nlen);
	c = xr829_csum_native(h, (size_t)(12 + nlen));

	memcpy(out, "BROM", 4);
	out[4] = 4;
	out[5] = 0;
	out[6] = (uint8_t)(c >> 8);
	out[7] = (uint8_t)(c & 0xff);
	out[8] = 0;
	out[9] = 0;
	out[10] = (uint8_t)((len >> 8) & 0xff);
	out[11] = (uint8_t)(len & 0xff);
	memcpy(out + 12, pay, (size_t)len);
	return 12 + len;
}

/*
 * Classify a 12-byte BROM response header:
 *   0  valid ack
 *   1  BROM error frame (flags bit 0 set; caller should read 1-byte error code)
 *  -1  malformed / short / missing ack bit
 */
static inline int xr829_brom_ack_status(const uint8_t *r, size_t n)
{
	if (n != 12 || memcmp(r, "BROM", 4) != 0)
		return -1;
	if (r[4] & 1)
		return 1;
	if (!(r[4] & 2))
		return -1;
	return 0;
}

static inline int xr829_hex_nibble(char c)
{
	if (c >= '0' && c <= '9')
		return c - '0';
	if (c >= 'a' && c <= 'f')
		return c - 'a' + 10;
	if (c >= 'A' && c <= 'F')
		return c - 'A' + 10;
	return -1;
}

static inline int xr829_parse_mac_octets(const char *s, uint8_t octets[6])
{
	if (!s)
		return -1;
	for (int i = 0; i < 6; i++) {
		int hi = xr829_hex_nibble(s[i * 3]);
		int lo = xr829_hex_nibble(s[i * 3 + 1]);

		if (hi < 0 || lo < 0)
			return -1;
		if (i < 5 && s[i * 3 + 2] != ':')
			return -1;
		octets[i] = (uint8_t)((hi << 4) | lo);
	}
	if (s[17] != '\0' && s[17] != '\n' && s[17] != '\r')
		return -1;
	return 0;
}

/* Parse "aa:bb:cc:dd:ee:ff" into HCI little-endian wire order. */
static inline int xr829_parse_bdaddr(const char *s, uint8_t bd_le[6])
{
	uint8_t octets[6];

	if (xr829_parse_mac_octets(s, octets) != 0)
		return -1;
	for (int i = 0; i < 6; i++)
		bd_le[5 - i] = octets[i];
	return 0;
}

/*
 * Derive a stable, locally-administered unicast Bluetooth address from the
 * onboard Wi-Fi MAC: last octet + 2 (mod 256), avoiding wlan0 (+0) and the
 * xradio driver's secondary interface address (+1). Output is wire-order LE.
 */
static inline int xr829_derive_bdaddr_from_wlan_mac(const char *wlan_mac,
						    uint8_t bd_le[6])
{
	uint8_t octets[6];

	if (xr829_parse_mac_octets(wlan_mac, octets) != 0)
		return -1;
	octets[0] = (uint8_t)((octets[0] | 0x02U) & 0xfeU);
	octets[5] = (uint8_t)((octets[5] + 2U) & 0xffU);
	for (int i = 0; i < 6; i++)
		bd_le[5 - i] = octets[i];
	return 0;
}

static inline void xr829_format_bdaddr_le(const uint8_t bd_le[6], char out[18])
{
	snprintf(out, 18, "%02x:%02x:%02x:%02x:%02x:%02x",
		 bd_le[5], bd_le[4], bd_le[3], bd_le[2], bd_le[1], bd_le[0]);
}

#endif /* GIZLET_XR829_BT_PROTOCOL_H */
