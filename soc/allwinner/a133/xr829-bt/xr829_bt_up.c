// SPDX-License-Identifier: GPL-2.0
/*
 * xr829-bt-up - XRadio XR829 Bluetooth UART firmware uploader and H4 attach.
 *
 * Adapted from leow149/trimui-a133-mainline-port (tools/bt/xr829_bt_up.c).
 *
 *   xr829-bt-up [-d /dev/ttyS1] [-f fw.bin] [-a aa:bb:cc:dd:ee:ff | -M]
 *               [-p] [-q] [-g chiplabel:line | -g none] [-n]
 *               [-k rfkill-name] [-F 0|1] [-i 115200|921600|1500000]
 *               [-B 115200|1500000] [-w 0|1] [-r ms] [-t secs]
 *
 * Exit codes:
 *   0  attached (or probe succeeded, or stopped cleanly by SIGTERM/SIGINT)
 *   1  bring-up failed
 *   2  usage error
 *   3  rfkill switch got blocked (caller/systemd should restart and wait)
 */
#define _GNU_SOURCE
#include "protocol.h"

#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <linux/gpio.h>
#include <poll.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/stat.h>
#include <termios.h>
#include <time.h>
#include <unistd.h>

#define EXIT_FAIL		1
#define EXIT_USAGE		2
#define EXIT_BLOCKED		3

/* HCI UART line discipline */
#define N_HCI			15
#define HCIUARTSETPROTO		_IOW('U', 200, int)
#define HCIUARTGETDEVICE	_IOR('U', 202, int)
#define HCI_UART_H4		0

/* HCI H4 packet types and opcodes */
#define HCI_COMMAND_PKT		0x01
#define HCI_EVENT_PKT		0x04
#define HCI_EV_CMD_COMPLETE	0x0e
#define HCI_OP_RESET		0x0c03
#define HCI_OP_XR_SET_BAUD	0xfc18	/* vendor: UART baud rate */
#define HCI_OP_XR_SET_BDADDR	0xfc0a	/* vendor: Bluetooth device address */
#define HCI_CMD_MAX_PARAMS	16

#define DEFAULT_TIMEOUT_S	40
#define FALLBACK_BDADDR		"02:00:00:aa:bb:01"

static int tty_fd = -1;
static int verbose = 1;

static const char *rfkill_name = "rfkill-xr829-bt";
static char rfkill_dir[300];
static char rfkill_state_path[320];
static volatile sig_atomic_t in_pulse;
static volatile sig_atomic_t stop_requested;

static void msleep(int ms)
{
	struct timespec ts = {
		.tv_sec = ms / 1000,
		.tv_nsec = (long)(ms % 1000) * 1000000L,
	};

	while (nanosleep(&ts, &ts) < 0 && errno == EINTR) {
		if (stop_requested)
			break;
	}
}

static void hexdump(const char *tag, const uint8_t *b, int n)
{
	if (!verbose)
		return;
	fprintf(stderr, "%s [%d]:", tag, n);
	for (int i = 0; i < n && i < 32; i++)
		fprintf(stderr, " %02x", b[i]);
	fprintf(stderr, "\n");
}

static int write_file(const char *path, const char *s)
{
	int f = open(path, O_WRONLY);
	ssize_t r;

	if (f < 0) {
		perror(path);
		return -1;
	}
	r = write(f, s, strlen(s));
	close(f);
	return r < 0 ? -1 : 0;
}

static int parse_int(const char *s, int *out)
{
	char *end;
	long v;

	errno = 0;
	v = strtol(s, &end, 10);
	if (errno || end == s || *end || v < 0 || v > INT_MAX)
		return -1;
	*out = (int)v;
	return 0;
}

