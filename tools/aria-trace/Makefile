# Standalone manual target. Never install or auto-start from here.
ifndef DEVKITPRO
$(error Set DEVKITPRO to a devkitPro installation)
endif
NX := $(DEVKITPRO)/libnx
CC := $(DEVKITPRO)/devkitA64/bin/aarch64-none-elf-gcc
FLAGS := -O2 -Wall -Wextra -Werror -fPIE -mtp=soft -march=armv8-a+crc+crypto -D__SWITCH__ -I$(NX)/include
OUT := build/exefs

build/exefs.nsp: $(OUT)/main $(OUT)/main.npdm
	build_pfs0 $(OUT) $@

$(OUT)/main: build/trace.elf | $(OUT)
	elf2nso $< $@

build/trace.elf: main.c | $(OUT)
	$(CC) $(FLAGS) -specs=$(NX)/switch.specs $< -L$(NX)/lib -lnx -o $@

$(OUT)/main.npdm: trace.json | $(OUT)
	npdmtool $< $@

$(OUT):
	mkdir -p $@
