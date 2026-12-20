/* QA only. Run from an ordinary XFCE terminal, never a host/root shell.
 * No cgroup writes, host changes, or unbounded allocation. */
#define _GNU_SOURCE
#include <errno.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/prctl.h>
#include <sys/statfs.h>
#include <sys/wait.h>
#include <unistd.h>

#define SCOPE "/system.slice/gizlet-app-io.gizlet.xfce.scope"
#define ROOT "/sys/fs/cgroup" SCOPE
#define WORK "0::" SCOPE "/work-"
#define MIB (1024UL * 1024)
#define CGROUP2_MAGIC 0x63677270

static _Noreturn void refuse(const char *why) {
    fprintf(stderr, "xfce-pressure refused: %s\n", why);
    exit(2);
}

static unsigned long value(const char *path) {
    unsigned long n;
    FILE *file = fopen(path, "re");
    if (!file || fscanf(file, "%lu", &n) != 1)
        refuse(path);
    fclose(file);
    return n;
}

static int work_leaf(char path[256]) {
    char member[160];
    FILE *file = fopen("/proc/self/cgroup", "re");
    if (!file || !fgets(member, sizeof(member), file))
        refuse("missing unified membership");
    fclose(file);
    if (!strcmp(member, "0::" SCOPE "/desktop\n"))
        return 0;
    if (strncmp(member, WORK, sizeof(WORK) - 1))
        refuse("not in the XFCE workload group");
    const char *number = member + sizeof(WORK) - 1;
    size_t digits = strspn(number, "0123456789");
    if (!digits || digits > 10 || strcmp(number + digits, "\n"))
        refuse("unexpected workload membership");
    snprintf(path, 256, ROOT "/work-%.*s", (int)digits, number);
    return 1;
}

static unsigned long leaf_value(const char *leaf, const char *key) {
    char path[320];
    snprintf(path, sizeof(path), "%s/%s", leaf, key);
    return value(path);
}

/* Two processes together allocate at most 608 MiB in 2 MiB steps. Re-read
 * the real hierarchy before each step. Never aim for the session hard cap. */
static int fill(const char *leaf, unsigned long target, unsigned long max, unsigned long work_max) {
    volatile unsigned char *pages[152];
    alarm(24);
    for (size_t i = 0; i < sizeof(pages) / sizeof(pages[0]); ++i) {
        unsigned long used = value(ROOT "/memory.current");
        if (used >= target || used + 32 * MIB >= max ||
            leaf_value(leaf, "memory.current") + 8 * MIB >= work_max)
            break;
        pages[i] = malloc(2 * MIB);
        if (!pages[i])
            break;
        for (size_t off = 0; off < 2 * MIB; off += 4096)
            pages[i][off] = (unsigned char)(i + 1);
        usleep(50000);
    }
    sleep(10);
    return 0;
}

int main(int argc, char **argv) {
    const int stuck = argc == 2 && !strcmp(argv[1], "stuck");
    if (!stuck && !(argc == 2 && !strcmp(argv[1], "high")))
        refuse("choose high or stuck");
    if (!geteuid() || !getuid())
        refuse("requires an ordinary desktop user");
    struct statfs fs;
    if (statfs(ROOT, &fs) || fs.f_type != CGROUP2_MAGIC || !access(ROOT "/memory.max", W_OK))
        refuse("requires a restricted cgroup v2 session");
    signal(SIGALRM, SIG_DFL);
    alarm(29);
    if (prctl(PR_SET_NAME, "gzl-xfce-work", 0, 0, 0))
        refuse("cannot mark the workload");
    char leaf[256];
    for (int i = 0; i < 30 && !work_leaf(leaf); ++i)
        usleep(50000);
    if (!work_leaf(leaf))
        refuse("supervisor did not create a workload group");
    unsigned long high = value(ROOT "/memory.high"), max = value(ROOT "/memory.max");
    unsigned long work_max = leaf_value(leaf, "memory.max");
    if (!high || high > 600 * MIB || high >= max || max > 750 * MIB ||
        !work_max || work_max >= max || leaf_value(leaf, "memory.oom.group") != 1 ||
        value(ROOT "/memory.swap.max") > 64 * MIB || value(ROOT "/pids.max") > 384)
        refuse("limits are missing or unsafe");
    unsigned long target = stuck ? high - high / 20 : high + 8 * MIB;
    fprintf(stderr, "xfce-pressure group=%s target=%lu max=%lu stop<=29s\n", leaf, target, max);
    pid_t child = fork();
    if (child < 0)
        refuse("cannot create bounded worker");
    if (!child) {
        if (setsid() < 0)
            refuse("cannot start independent session");
        if (stuck) {
            signal(SIGTERM, SIG_IGN);
            signal(SIGHUP, SIG_IGN);
        }
        _exit(fill(leaf, target, max, work_max));
    }
    int status;
    fill(leaf, target, max, work_max);
    while (waitpid(child, &status, 0) < 0 && errno == EINTR) {}
    return 0;
}