static int find_rfkill(void)
{
	DIR *d = opendir("/sys/class/rfkill");
	struct dirent *e;
	size_t len = strlen(rfkill_name);

	if (!d)
		return -1;
	while ((e = readdir(d))) {
		char p[300], name[64] = "";
		FILE *f;

		if (e->d_name[0] == '.')
			continue;
		snprintf(p, sizeof(p), "/sys/class/rfkill/%s/name", e->d_name);
		f = fopen(p, "r");
		if (!f)
			continue;
		if (fgets(name, sizeof(name), f) && !strncmp(name, rfkill_name, len) &&
		    (name[len] == '\n' || !name[len])) {
			snprintf(rfkill_dir, sizeof(rfkill_dir), "/sys/class/rfkill/%s",
				 e->d_name);
			fclose(f);
			closedir(d);
			return 0;
		}
		fclose(f);
	}
	closedir(d);
	return -1;
}

static int rfkill_attr(const char *attr)
{
	char p[320], v[8] = "";
	FILE *f;

	snprintf(p, sizeof(p), "%s/%s", rfkill_dir, attr);
	f = fopen(p, "r");
	if (!f)
		return -1;
	if (!fgets(v, sizeof(v), f))
		v[0] = 0;
	fclose(f);
	if (v[0] == '1')
		return 1;
	if (v[0] == '0')
		return 0;
	return -1;
}

static int rfkill_blocked(void)
{
	int soft = rfkill_attr("soft");
	int hard = rfkill_attr("hard");

	if (soft < 0 || hard < 0)
		return -1;
	return soft || hard;
}

static int bt_wake_request(const char *spec)
{
	char label[GPIO_MAX_NAME_SIZE];
	const char *colon = strrchr(spec, ':');
	unsigned int line;

	if (!colon || colon == spec || (size_t)(colon - spec) >= sizeof(label) ||
	    sscanf(colon + 1, "%u", &line) != 1) {
		fprintf(stderr, "bad -g %s (want chiplabel:line)\n", spec);
		return -1;
	}
	memcpy(label, spec, (size_t)(colon - spec));
	label[colon - spec] = 0;

	for (int n = 0; n < 16; n++) {
		char path[32];
		struct gpiochip_info info;
		struct gpio_v2_line_request req;
		int c, r;

		snprintf(path, sizeof(path), "/dev/gpiochip%d", n);
		c = open(path, O_RDWR | O_CLOEXEC);
		if (c < 0)
			continue;
		if (ioctl(c, GPIO_GET_CHIPINFO_IOCTL, &info) || strcmp(info.label, label)) {
			close(c);
			continue;
		}
		memset(&req, 0, sizeof(req));
		req.offsets[0] = line;
		req.num_lines = 1;
		req.config.flags = GPIO_V2_LINE_FLAG_OUTPUT;
		req.config.num_attrs = 1;
		req.config.attrs[0].attr.id = GPIO_V2_LINE_ATTR_ID_OUTPUT_VALUES;
		req.config.attrs[0].attr.values = 1;
		req.config.attrs[0].mask = 1;
		snprintf(req.consumer, sizeof(req.consumer), "xr829-bt-wake");
		r = ioctl(c, GPIO_V2_GET_LINE_IOCTL, &req);
		close(c);
		if (r) {
			perror("BT_WAKE line request");
			return -1;
		}
		return req.fd;
	}
	fprintf(stderr, "no gpiochip labelled %s\n", label);
	return -1;
}

static void abort_signal(int sig)
{
	if (in_pulse) {
		int f = open(rfkill_state_path, O_WRONLY);

		if (f >= 0) {
			ssize_t ignored = write(f, "1", 1);

			(void)ignored;
			close(f);
		}
	}
	_exit(128 + sig);
}

static void resident_stop_signal(int sig)
{
	(void)sig;
	stop_requested = 1;
}

