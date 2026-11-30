# SPDX-License-Identifier: Apache-2.0
# Copyright 2026 PlatypuxOS contributors
CC       := clang
OBJDUMP  ?= llvm-objdump
OBJCOPY  ?= llvm-objcopy

X86_BUILD := build-x86
RV_BUILD  := build-rv

CFLAGS := -std=gnu11 -O2 -ffreestanding -fno-stack-protector -fpie -nostdlib -fuse-ld=lld
LDFLAGS := -nostdlib -Wl,-pie -Wl,--image-base=0 -Wl,-Bsymbolic \
	-Wl,--build-id=none -Wl,--pack-dyn-relocs=none -Wl,--no-undefined -Wl,-z,notext

X86_CFLAGS := --target=x86_64-unknown-none-elf -mno-red-zone
RV_CFLAGS  := --target=riscv64-unknown-elf -march=rv64gc -mabi=lp64 -mcmodel=medany -mno-relax

.PHONY: all clean

all: $(X86_BUILD)/ap-test.elf $(RV_BUILD)/ap-test.elf

$(X86_BUILD)/ap-test.elf: payload.c link-x86.ld
	@mkdir -p $(@D)
	$(CC) $(CFLAGS) $(X86_CFLAGS) -Wl,-T,link-x86.ld $(LDFLAGS) -o $@ payload.c

$(RV_BUILD)/ap-test.elf: payload.c link-rv.ld
	@mkdir -p $(@D)
	$(CC) $(CFLAGS) $(RV_CFLAGS) -Wl,-T,link-rv.ld $(LDFLAGS) -o $@ payload.c

clean:
	rm -rf $(X86_BUILD) $(RV_BUILD)
