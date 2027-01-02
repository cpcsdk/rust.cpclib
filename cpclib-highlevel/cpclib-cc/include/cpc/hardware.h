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

/* Connect a bank (0xC4 to 0xC7) to 0x4000-0x7FFF, to use its `__bank` variables;
   0xC0 is the central memory. Gives the previous one. The `__bank` functions do it
   themselves. */
extern u8 set_bank(u8 bank __reg(a)) __clobbers(af, bc);
