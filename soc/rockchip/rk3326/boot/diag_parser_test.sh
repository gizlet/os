#!/bin/sh
set -eu

patch=$1
FIXTURE=$(mktemp -d "${TMPDIR:-/tmp}/diag-parser-test.XXXXXX")
trap 'rm -rf "$FIXTURE"' EXIT

# Extract the verbatim parser block from gizlet_diag.patch so this test
# compiles and executes the exact C code built into U-Boot.
awk '
/^\+\/\* GIZLET_CFG_PARSER_BEGIN \*\/$/ { inside = 1; next }
inside && /^\+\/\* GIZLET_CFG_PARSER_END \*\/$/ { inside = 0; found = 1; exit }
inside && /^\+/ { print substr($0, 2) }
END { if (!found) exit 1 }
' "$patch" > "$FIXTURE/parser.inc.c"

awk '
/^\+\/\* GIZLET_SELECT_PARSER_BEGIN \*\/$/ { inside = 1; next }
inside && /^\+\/\* GIZLET_SELECT_PARSER_END \*\/$/ { inside = 0; found = 1; exit }
inside && /^\+/ { print substr($0, 2) }
END { if (!found) exit 1 }
' "$patch" > "$FIXTURE/select.inc.c"

awk '
/^\+\/\* GIZLET_FREQ_PARSER_BEGIN \*\/$/ { inside = 1; next }
inside && /^\+\/\* GIZLET_FREQ_PARSER_END \*\/$/ { inside = 0; found = 1; exit }
inside && /^\+/ { print substr($0, 2) }
END { if (!found) exit 1 }
' "$patch" > "$FIXTURE/freq.inc.c"

awk '
/^\+\/\* GIZLET_BOOT_REASON_BEGIN \*\/$/ { inside = 1; next }
inside && /^\+\/\* GIZLET_BOOT_REASON_END \*\/$/ { inside = 0; found = 1; exit }
inside && /^\+/ { print substr($0, 2) }
END { if (!found) exit 1 }
' "$patch" > "$FIXTURE/boot_reason.inc.c"

if [ ! -s "$FIXTURE/parser.inc.c" ] || [ ! -s "$FIXTURE/select.inc.c" ] || [ ! -s "$FIXTURE/freq.inc.c" ] || [ ! -s "$FIXTURE/boot_reason.inc.c" ]; then
    echo "FAIL: extracted parser snippet is empty" >&2
    exit 1
fi

cat > "$FIXTURE/test.c" <<'EOF'
#define _POSIX_C_SOURCE 200809L
#include <ctype.h>
#include <stddef.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

#include "parser.inc.c"
#include "select.inc.c"
#include "freq.inc.c"
#include "boot_reason.inc.c"

static void expect_reason(const char *label, int on_src, const char *exp)
{
	const char *got = gizlet_classify_rk8xx_on_source(on_src);

	if (strcmp(got, exp) != 0) {
		fprintf(stderr, "FAIL [%s]: on_src=%d -> '%s', expected '%s'\n",
			label, on_src, got, exp);
		exit(1);
	}
}

