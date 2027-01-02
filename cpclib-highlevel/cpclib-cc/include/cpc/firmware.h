#pragma once
#include <cpc/types.h>

/* The routines of the firmware, called directly. Their names are those of BASM's
   inner://firmware files. */

/* Keyboard */
extern u8 KM_WAIT_CHAR(void) __at(0xBB06) __firmware;
extern u8 KM_WAIT_KEY(void) __at(0xBB18) __firmware;

/* Text */
extern void TXT_INITIALISE(void) __at(0xBB4E) __firmware;
extern void TXT_OUTPUT(u8 c __reg(a)) __at(0xBB5A) __firmware;
/* The control codes are displayed as the other ones */
extern void TXT_WR_CHAR(u8 c __reg(a)) __at(0xBB5D) __firmware;
extern void TXT_CLEAR_WINDOW(void) __at(0xBB6C) __firmware;
extern void TXT_SET_COLUMN(u8 column __reg(a)) __at(0xBB6F) __firmware;
extern void TXT_SET_ROW(u8 row __reg(a)) __at(0xBB72) __firmware;
extern void TXT_SET_CURSOR(u8 column __reg(h), u8 row __reg(l)) __at(0xBB75) __firmware;
extern void TXT_SET_PEN(u8 pen __reg(a)) __at(0xBB90) __firmware;
extern void TXT_SET_PAPER(u8 pen __reg(a)) __at(0xBB96) __firmware;

/* Graphics */
extern void GRA_MOVE_ABSOLUTE(i16 x __reg(de), i16 y __reg(hl)) __at(0xBBC0) __firmware;
extern void GRA_SET_PEN(u8 pen __reg(a)) __at(0xBBDE) __firmware;
extern void GRA_PLOT_ABSOLUTE(i16 x __reg(de), i16 y __reg(hl)) __at(0xBBEA) __firmware;
extern void GRA_LINE_RELATIVE(i16 x __reg(de), i16 y __reg(hl)) __at(0xBBF9) __firmware;

/* Screen */
extern void SCR_SET_MODE(u8 mode __reg(a)) __at(0xBC0E) __firmware;
extern void SCR_CLEAR(void) __at(0xBC14) __firmware;
extern void SCR_SET_INK(u8 pen __reg(a), u8 first __reg(b), u8 second __reg(c)) __at(0xBC32) __firmware;
extern void SCR_SET_BORDER(u8 first __reg(b), u8 second __reg(c)) __at(0xBC38) __firmware;
/* The time of the first and of the second colour of each pen, in frames */
extern void SCR_SET_FLASHING(u8 first __reg(h), u8 second __reg(l)) __at(0xBC3E) __firmware;

/* The ROMs: what is read below 0x4000, and from 0xC000 */
extern void KL_U_ROM_DISABLE(void) __at(0xB903) __firmware;
extern void KL_L_ROM_ENABLE(void) __at(0xB906) __firmware;
extern void KL_L_ROM_DISABLE(void) __at(0xB909) __firmware;
/* In 1/300 of a second */
extern u32 KL_TIME_PLEASE(void) __at(0xBD0D) __firmware;

/* Machine */
extern void MC_WAIT_FLYBACK(void) __at(0xBD19) __firmware;
extern void MC_SOUND_REGISTER(u8 number __reg(a), u8 value __reg(c)) __at(0xBD34) __firmware;
