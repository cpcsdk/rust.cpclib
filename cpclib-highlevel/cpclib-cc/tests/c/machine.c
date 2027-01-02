/* Banks, files, interrupts and structs on the real machine: see tests/machine.rs */
#include <cpc/hardware.h>
#include <cpc/files.h>
#include <stdio.h>
#include <string.h>

struct Point { u8 x, y; i16 speed; u8 name[5]; };

/* In the extended memory: the code and the data */
static const __bank(0xC4) u8 level_map[300] = {1, 2, 3, 4, 5};
__bank(0xC4) static u16 level_sum(u8 from, u16 to)
{
    u16 sum = 0;
    for (u16 i = from; i < to; i++) sum += level_map[i];
    return sum;
}
__bank(0xC5) u8 buffer[1000];

__align(256) static u8 table[256];
u8 after_table = 7;
extern u16 results[16] __at(0x9F00);

static volatile u16 ticks;
__interrupt void tick(void) { if (ticks == 5000) return; ticks++; }

void main(void)
{
    struct Point a = {1, 2, -300, "abcd"}, b;
    struct Point all[3];
    struct Point *p = all;
    u8 i = 1;
    b = a;
    *p++ = b;
    all[i + 1] = *(p - 1);
    b.x = 9;
    all[i] = i ? b : a;
    results[0] = all[2].speed;
    results[1] = all[1].x;
    results[2] = (u16)table & 0xFF;
    results[3] = level_sum(1, 300);
    u8 old = set_bank(0xC5);
    memset(buffer, 3, sizeof buffer);
    results[4] = buffer[999] + buffer[0];
    set_bank(old);
    results[5] = save_file("SCORES.DAT", all, sizeof all);
    memset(all, 0, sizeof all);
    results[6] = load_file("scores.dat", all);
    results[7] = all[2].speed;
    results[8] = load_file("nothing.dat", all);
    __bare_metal {
        set_interrupt(tick);
        for (i = 0; i < 50; i++) wait_vsync();
        set_interrupt(NULL);
    }
    results[9] = ticks;
    results[10] = level_sum(0, 2);
    puts("The end");
    results[15] = 0x1234;
}