static void expect_freq(const char *label, const char *buf, unsigned int len,
			unsigned int exp_cmin, unsigned int exp_cmax,
			unsigned int exp_csus,
			unsigned int exp_gmin, unsigned int exp_gmax,
			unsigned int exp_rmin, unsigned int exp_rmax)
{
	static const unsigned int cpu_opps[] = { 600, 816, 1008, 1200, 1296, 1416 };
	static const unsigned int gpu_opps[] = { 200, 300, 400, 480, 560, 600 };
	static const unsigned int ram_opps[] = { 328, 450, 528, 666, 768 };
	struct gizlet_freq_cfg cfg;
	unsigned int cmin = 0, cmax = 0, csus = 0, gmin = 0, gmax = 0;
	unsigned int rmin = 0, rmax = 0;

	gizlet_parse_freq_cfg(buf, len, &cfg);
	if (gizlet_resolve_freq_range(cpu_opps, 6, 1008, 1008,
				      cfg.has_cpu_min, cfg.cpu_min,
				      cfg.has_cpu_max, cfg.cpu_max,
				      &cmin, &cmax, &csus) != 0) {
		fprintf(stderr, "FAIL [%s]: cpu resolve failed\n", label);
		exit(1);
	}
	if (gizlet_resolve_freq_range(gpu_opps, 6, 480, 480,
				      cfg.has_gpu_min, cfg.gpu_min,
				      cfg.has_gpu_max, cfg.gpu_max,
				      &gmin, &gmax, NULL) != 0) {
		fprintf(stderr, "FAIL [%s]: gpu resolve failed\n", label);
		exit(1);
	}
	if (gizlet_resolve_freq_range(ram_opps, 5, 328, 328,
				      cfg.has_ram_min, cfg.ram_min,
				      cfg.has_ram_max, cfg.ram_max,
				      &rmin, &rmax, NULL) != 0) {
		fprintf(stderr, "FAIL [%s]: ram resolve failed\n", label);
		exit(1);
	}
	if (cmin != exp_cmin || cmax != exp_cmax || csus != exp_csus ||
	    gmin != exp_gmin || gmax != exp_gmax ||
	    rmin != exp_rmin || rmax != exp_rmax) {
		fprintf(stderr,
			"FAIL [%s]: got cpu=%u-%u(sus=%u) gpu=%u-%u ram=%u-%u, expected cpu=%u-%u(sus=%u) gpu=%u-%u ram=%u-%u\n",
			label, cmin, cmax, csus, gmin, gmax, rmin, rmax,
			exp_cmin, exp_cmax, exp_csus, exp_gmin, exp_gmax,
			exp_rmin, exp_rmax);
		exit(1);
	}
}

static void expect_sel(const char *label, const char *buf, unsigned int len,
		       int exp_kind, const char *exp_out)
{
	char out[80];
	int got = gizlet_parse_selection(buf, len, out, sizeof(out));

	if (got != exp_kind) {
		fprintf(stderr, "FAIL [%s]: got kind=%d ('%s'), expected %d\n",
			label, got, out, exp_kind);
		exit(1);
	}
	if (exp_out && strcmp(out, exp_out) != 0) {
		fprintf(stderr, "FAIL [%s]: got out='%s', expected '%s'\n",
			label, out, exp_out);
		exit(1);
	}
}

struct capture {
	char items[16][96];
	int count;
	int limit;
};

static int cap_can_continue(void *ctx)
{
	struct capture *c = (struct capture *)ctx;
	return c->limit < 0 || c->count < c->limit;
}

static void cap_on_dtb(const char *tok, void *ctx)
{
	struct capture *c = (struct capture *)ctx;
	if (c->count < 16) {
		snprintf(c->items[c->count], sizeof(c->items[0]), "%s", tok);
		c->count++;
	}
}

static void expect_tokens(const char *label, const char *buf, unsigned int len,
			  int limit, const char * const *expected, int exp_n)
{
	struct capture c;
	int i;

	memset(&c, 0, sizeof(c));
	c.limit = limit;
	gizlet_parse_cfg_dtbs(buf, len, cap_can_continue, cap_on_dtb, &c);

	if (c.count != exp_n) {
		fprintf(stderr, "FAIL [%s]: got %d tokens, expected %d\n",
			label, c.count, exp_n);
		for (i = 0; i < c.count; i++)
			fprintf(stderr, "  got[%d]=%s\n", i, c.items[i]);
		exit(1);
	}
	for (i = 0; i < exp_n; i++) {
		if (strcmp(c.items[i], expected[i]) != 0) {
			fprintf(stderr,
				"FAIL [%s]: tok[%d]='%s', expected '%s'\n",
				label, i, c.items[i], expected[i]);
			exit(1);
		}
	}
}

static void expect_str(const char *label, const char *s, int limit,
		       const char * const *expected, int exp_n)
{
	expect_tokens(label, s, (unsigned int)strlen(s), limit, expected, exp_n);
}