static int power_cycle(int low_ms)
{
	struct sigaction sa;

	if (rfkill_blocked())
		return -1;

	snprintf(rfkill_state_path, sizeof(rfkill_state_path), "%s/state", rfkill_dir);
	memset(&sa, 0, sizeof(sa));
	sa.sa_handler = abort_signal;
	sigaction(SIGTERM, &sa, NULL);
	sigaction(SIGINT, &sa, NULL);
	sigaction(SIGALRM, &sa, NULL);

	in_pulse = 1;
	if (write_file(rfkill_state_path, "0") < 0) {
		in_pulse = 0;
		return -1;
	}
	msleep(low_ms);
	if (write_file(rfkill_state_path, "1") < 0) {
		in_pulse = 0;
		return -1;
	}
	in_pulse = 0;
	return 0;
}

static int set_baud(speed_t sp, int crtscts)
{
	struct termios t;

	if (tcgetattr(tty_fd, &t))
		return -1;
	cfmakeraw(&t);
	t.c_cflag |= CLOCAL | CREAD;
	t.c_cflag &= ~(tcflag_t)(CSTOPB | PARENB | CRTSCTS);
	if (crtscts)
		t.c_cflag |= CRTSCTS;
	t.c_cc[VMIN] = 0;
	t.c_cc[VTIME] = 0;
	cfsetispeed(&t, sp);
	cfsetospeed(&t, sp);
	if (tcsetattr(tty_fd, TCSANOW, &t))
		return -1;
	tcflush(tty_fd, TCIOFLUSH);
	return 0;
}

static long now_ms(void)
{
	struct timespec ts;

	clock_gettime(CLOCK_MONOTONIC, &ts);
	return ts.tv_sec * 1000L + ts.tv_nsec / 1000000L;
}

static int rd(uint8_t *b, int n, int to_ms)
{
	long end = now_ms() + to_ms;
	int got = 0;

	while (got < n) {
		struct pollfd p = { .fd = tty_fd, .events = POLLIN };
		long left = end - now_ms();
		int r;

		if (left < 0)
			left = 0;
		r = poll(&p, 1, (int)left);
		if (r <= 0)
			break;
		r = (int)read(tty_fd, b + got, (size_t)(n - got));
		if (r > 0)
			got += r;
		else if (r == 0 || errno != EAGAIN)
			break;
	}
	return got;
}

static speed_t baud_speed(int rate)
{
	switch (rate) {
	case 115200:
		return B115200;
	case 921600:
		return B921600;
	case 1500000:
		return B1500000;
	default:
		return B0;
	}
}

static int wr(const void *b, int n)
{
	const uint8_t *p = b;
	int left = n;

	while (left > 0) {
		ssize_t r = write(tty_fd, p, (size_t)left);

		if (r < 0) {
			if (errno == EAGAIN) {
				msleep(1);
				continue;
			}
			return -1;
		}
		p += r;
		left -= (int)r;
	}
	tcdrain(tty_fd);
	return n;
}

static int brom_send(uint8_t cmd, const uint32_t *v, const int *nb, int na,
		     const char *what)
{
	uint8_t p[64];
	int n = xr829_brom_mkpkt(p, cmd, v, nb, na);

	if (n < 0)
		return -1;
	if (what)
		hexdump(what, p, n);
	return wr(p, n);
}

static int brom_ack(const char *what)
{
	uint8_t r[16];
	int n = rd(r, 12, 1000);
	int st;

	hexdump(what, r, n);
	st = xr829_brom_ack_status(r, n > 0 ? (size_t)n : 0);
	if (st == 1) {
		uint8_t e = 0;

		rd(&e, 1, 200);
		fprintf(stderr, "%s: error byte %02x\n", what, e);
		return -1;
	}
	return st;
}

static int brom_sync(int tries, int cycle_after)
{
	uint8_t b[2];

	for (int i = 0; i < tries; i++) {
		uint8_t c = 0x55;
		int n;

		wr(&c, 1);
		msleep(20);
		n = rd(b, 2, 0);
		if (n > 0) {
			if (verbose)
				fprintf(stderr, "sync rx %d byte(s): %02x %02x (try %d)\n",
					n, b[0], n > 1 ? b[1] : 0, i);
			if (n == 1)
				n += rd(b + 1, 1, 50);
			if (n == 2 && ((b[0] == 'O' && b[1] == 'K') ||
				       (b[0] == 'K' && b[1] == 'O')))
				return 0;
		}
		if (cycle_after && (i + 1) % cycle_after == 0) {
			fprintf(stderr, "sync: no answer after %d tries, power cycle\n", i + 1);
			if (power_cycle(500))
				return -1;
			msleep(20);
			tcflush(tty_fd, TCIOFLUSH);
		}
	}
	return -1;
}

