/*
 * Minimal stub for Linux <sys/eventfd.h> so host unit tests can compile
 * miniaudio's ALSA backend on macOS. On Linux the real system header is used.
 */
#ifndef GIZLET_TEST_STUB_SYS_EVENTFD_H
#define GIZLET_TEST_STUB_SYS_EVENTFD_H

#include <errno.h>

static inline int eventfd(unsigned int initval, int flags)
{
    (void)initval;
    (void)flags;
    errno = ENOSYS;
    return -1;
}

#endif
