/* A program that loads files and does not know how: tests/machine.rs builds it with
   AMSDOS, then with fdctools/loader.c, and the results have to be the same. */
#include <cpc/files.h>
#include <stdio.h>

extern u16 results[16] __at(0x9F00);
extern u8 area[0x6000] __at(0x1000);

static u16 sum(u16 size)
{
    u16 total = 0;
    for (const u8 *p = area; size; size--) total = total * 3 + *p++;
    return total;
}

void main(void)
{
    puts("Loading");
    results[0] = load_file("small.dat", area);
    results[1] = sum(results[0]);
    area[20000] = 0xA5;
    results[2] = load_file("BIG.DAT", area);
    results[3] = sum(results[2]);
    results[4] = area[20000];
    results[5] = load_file("nothing.dat", area);
    results[6] = sum(20000);
    results[7] = load_file("small.dat", area);
    puts("The end");
    results[15] = 0x1234;
}