static uint8_t *load_firmware(const char *path, long *size)
{
	FILE *f = fopen(path, "rb");
	uint8_t *img;
	long sz = -1;

	if (!f) {
		perror(path);
		return NULL;
	}
	if (!fseek(f, 0, SEEK_END))
		sz = ftell(f);
	if (sz <= 0 || sz > XR829_BROM_MAX_IMAGE) {
		fprintf(stderr, "%s: bad size %ld\n", path, sz);
		fclose(f);
		return NULL;
	}
	rewind(f);
	img = malloc((size_t)sz);
	if (!img) {
		perror("malloc");
		fclose(f);
		return NULL;
	}
	if (fread(img, 1, (size_t)sz, f) != (size_t)sz) {
		perror(path);
		free(img);
		fclose(f);
		return NULL;
	}
	fclose(f);
	*size = sz;
	return img;
}

static int brom_upload(const char *fw)
{
	uint32_t v[3];
	int nb[3] = { 4, 4, 2 };
	uint8_t *img;
	long sz;
	int saved_verbose = verbose;

	img = load_firmware(fw, &sz);
	if (!img)
		return -1;

	fprintf(stderr, "uploading %s (%ld bytes)\n", fw, sz);
	for (long off = 0; off < sz; off += XR829_BROM_CHUNK_SIZE) {
		int len = (sz - off > XR829_BROM_CHUNK_SIZE)
			? XR829_BROM_CHUNK_SIZE
			: (int)(sz - off);

		v[0] = (uint32_t)off;
		v[1] = (uint32_t)len;
		v[2] = xr829_csum_native(img + off, (size_t)len);
		if (brom_send(XR829_BROM_CMD_WRITE_CHUNK, v, nb, 3, NULL) < 0 ||
		    brom_ack(off ? "chunk hdr ack" : "chunk0 hdr ack")) {
			fprintf(stderr, "chunk header failed at %ld\n", off);
			verbose = saved_verbose;
			free(img);
			return -1;
		}
		if (wr(img + off, len) < 0 ||
		    brom_ack(off ? "chunk data ack" : "chunk0 data ack")) {
			fprintf(stderr, "chunk data failed at %ld\n", off);
			verbose = saved_verbose;
			free(img);
			return -1;
		}
		if (off > 2048)
			verbose = 0;
	}
	verbose = saved_verbose;
	free(img);
	fprintf(stderr, "firmware upload complete\n");
	return 0;
}

static int brom_set_fast_uart(void)
{
	uint32_t v[1] = { XR829_BROM_UART_MODE | XR829_BROM_FAST_BAUD };
	int nb[1] = { 4 };

	if (brom_send(XR829_BROM_CMD_SET_UART, v, nb, 1, "SET_UART") < 0 ||
	    brom_ack("SET_UART ack"))
		return -1;
	msleep(5);
	if (set_baud(B1500000, 0)) {
		perror("termios 1.5M");
		return -1;
	}
	if (brom_sync(200, 0)) {
		fprintf(stderr, "BROM sync @1.5M failed\n");
		return -1;
	}
	return 0;
}

static int brom_set_pc(void)
{
	uint32_t v[1] = { 0 };
	int nb[1] = { 4 };

	if (brom_send(XR829_BROM_CMD_SET_PC, v, nb, 1, NULL) < 0)
		return -1;
	return brom_ack("SET_PC ack");
}

