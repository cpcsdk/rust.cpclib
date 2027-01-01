#pragma once
/* Through the firmware: it has to be running. */
extern int putchar(unsigned char c) __firmware;
extern void puts(const char *text) __firmware;
