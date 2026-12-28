// SPDX-License-Identifier: GPL-3.0-or-later
// The static libstdc++ from a glibc 2.38+ system calls __isoc23_strtoul, which older glibc lacks.
// This file is C11 without _GNU_SOURCE, so strtoul here is the long-standing symbol. The only
// difference is C23's "0b" prefix, which libstdc++ never parses with it.
#include <stdlib.h>

__attribute__((visibility("hidden"))) unsigned long __isoc23_strtoul(const char *s, char **end, int base) {
    return strtoul(s, end, base);
}
