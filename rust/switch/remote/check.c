#include "abi.h"

_Static_assert(sizeof(void *) == 8 && sizeof(size_t) == 8, "Expected Switch LP64");
_Static_assert(sizeof(int) == 4 && sizeof(bool) == 1 && sizeof(uint16_t) == 2,
               "Unexpected C scalar ABI");

int main(void) { return 0; }
