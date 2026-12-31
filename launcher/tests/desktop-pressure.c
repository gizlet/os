/* QA only. Run from an ordinary desktop terminal, never a host/root shell.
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

#define CGROUP_ROOT "/sys/fs/cgroup"
#define PREFIX "/system.slice/gizlet-desktop-"
#define MIB (1024UL * 1024)
#define CGROUP2_MAGIC 0x63677270

static char scope_rel[192];
static char scope_root[224];

static _Noreturn void refuse(const char *why) {
    fprintf(stderr, "desktop-pressure refused: %s\n", why);
    exit(2);
}

static unsigned long value(const char *rel) {
    char path[288];
    unsigned long n;
    snprintf(path, sizeof(path), "%s/%s", scope_root, rel);
    FILE *file = fopen(path, "re");
    if (!file || fscanf(file, "%lu", &n) != 1)
        refuse(path);
    fclose(file);
    return n;
}

static void init_scope(void) {
    const char *env = getenv("GIZLET_DESKTOP_CGROUP");
    if (!env || strncmp(env, CGROUP_ROOT PREFIX, sizeof(CGROUP_ROOT PREFIX) - 1))
        refuse("missing or unexpected GIZLET_DESKTOP_CGROUP");
    const char *rel = env + sizeof(CGROUP_ROOT) - 1;
    size_t len = strlen(rel);
    if (len < sizeof(PREFIX) + 6 || len >= sizeof(scope_rel) ||
        strcmp(rel + len - 6, ".scope") != 0 || strstr(rel, ".."))
        refuse("invalid desktop scope path");
    snprintf(scope_rel, sizeof(scope_rel), "%s", rel);
    snprintf(scope_root, sizeof(scope_root), "%s", env);
}

static int work_leaf(char path[288]) {
    char member[256];
    char desktop_line[224];
    char work_prefix[224];
    FILE *file = fopen("/proc/self/cgroup", "re");
    if (!file || !fgets(member, sizeof(member), file))
        refuse("missing unified membership");
    fclose(file);
    snprintf(desktop_line, sizeof(desktop_line), "0::%s/desktop\n", scope_rel);
    if (!strcmp(member, desktop_line))
        return 0;
    snprintf(work_prefix, sizeof(work_prefix), "0::%s/work-", scope_rel);
    size_t prefix_len = strlen(work_prefix);
    if (strncmp(member, work_prefix, prefix_len))
        refuse("not in the desktop workload group");
    const char *number = member + prefix_len;
    size_t digits = strspn(number, "0123456789");
    if (!digits || digits > 10 || strcmp(number + digits, "\n"))
        refuse("unexpected workload membership");
    snprintf(path, 288, "%s/work-%.*s", scope_root, (int)digits, number);
    return 1;
}

/* The supervisor owns the workload directories, which can be mode 0700.
 * It verifies max - 128 MiB on every new workload. Count the entire parent
 * against that smaller cap, leaving at least 8 MiB for the last concurrent
 * allocations. The parent includes any pages charged before migration. */
static int fill(const char *leaf, unsigned long target, unsigned long max) {
    volatile unsigned char *pages[152];
    alarm(24);
    for (size_t i = 0; i < sizeof(pages) / sizeof(pages[0]); ++i) {
        unsigned long used = value("memory.current");
        char current[288];
        if (!work_leaf(current) || strcmp(current, leaf) || value("memory.max") != max)
            refuse("the protected workload changed");
        if (used >= target || used + (128 + 8) * MIB >= max)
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
    init_scope();
    struct statfs fs;
    char max_path[288];
    snprintf(max_path, sizeof(max_path), "%s/memory.max", scope_root);
    if (statfs(scope_root, &fs) || fs.f_type != CGROUP2_MAGIC || !access(max_path, W_OK))
        refuse("requires a restricted cgroup v2 session");
    signal(SIGALRM, SIG_DFL);
    alarm(29);
    if (prctl(PR_SET_NAME, "gzl-work", 0, 0, 0))
        refuse("cannot mark the workload");
    char leaf[288];
    for (int i = 0; i < 30 && !work_leaf(leaf); ++i)
        usleep(50000);
    if (!work_leaf(leaf))
        refuse("supervisor did not create a workload group");
    unsigned long high = value("memory.high"), max = value("memory.max");
    if (!high || high > 600 * MIB || high >= max || max < 384 * MIB || max > 750 * MIB ||
        value("memory.swap.max") > 64 * MIB || value("pids.max") > 384)
        refuse("limits are missing or unsafe");
    unsigned long target = stuck ? high - high / 20 : high + 8 * MIB;
    fprintf(stderr, "desktop-pressure group=%s target=%lu max=%lu stop<=29s\n", leaf, target, max);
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
        _exit(fill(leaf, target, max));
    }
    int status;
    fill(leaf, target, max);
    while (waitpid(child, &status, 0) < 0 && errno == EINTR) {}
    return 0;
}
