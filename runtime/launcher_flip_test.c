#include "launcher_flip.h"
#include <assert.h>

int main(void) {
    LauncherDisplay d = {0};
    LauncherFlip proof = {0};
    int old, next;
    assert(LauncherRead(&d, &proof) == 0);
    LauncherDisplayChange(&d, true);  /* SetCrtc alone cannot confirm. */
    assert(LauncherRead(&d, &proof) == 0);
    uintptr_t first = LauncherReserve(&d, 3, 24, 5, &old, 10, 1);
    assert(first && LauncherRead(&d, &proof) == 1);
    assert(!LauncherReserve(&d, 3, 24, 6, &next, 10, 2));
    LauncherReject(&d, first);  /* EBUSY keeps old locked */
    assert(!LauncherRetire(&d));
    assert(LauncherRead(&d, &proof) == 0);
    uintptr_t flip = LauncherReserve(&d, 3, 24, 6, &old, 10, 2);
    assert(flip != first);
    assert(!LauncherComplete(&d, 3, first, 24, 6, 7, 8, 9));
    assert(!LauncherComplete(&d, 3, flip, 42, 6, 7, 8, 9));
    assert(!LauncherComplete(&d, 9, flip, 24, 6, 7, 8, 9));
    assert(LauncherRead(&d, &proof) == 1);
    assert(LauncherComplete(&d, 3, flip, 24, 6, 0, 8, 9) == &old);
    assert(!LauncherComplete(&d, 3, flip, 24, 6, 0, 8, 9));
    assert(LauncherRead(&d, &proof) == 2);
    assert(proof.trial==10 && proof.display==1 && proof.frame==2 && proof.cookie==flip);
    assert(proof.sequence==0 && proof.sec==8 && proof.usec==9 && proof.framebuffer==6);
    assert(LauncherRead(&d, &proof) == 0);

    flip = LauncherReserve(&d, 3, 24, 7, &next, 10, 3);
    LauncherDisplayChange(&d, false);
    assert(LauncherRead(&d, &proof) == 0);
    assert(!LauncherReserve(&d, 3, 24, 7, &next, 10, 4));
    LauncherDisplayChange(&d, true);
    assert(LauncherComplete(&d, 3, flip, 24, 7, 1, 9, 0) == &next);
    assert(LauncherRead(&d, &proof) == 0);
    flip = LauncherReserve(&d, 3, 24, 8, &old, 10, 5);
    assert(LauncherComplete(&d, 3, flip, 24, 9, 2, 9, 8) == &old);
    assert(LauncherRead(&d, &proof) == 0); /* another framebuffer */
    flip = LauncherReserve(&d, 3, 24, 9, &next, 0, 0);
    assert(LauncherComplete(&d, 3, flip, 24, 9, 3, 9, 8) == &next);
    assert(LauncherRead(&d, &proof) == 0); /* unobserved fade */
    flip = LauncherReserve(&d, 3, 24, 10, &old, 10, 6);
    LauncherDisplayChange(&d, false);
    assert(LauncherRetire(&d)==&old); /* disabled CRTC */
    assert(!LauncherComplete(&d, 3, flip, 24, 10, 4, 9, 8));
    d.serial=UINTPTR_MAX;
    LauncherDisplayChange(&d, true);
    assert(!LauncherReserve(&d,3,24,10,&old,10,7));
    return 0;
}
