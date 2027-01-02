#pragma once
#include <stddef.h>
extern void *memcpy(void *to __reg(hl), const void *from __reg(de), size_t size __reg(bc))
    __clobbers(af, bc, de, hl);
extern void *memset(void *to __reg(hl), unsigned char value __reg(a), size_t size __reg(bc))
    __clobbers(af, bc, de, hl);