int main(void)
{
	/* Fail fast if any parser case loops instead of advancing. */
	alarm(5);

	/* Exact Codex P1 regression: semicolon command separator in boot.ini */
	{
		const char *exp[] = { "factory.dtb" };
		expect_str("semicolon-cmd-list",
			   "setenv fdtfile factory.dtb; boot",
			   -1, exp, 1);
	}

	/* Leading, repeated, and trailing semicolons */
	{
		const char *exp[] = { "a.dtb", "b.dtb" };
		expect_str("semicolon-runs",
			   ";setenv a a.dtb;;setenv b b.dtb;;;",
			   -1, exp, 2);
	}

	/* Shell command lists, quotes, pipes, and inline comments */
	{
		const char *exp[] = { "one.dtb", "two.dtb", "three.dtb" };
		expect_str("shell-separators",
			   "load mmc 0:1 $fdt_addr \"one.dtb\"&&booti||echo 'two.dtb'|cat#three.dtb",
			   -1, exp, 3);
	}

	/* key=value syntax and case-insensitive .DTB suffix */
	{
		const char *exp[] = { "/boot/rk3326-clone.dtb", "/dtb/UPPER.DTB" };
		expect_str("equals-and-case",
			   "fdt=/boot/rk3326-clone.dtb\nFDT=/dtb/UPPER.DTB\n",
			   -1, exp, 2);
	}

	/* Skip variable references and bare ".dtb"; keep minimal "a.dtb" */
	{
		const char *exp[] = { "a.dtb" };
		expect_str("vars-and-minlen",
			   "fdt ${dtb_name}.dtb; load $fdtfile.dtb; .dtb; a.dtb",
			   -1, exp, 1);
	}

	/* Embedded NUL, control chars, and high-bit bytes */
	{
		const char raw[] = "\x00\x01\x7f\xff\"ok.dtb\";\x00\xfe";
		const char *exp[] = { "ok.dtb" };
		expect_tokens("binary-and-nul", raw, sizeof(raw) - 1,
			      -1, exp, 1);
	}

	/* Empty and delimiter-only inputs */
	expect_str("empty", "", -1, NULL, 0);
	expect_str("delims-only", ";;;\"\"''==&&||## \t\r\n", -1, NULL, 0);

	/* Overlong (>95 byte) token skipped without truncation false match */
	{
		char big[160];
		const char *exp[] = { "after.dtb" };

		memset(big, 'x', 100);
		memcpy(big + 100, ".dtb; after.dtb", 16);
		expect_str("overlong-token", big, -1, exp, 1);
	}

	/* can_continue cap stops scanning early */
	{
		const char *exp[] = { "d0.dtb", "d1.dtb" };
		expect_str("early-stop",
			   "d0.dtb; d1.dtb; d2.dtb; d3.dtb",
			   2, exp, 2);
	}

	/* Exhaustive all-256-byte-value termination check */
	{
		unsigned char buf[256 * 2 + 16];
		int b;

		for (b = 0; b < 256; b++) {
			buf[b * 2] = (unsigned char)b;
			buf[b * 2 + 1] = (unsigned char)b;
		}
		memcpy(buf + 512, ";z.dtb;", 7);
		const char *exp[] = { "z.dtb" };
		expect_tokens("all-256-bytes", (const char *)buf, 512 + 7,
			      -1, exp, 1);
	}

	/* gizlet_parse_selection() cases */
	expect_sel("sel-empty", "", 0, GIZLET_SEL_AUTO, "");
	expect_sel("sel-auto", "auto\n", 5, GIZLET_SEL_AUTO, "");
	expect_sel("sel-auto-bom-crlf", "\xef\xbb\xbf  AUTO \r\n", 11, GIZLET_SEL_AUTO, "");
	expect_sel("sel-comment-then-auto", "# pick board\r\n\n\tAuto\t\n", 22, GIZLET_SEL_AUTO, "");
	expect_sel("sel-comment-only", "# only comments\n  \t \r\n", 22, GIZLET_SEL_AUTO, "");
	expect_sel("sel-g80c", "g80c.dtb\n", 9, GIZLET_SEL_FILE, "g80c.dtb");
	expect_sel("sel-upper-bom-crlf", "\xef\xbb\xbf\t R36MAX-1024.DTB \r\n# trailing\n", 33, GIZLET_SEL_FILE, "r36max-1024.dtb");
	expect_sel("sel-underscore", "custom_v1.dtb", 13, GIZLET_SEL_FILE, "custom_v1.dtb");
	expect_sel("sel-traversal-slash", "../boot.scr\n", 12, GIZLET_SEL_INVALID, "../boot.scr");
	expect_sel("sel-traversal-dotdot", "a..b.dtb\n", 9, GIZLET_SEL_INVALID, "a..b.dtb");
	expect_sel("sel-leading-dot", ".hidden.dtb\n", 12, GIZLET_SEL_INVALID, ".hidden.dtb");
	expect_sel("sel-bare-dtb", ".dtb\n", 5, GIZLET_SEL_INVALID, ".dtb");
	expect_sel("sel-non-dtb", "boards.json\n", 12, GIZLET_SEL_INVALID, "boards.json");
	expect_sel("sel-backslash", "sub\\g80c.dtb\n", 13, GIZLET_SEL_INVALID, "sub\\g80c.dtb");
	expect_sel("sel-space-inside", "my board.dtb\n", 13, GIZLET_SEL_INVALID, "my board.dtb");
	{
		const char raw[] = "g80c\x00.dtb";
		expect_sel("sel-nul", raw, sizeof(raw) - 1, GIZLET_SEL_INVALID, "g80c");
	}
	{
		char over[80];
		memset(over, 'a', 65);
		memcpy(over + 65, ".dtb", 4);
		expect_sel("sel-overlong", over, 69, GIZLET_SEL_INVALID, NULL);
	}

	/* gizlet_parse_freq_cfg() & gizlet_resolve_freq_range() cases */
	expect_freq("freq-empty", "", 0, 1008, 1008, 1008, 480, 480, 328, 328);
	{
		const char *s = "# comment\r\n  cpu_min = 816 \r\ncpu_max=1296\ngpu_min=200\ngpu_max=600\nram_min=328\nram_max=768\n";
		expect_freq("freq-valid-all", s, (unsigned int)strlen(s),
			    816, 1296, 1008, 200, 600, 328, 768);
	}
	{
		const char *s = "\xef\xbb\xbf" "CPU_MIN=1200\nCPU_MAX=1416\nunknown=999\n";
		expect_freq("freq-bom-high-suspend-moves", s, (unsigned int)strlen(s),
			    1200, 1416, 1200, 480, 480, 328, 328);
	}
	{
		const char *s = "cpu_min=600\ncpu_max=816\n";
		expect_freq("freq-low-suspend-clamps-high", s, (unsigned int)strlen(s),
			    600, 816, 816, 480, 480, 328, 328);
	}
	{
		const char *s = "cpu_min=1296\ncpu_max=816\ngpu_min=300\ngpu_max=480\n";
		expect_freq("freq-inverted-cpu-keeps-gpu", s, (unsigned int)strlen(s),
			    1008, 1008, 1008, 300, 480, 328, 328);
	}
	{
		const char *s = "cpu_min=999\ncpu_max=1296\ngpu_min=0\ngpu_max=480\nram_min=194\nram_max=768\n";
		expect_freq("freq-unlisted-and-zero-fallback", s, (unsigned int)strlen(s),
			    1008, 1008, 1008, 480, 480, 328, 328);
	}
	{
		const char *s = "cpu_min=816\ncpu_max=1296\ncpu_max=bad\nram_min=666\nram_max=450\n";
		expect_freq("freq-corrupt-override-resets", s, (unsigned int)strlen(s),
			    1008, 1008, 1008, 480, 480, 328, 328);
	}
	{
		const char *s = "cpu_min=600\nram_max=768\n";
		expect_freq("freq-partial-domain-falls-back", s, (unsigned int)strlen(s),
			    1008, 1008, 1008, 480, 480, 328, 328);
	}
	{
		const char *s = "RAM_MIN=450\nRAM_MAX=666\n";
		expect_freq("freq-ram-only-upper", s, (unsigned int)strlen(s),
			    1008, 1008, 1008, 480, 480, 450, 666);
	}

	/* gizlet_classify_rk8xx_on_source() cases */
	expect_reason("reason-err", -1, "unknown");
	expect_reason("reason-zero", 0x00, "reboot");
	expect_reason("reason-pwron", 0x80, "button");
	expect_reason("reason-plugin", 0x40, "charger");
	expect_reason("reason-both-button-wins", 0xc0, "button");
	expect_reason("reason-other-bits", 0x01, "unknown");

	printf("diag_parser_test: all cases passed\n");
	return 0;
}
EOF

cc -std=c99 -Wall -Wextra -Werror -O2 -I "$FIXTURE" "$FIXTURE/test.c" -o "$FIXTURE/test"
"$FIXTURE/test"
