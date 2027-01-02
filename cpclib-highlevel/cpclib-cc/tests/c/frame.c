/* A loop that lasts exactly one frame stays where it is on the screen */
#include <cpc/hardware.h>

/* 1 during the vertical synchronisation */
u8 in_vsync(void) __nops(20)
{
    __asm
        ld b,#f5
        in a,(c)
        and 1
        ld (in_vsync.seen),a
    __endasm;
    u8 seen;
    return seen;
}

#define RESULTS ((volatile u16 *)0x9F00)

void main(void) __bare
{
    u16 late = 0, early = 0;
    volatile u8 noise = 1;
    u8 table[16];
    disable_interrupts();
    wait_vsync();
    __exact(19968) for (u16 frame = 0; frame < 700; frame++) {
        if (!in_vsync()) late++;
        /* what depends on the values does not move the rest */
        __exact(19800) {
            if (noise & 3) for (u8 i = 0; i < 16; i++) table[i] += noise;
            noise = noise * 5 + 1;
            if (noise > 100) { noise ^= 0x55; RESULTS[2]++; }
        }
        if (in_vsync()) early++;
    }
    RESULTS[0] = late;
    RESULTS[1] = early;
    RESULTS[3] = 0x1234;
}
