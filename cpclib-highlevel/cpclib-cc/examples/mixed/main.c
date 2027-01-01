/* The firmware prints, a raster written in assembly runs without it, and the
   firmware prints again. */
#include <cpc/hardware.h>
#include <stdio.h>

extern void set_border(u8 ink __reg(a)) __clobbers(bc) __nops(11);
extern void raster_bars(const u8 *inks __reg(hl), u8 count __reg(b)) __bare;
#include_asm "raster.asm"

#define NB_FRAMES 100
#define NB_BARS 12

/* Made while compiling: `i % NB_BARS` without a division */
static u8 modulo[2 * NB_BARS];
__compile_time static void make_modulo(void)
{
    for (u8 i = 0; i < 2 * NB_BARS; i++) {
        modulo[i] = i % NB_BARS;
    }
}

static const u8 inks[] = {0x04, 0x15, 0x17, 0x13, 0x1B, 0x0B, 0x0B, 0x1B, 0x13, 0x17, 0x15, 0x04};
static u8 bars[NB_BARS];
u16 frames;

/* Move the colours */
static void rotate(u8 from)
{
    for (u8 i = 0; i < NB_BARS; i++) {
        bars[i] = inks[modulo[i + from]];
    }
}

static __bare void effect(void)
{
    for (frames = 0; frames < NB_FRAMES; frames++) {
        rotate((frames >> 2) % NB_BARS);
        raster_bars(bars, NB_BARS);
    }
}

void main(void)
{
    puts("Hello from the firmware");
    __bare_metal {
        effect();
    }
    puts("And back again");
}
