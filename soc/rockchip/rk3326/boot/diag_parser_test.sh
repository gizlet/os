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

if [ ! -s "$FIXTURE/parser.inc.c" ]; then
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

	printf("diag_parser_test: all cases passed\n");
	return 0;
}
EOF

cc -std=c99 -Wall -Wextra -Werror -O2 -I "$FIXTURE" "$FIXTURE/test.c" -o "$FIXTURE/test"
"$FIXTURE/test"