static int hci_cmd(uint16_t opcode, const uint8_t *params, int plen, const char *what)
{
	uint8_t cmd[4 + HCI_CMD_MAX_PARAMS];
	uint8_t r[64];
	int got;

	cmd[0] = HCI_COMMAND_PKT;
	cmd[1] = (uint8_t)(opcode & 0xffU);
	cmd[2] = (uint8_t)(opcode >> 8);
	cmd[3] = (uint8_t)plen;
	if (plen)
		memcpy(cmd + 4, params, (size_t)plen);
	if (wr(cmd, 4 + plen) < 0)
		return -1;

	got = rd(r, 7, 1000);
	if (got >= 7) {
		int len = r[2];

		if (len > 4)
			rd(r + 7, len - 4 > 50 ? 50 : len - 4, 200);
	}
	hexdump(what, r, got);
	return (got >= 7 && r[0] == HCI_EVENT_PKT && r[1] == HCI_EV_CMD_COMPLETE &&
		r[4] == cmd[1] && r[5] == cmd[2] && r[6] == 0) ? 0 : -1;
}

static int load_wlan_derived_bdaddr(uint8_t bd_le[6])
{
	FILE *f = fopen("/sys/class/net/wlan0/address", "r");
	char buf[32] = "";

	if (f) {
		if (fgets(buf, sizeof(buf), f) &&
		    xr829_derive_bdaddr_from_wlan_mac(buf, bd_le) == 0) {
			fclose(f);
			return 0;
		}
		fclose(f);
	}
	return xr829_parse_bdaddr(FALLBACK_BDADDR, bd_le);
}

struct opts {
	const char *dev;
	const char *fw;
	const char *wake_gpio;
	uint8_t bdaddr[6];
	int have_bdaddr;
	int auto_bdaddr;
	int probe;
	int nofork;
	int flow;
	int post_baud;
	int wake;
	int reset_low_ms;
	int rom_baud;
	int timeout_s;
};

static int parse_args(int argc, char **argv, struct opts *o)
{
	int c;

	while ((c = getopt(argc, argv, "d:f:a:Mpqw:r:i:F:B:g:nk:t:")) != -1) {
		switch (c) {
		case 'd':
			o->dev = optarg;
			break;
		case 'f':
			o->fw = optarg;
			break;
		case 'p':
			o->probe = 1;
			break;
		case 'q':
			verbose = 0;
			break;
		case 'F':
			if (parse_int(optarg, &o->flow))
				goto bad_value;
			break;
		case 'B':
			if (parse_int(optarg, &o->post_baud) ||
			    (o->post_baud != 115200 && o->post_baud != 1500000))
				goto bad_value;
			break;
		case 'w':
			if (parse_int(optarg, &o->wake))
				goto bad_value;
			break;
		case 'r':
			if (parse_int(optarg, &o->reset_low_ms))
				goto bad_value;
			break;
		case 'i':
			if (parse_int(optarg, &o->rom_baud) || baud_speed(o->rom_baud) == B0)
				goto bad_value;
			break;
		case 'k':
			rfkill_name = optarg;
			break;
		case 'g':
			o->wake_gpio = optarg;
			break;
		case 'n':
			o->nofork = 1;
			break;
		case 't':
			if (parse_int(optarg, &o->timeout_s) || o->timeout_s <= 0)
				goto bad_value;
			break;
		case 'a':
			if (xr829_parse_bdaddr(optarg, o->bdaddr))
				goto bad_value;
			o->have_bdaddr = 1;
			o->auto_bdaddr = 0;
			break;
		case 'M':
			o->auto_bdaddr = 1;
			o->have_bdaddr = 0;
			break;
		default:
			return -1;
		}
	}
	return 0;

bad_value:
	fprintf(stderr, "bad value for -%c: %s\n", c, optarg);
	return -1;
}

static int wait_for_unblock(void)
{
	if (rfkill_blocked() > 0) {
		fprintf(stderr, "%s is blocked, waiting\n", rfkill_name);
		while (!stop_requested && rfkill_blocked() > 0)
			sleep(2);
	}
	if (stop_requested)
		return 0;
	if (rfkill_blocked() < 0) {
		fprintf(stderr, "%s is gone\n", rfkill_name);
		return -1;
	}
	return 0;
}

