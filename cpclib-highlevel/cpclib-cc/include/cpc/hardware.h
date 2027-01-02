#pragma once
#include <cpc/types.h>
#include <stddef.h>

#define SCREEN ((u8 *)0xC000)

/* Wait for the next vertical synchronisation. Works with and without the
   firmware. */
extern void wait_vsync(void) __clobbers(af, bc);

/* What the interrupts call, 300 times per second. NULL: nothing. */
extern void set_interrupt(void (*handler)(void) __interrupt) __bare __clobbers(af, hl);

/* Wait for the next interrupt */
extern void wait_interrupt(void) __clobbers(af);
extern void disable_interrupts(void) __clobbers(af);
extern void enable_interrupts(void) __clobbers(af);

/* The Gate Array. A colour is a hardware one (0x40 to 0x5F), as in the palettes that
   img2cpc writes. The pen BORDER is the one of the border. */
#define BORDER 16
extern void set_ink(u8 pen __reg(c), u8 colour __reg(a)) __clobbers(bc);
/* The border, then the pen 0 ten microseconds later: a line of colour when it is called
   during the horizontal retrace */
extern void set_background(u8 colour __reg(a)) __clobbers(bc);
/* 0, 1 or 2, from the next line of the screen. The ROMs are disconnected. */
extern void set_mode(u8 mode __reg(a)) __bare __clobbers(af, bc);

/* Write a register of the CRTC */
extern void write_crtc(u8 number __reg(c), u8 value __reg(a)) __clobbers(bc);

/* Write a register of the sound chip */
extern void write_psg(u8 number __reg(c), u8 value __reg(a)) __clobbers(bc);

/* Connect a bank (0xC4 to 0xC7) to 0x4000-0x7FFF, to use its `__bank` variables;
   0xC0 is the central memory. Gives the previous one. The `__bank` functions do it
   themselves. */
extern u8 set_bank(u8 bank __reg(a)) __clobbers(af, bc);
