#include <limits.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

int main(void) {
    char script[PATH_MAX];
    ssize_t length = readlink("/proc/self/exe", script, sizeof script - 1);
    if (length < 0) {
        perror("Tuxemon executable path");
        return EXIT_FAILURE;
    }
    script[length] = '\0';
    char *filename = strrchr(script, '/');
    if (filename == NULL || (size_t)(filename - script) + sizeof "/session" > sizeof script) {
        fputs("Tuxemon executable path is invalid\n", stderr);
        return EXIT_FAILURE;
    }
    strcpy(filename, "/session");
    execl("/usr/bin/unshare", "unshare", "--mount", "--propagation", "private",
          "/bin/sh", script, (char *)NULL);
    perror("Tuxemon mount namespace");
    return EXIT_FAILURE;
}
