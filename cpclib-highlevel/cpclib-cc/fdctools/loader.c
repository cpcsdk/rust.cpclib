/* The routines of <cpc/files.h> over the FDC Tools of Targhan/Arkos: see README.md */
#ifndef OWN_LOADER
#define OWN_LOADER
#endif
#include <cpc/files.h>
#include "loader.h"

extern void FDCON(void) __bare;
extern void FDCOFF(void) __bare;
extern void FDCVARS(u8 drive __reg(a), u8 head __reg(b)) __bare;
extern void RECALIBR(void) __bare;
extern bool LOADFILE(const char *name __reg(hl), void *to __reg(de), void *sector __reg(bc))
    __bare __returns(carry);
extern const u8 BUFHEAD[128];
#include_asm "original/ReadAmsdos.asm"

static bool running;

u16 arkos_load_file(const char *name __reg(hl), void *to __reg(de)) __bare
{
    static u8 sector[512];
    static char full[11];
    u8 i = 0;
    /* `game.bin` is `GAME    BIN` for Arkos */
    while (i < 11) {
        char c = *name;
        if (c == '.' && i >= 8) { name++; continue; }
        if (c == 0 || c == '.') c = ' ';
        else name++;
        if (c >= 'a' && c <= 'z') c -= 'a' - 'A';
        full[i++] = c;
    }
    if (!running) {
        FDCON();
        FDCVARS(0, 0);
        RECALIBR();
        running = true;
    }
    if (!LOADFILE(full, to, sector)) return 0;
    /* the real length, in the AMSDOS header */
    return *(const u16 *)(BUFHEAD + 64);
}

void arkos_stop(void) __bare
{
    FDCOFF();
    running = false;
}

u16 load_file(const char *name __reg(hl), void *to __reg(de))
{
    u16 size;
    __bare_metal {
        size = arkos_load_file(name, to);
        arkos_stop();
    }
    return size;
}
