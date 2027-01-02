#pragma once
#include <cpc/types.h>

/* `load_file` of <cpc/files.h>, for a machine without the firmware. The motor stays on,
   to load the next file faster. */
extern u16 arkos_load_file(const char *name __reg(hl), void *to __reg(de)) __bare;

/* Stop the motor, after the last file */
extern void arkos_stop(void) __bare;
