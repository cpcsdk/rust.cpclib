/* Files read in a program that never gives the machine back, by fdctools/loader.c: see
   tests/machine.rs */
#include "../../fdctools/loader.h"

extern u16 results[16] __at(0x9F00);
extern u8 area[0x6000] __at(0x1000);

static u16 sum(u16 size)
{
    u16 total = 0;
    for (const u8 *p = area; size; size--) total = total * 3 + *p++;
    return total;
}

void main(void) __bare
{
    results[0] = arkos_load_file("small.dat", area);
    results[1] = sum(results[0]);
    area[20000] = 0xA5;
    results[2] = arkos_load_file("BIG.DAT", area);
    results[3] = sum(results[2]);
    results[4] = area[20000];
    results[5] = arkos_load_file("nothing.dat", area);
    results[6] = sum(20000);
    results[7] = arkos_load_file("small.dat", area);
    arkos_stop();
    results[15] = 0x1234;
    for (;;) {}
}
