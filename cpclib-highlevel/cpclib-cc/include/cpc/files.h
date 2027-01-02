#pragma once
#include <cpc/types.h>
#include <stdbool.h>

/* The files of a program: they are given by AMSDOS, so by the firmware. With
   `-D OWN_LOADER`, these routines are the ones of your own loader: write them in
   assembly or in C, for a machine without the firmware. */
#ifdef OWN_LOADER
#define __FILES
#else
#define __FILES __firmware
#endif

/* Read a whole file, that has an AMSDOS header. Gives its size, or 0 when it is
   not possible. */
extern u16 load_file(const char *name __reg(hl), void *to __reg(de)) __FILES;

/* Write a binary file. The previous one becomes a .BAK. */
extern bool save_file(const char *name __reg(hl), const void *from __reg(de), u16 size __reg(bc))
    __FILES;

#undef __FILES