static int brom_start(const struct opts *o)
{
	uint8_t u[64];
	int k;

	k = rd(u, 64, 150);
	if (verbose) {
		fprintf(stderr, "unsolicited rx after reset: %d bytes\n", k);
		hexdump("unsol", u, k);
	}

	if (brom_sync(o->probe ? 100 : 200, 16)) {
		fprintf(stderr, "BROM sync @%d failed\n", o->rom_baud);
		return -1;
	}
	fprintf(stderr, "BROM answered OK\n");
	return 0;
}

static int hci_bringup(const struct opts *o)
{
	static const uint8_t baud[] = { 0x60, 0xe3, 0x16, 0x00 }; /* 1500000, LE */
	uint8_t addr[9] = { 2, 0, 6 };
	int okr = 0;

	msleep(300); /* firmware boot time: a reset sent too early is lost */
	if (set_baud(o->post_baud == 1500000 ? B1500000 : B115200, o->flow) < 0) {
		perror("termios");
		return -1;
	}
	msleep(10);

	for (int t = 0; t < 3 && !okr; t++) {
		if (t)
			fprintf(stderr, "HCI reset retry\n");
		okr = !hci_cmd(HCI_OP_RESET, NULL, 0, "HCI reset");
	}
	if (!okr) {
		fprintf(stderr, "HCI reset failed\n");
		return -1;
	}
	if (hci_cmd(HCI_OP_XR_SET_BAUD, baud, sizeof(baud), "vendor baud"))
		fprintf(stderr, "warning: vendor baud command failed\n");
	if (set_baud(B1500000, o->flow) < 0) {
		perror("termios 1.5M");
		return -1;
	}
	msleep(100);
	if (o->have_bdaddr) {
		char bd_str[18];

		memcpy(addr + 3, o->bdaddr, 6);
		xr829_format_bdaddr_le(o->bdaddr, bd_str);
		fprintf(stderr, "setting BD_ADDR %s\n", bd_str);
		if (hci_cmd(HCI_OP_XR_SET_BDADDR, addr, sizeof(addr), "set bdaddr"))
			fprintf(stderr, "warning: set bdaddr failed\n");
	}
	if (hci_cmd(HCI_OP_RESET, NULL, 0, "HCI reset 2")) {
		fprintf(stderr, "HCI reset 2 failed\n");
		return -1;
	}
	return 0;
}

static int attach_h4(int *hci)
{
	int ld = N_HCI;
	int proto = HCI_UART_H4;
	int fl = fcntl(tty_fd, F_GETFL);

	int dev_id;

	if (fl >= 0)
		fcntl(tty_fd, F_SETFL, fl & ~O_NONBLOCK);
	if (ioctl(tty_fd, TIOCSETD, &ld) < 0) {
		perror("TIOCSETD");
		return -1;
	}
	if (ioctl(tty_fd, HCIUARTSETPROTO, (long)proto) < 0) {
		perror("HCIUARTSETPROTO");
		return -1;
	}
	/* HCIUARTGETDEVICE returns the registered hci index, not an out-param. */
	dev_id = ioctl(tty_fd, HCIUARTGETDEVICE);
	if (dev_id < 0) {
		perror("HCIUARTGETDEVICE");
		return -1;
	}
	*hci = dev_id;
	fprintf(stderr, "attached XR829 as H4 (hci%d)\n", *hci);
	return 0;
}

static int stay_resident(int hci)
{
	struct sigaction sa;

	memset(&sa, 0, sizeof(sa));
	sa.sa_handler = resident_stop_signal;
	sigaction(SIGTERM, &sa, NULL);
	sigaction(SIGINT, &sa, NULL);

	while (!stop_requested) {
		char p[64];
		int blocked;

		sleep(1);
		if (stop_requested)
			break;
		blocked = rfkill_blocked();
		if (blocked > 0) {
			fprintf(stderr, "controller blocked, detaching\n");
			return EXIT_BLOCKED;
		}
		snprintf(p, sizeof(p), "/sys/class/bluetooth/hci%d", hci);
		if (blocked < 0 || access(p, F_OK) != 0) {
			fprintf(stderr, "controller gone, exiting\n");
			return EXIT_FAIL;
		}
	}
	return 0;
}

