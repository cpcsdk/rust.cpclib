#pragma once
#include <cpc/types.h>
#include <stddef.h>

/* The screen that the firmware makes: 25 rows of characters, of 80 bytes. The 8 lines of a
   row are 0x800 bytes apart. */
#define SCREEN ((u8 *)0xC000)
#define SCREEN_SIZE 0x4000
#define SCREEN_WIDTH 80
#define ROW_HEIGHT 8
#define NEXT_LINE 0x800

/* Where the byte `x` of the line `y` is. To make a table of addresses, or to be called with
   numbers: it is not fast. */
constexpr u8 *screen_address(u8 x, u8 y)
{
    return SCREEN + y / ROW_HEIGHT * SCREEN_WIDTH + y % ROW_HEIGHT * NEXT_LINE + x;
}

/* The bits of the two pixels of a byte, in mode 0 */
#define MODE0_LEFT 0xAA
#define MODE0_RIGHT 0x55

/* The byte of two pixels in mode 0, from their pens. With numbers, it is done when compiling. */
constexpr u8 mode0_pixels(u8 left, u8 right)
{
    return (left & 1) << 7 | (left & 2) << 2 | (left & 4) << 3 | (left & 8) >> 2
         | (right & 1) << 6 | (right & 2) << 1 | (right & 4) << 2 | (right & 8) >> 3;
}

/* Wait for the next vertical synchronisation. Works with and without the
   firmware. */
extern void wait_vsync(void) __clobbers(af, bc);

/* What the interrupts call, 300 times per second. NULL: nothing. */
extern void set_interrupt(void (*handler)(void) __interrupt) __bare __clobbers(af, hl);

/* Wait for the next interrupt, with `halt`: what follows always starts at the same place of the
   frame, whatever the time that the code before has taken */
extern void wait_interrupt(void) __clobbers(af);
extern void disable_interrupts(void) __clobbers(af);
extern void enable_interrupts(void) __clobbers(af);

/* The 27 colours, as the Gate Array numbers them: what the functions below expect, and what
   is in the palettes that img2cpc writes. They are here in the order of the firmware. */
enum {
    GA_BLACK = 0x54,
    GA_BLUE = 0x44,
    GA_BRIGHT_BLUE = 0x55,
    GA_RED = 0x5C,
    GA_MAGENTA = 0x58,
    GA_MAUVE = 0x5D,
    GA_BRIGHT_RED = 0x4C,
    GA_PURPLE = 0x45,
    GA_BRIGHT_MAGENTA = 0x4D,
    GA_GREEN = 0x56,
    GA_CYAN = 0x46,
    GA_SKY_BLUE = 0x57,
    GA_YELLOW = 0x5E,
    GA_WHITE = 0x40,
    GA_PASTEL_BLUE = 0x5F,
    GA_ORANGE = 0x4E,
    GA_PINK = 0x47,
    GA_PASTEL_MAGENTA = 0x4F,
    GA_BRIGHT_GREEN = 0x52,
    GA_SEA_GREEN = 0x42,
    GA_BRIGHT_CYAN = 0x53,
    GA_LIME = 0x5A,
    GA_PASTEL_GREEN = 0x59,
    GA_PASTEL_CYAN = 0x5B,
    GA_BRIGHT_YELLOW = 0x4A,
    GA_PASTEL_YELLOW = 0x43,
    GA_BRIGHT_WHITE = 0x4B
};

/* The Gate Array. The pen BORDER is the one of the border. */
#define BORDER 16
extern void set_ink(u8 pen __reg(c), u8 colour __reg(a)) __clobbers(bc);
/* The border, then the pen 0 ten microseconds later: a line of colour when it is called
   during the horizontal retrace */
extern void set_background(u8 colour __reg(a)) __clobbers(bc);
/* Send a byte to the Gate Array: a pen from 0 to 15, BORDER, then the colour of the pen that is
   selected. It is done in place, in 6 nops with the value in a register. */
extern void gate_array(u8 value __reg(a)) __clobbers(bc);
/* 0, 1 or 2, from the next line of the screen. The ROMs are disconnected. */
extern void set_mode(u8 mode __reg(a)) __bare __clobbers(af, bc);

/* Write a register of the CRTC */
extern void write_crtc(u8 number __reg(c), u8 value __reg(a)) __clobbers(bc);

/* Write a register of the sound chip */
extern void write_psg(u8 number __reg(c), u8 value __reg(a)) __clobbers(bc);

/* As `memcpy`, with 5 nops for each byte instead of 6, and 2 bytes of program. The size has to
   be a number, up to 256: otherwise, it is as slow as `memcpy`. */
extern void fast_copy(void *to __reg(hl), const void *from __reg(de), size_t size __reg(bc))
    __clobbers(af, bc, de, hl);

/* Connect a bank (0xC4 to 0xC7) to 0x4000-0x7FFF, to use its `__bank` variables;
   0xC0 is the central memory. Gives the previous one. The `__bank` functions do it
   themselves. */
extern u8 set_bank(u8 bank __reg(a)) __clobbers(af, bc);
