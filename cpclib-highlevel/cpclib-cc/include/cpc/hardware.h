#pragma once
#include <cpc/types.h>

#define SCREEN ((u8 *)0xC000)

/* Wait for the next vertical synchronisation. Works with and without the
   firmware. */
extern void wait_vsync(void);