int main(int argc, char **argv)
{
	struct opts o = {
		.dev = "/dev/ttyS1",
		.fw = "/usr/lib/firmware/xr829/fw_xr829_bt.bin",
		.wake_gpio = "7022000.pinctrl:4",
		.post_baud = 115200,
		.wake = 1,
		.reset_low_ms = 20,
		.rom_baud = 115200,
		.timeout_s = DEFAULT_TIMEOUT_S,
	};
	struct sigaction sa;
	int wake_fd = -1;
	int hci = -1;
	int rc;

	if (parse_args(argc, argv, &o))
		return EXIT_USAGE;

	if (o.auto_bdaddr && load_wlan_derived_bdaddr(o.bdaddr) == 0)
		o.have_bdaddr = 1;

	memset(&sa, 0, sizeof(sa));
	sa.sa_handler = resident_stop_signal;
	sigaction(SIGTERM, &sa, NULL);
	sigaction(SIGINT, &sa, NULL);

	if (find_rfkill()) {
		fprintf(stderr, "no rfkill named %s\n", rfkill_name);
		return EXIT_FAIL;
	}
	if (o.probe) {
		int blocked = rfkill_blocked();

		if (blocked > 0)
			return EXIT_BLOCKED;
		if (blocked < 0)
			return EXIT_FAIL;
	}
	if (wait_for_unblock())
		return EXIT_FAIL;
	if (stop_requested)
		return 0;

	alarm((unsigned int)o.timeout_s);
	tty_fd = open(o.dev, O_RDWR | O_NOCTTY | O_NONBLOCK);
	if (tty_fd < 0) {
		perror(o.dev);
		return EXIT_FAIL;
	}
	if (set_baud(baud_speed(o.rom_baud), 0)) {
		perror("termios");
		close(tty_fd);
		return EXIT_FAIL;
	}

	if (o.wake && strcmp(o.wake_gpio, "none")) {
		wake_fd = bt_wake_request(o.wake_gpio);
		if (wake_fd < 0)
			fprintf(stderr, "warning: BT_WAKE not driven\n");
	}
	if (stop_requested) {
		rc = 0;
		goto out;
	}
	if (power_cycle(o.reset_low_ms)) {
		int blocked = rfkill_blocked();

		fprintf(stderr, "%s reset pulse failed (blocked=%d)\n",
			rfkill_name, blocked);
		rc = blocked > 0 ? EXIT_BLOCKED : EXIT_FAIL;
		goto out;
	}

	if (brom_start(&o)) {
		rc = EXIT_FAIL;
		goto out;
	}
	if (o.probe) {
		rc = 0;
		goto out;
	}

	if (brom_set_fast_uart() || brom_upload(o.fw) || brom_set_pc()) {
		rc = EXIT_FAIL;
		goto out;
	}
	if (hci_bringup(&o) || attach_h4(&hci)) {
		rc = EXIT_FAIL;
		goto out;
	}
	alarm(0);

	if (!o.nofork) {
		pid_t pid = fork();

		if (pid < 0) {
			perror("fork");
			rc = EXIT_FAIL;
			goto out;
		}
		if (pid > 0)
			return 0;
		setsid();
		int nul = open("/dev/null", O_RDWR);

		if (nul >= 0) {
			dup2(nul, 0);
			dup2(nul, 1);
			dup2(nul, 2);
			if (nul > 2)
				close(nul);
		}
	}

	rc = stay_resident(hci);
out:
	if (wake_fd >= 0)
		close(wake_fd);
	if (tty_fd >= 0)
		close(tty_fd);
	return rc;
}
