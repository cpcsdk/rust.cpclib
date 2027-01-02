/* Files read without the firmware, by the loader of Targhan/Arkos: see
   tests/machine.rs. It is used as it is, without any modification. */
#define OWN_LOADER
#include <cpc/files.h>
#include <cpc/hardware.h>
#include <stdio.h>

/* ReadAmsdos.asm of FDCTools */
extern void FDCON(void) __bare;
extern void FDCOFF(void) __bare;
extern void FDCVARS(u8 drive __reg(a), u8 head __reg(b)) __bare;
extern void RECALIBR(void) __bare;
extern bool LOADFILE(const char *name __reg(hl), void *to __reg(de), void *sector __reg(bc))
    __bare __returns(carry);
extern const u8 BUFHEAD[128];
#include_asm "ReadAmsdos.asm"

/* The routine of <cpc/files.h> over it: `game.bin` is `GAME    BIN` for Arkos */
u16 load_file(const char *name __reg(hl), void *to __reg(de)) __bare
{
    static u8 sector[512];
    static char full[11];
    u8 i = 0;
    while (i < 11) {
        char c = *name;
        if (c == '.' && i >= 8) { name++; continue; }
        if (c == 0 || c == '.') c = ' ';
        else name++;
        if (c >= 'a' && c <= 'z') c -= 'a' - 'A';
        full[i++] = c;
    }
    if (!LOADFILE(full, to, sector)) return 0;
    return *(const u16 *)(BUFHEAD + 64);
}

extern u16 results[16] __at(0x9F00);
extern u8 area[0x6000] __at(0x1000);

static u16 sum(u16 size)
{
    u16 total = 0;
    for (const u8 *p = area; size; size--) total = total * 3 + *p++;
    return total;
}

static __bare void load(void)
{
    FDCON();
    FDCVARS(0, 0);
    RECALIBR();
    results[0] = load_file("small.dat", area);
    results[1] = sum(results[0]);
    area[20000] = 0xA5;
    results[2] = load_file("BIG.DAT", area);
    results[3] = sum(results[2]);
    results[4] = area[20000];
    results[5] = load_file("nothing.dat", area);
    results[6] = load_file("small.dat", area);
    FDCOFF();
}

void main(void)
{
    puts("Loading without the firmware");
    __bare_metal {
        load();
    }
    puts("And back again");
    results[15] = 0x1234;
}
