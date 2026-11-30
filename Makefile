# SPDX-License-Identifier: Apache-2.0
# Copyright 2026 PlatypuxOS contributors
CC      := clang
LD      := ld.lld
OBJCOPY ?= llvm-objcopy
CARGO   ?= cargo

X86_TARGET ?= x86_64-unknown-none
RV_TARGET  ?= riscv64imac-unknown-none-elf

X86_BUILD := build-x86
RV_BUILD  := build-rv

export CARGO_TARGET_DIR := $(CURDIR)/build/cargo
CARGO_OUT := $(CARGO_TARGET_DIR)

X86_LIB := $(X86_BUILD)/bootloader-x86_64.a
RV_LIB  := $(RV_BUILD)/bootloader-riscv64.a

X86_ELF := $(X86_BUILD)/platypux-boot.elf
RV_ELF  := $(RV_BUILD)/platypux-boot.elf
X86_EFI := $(X86_BUILD)/BOOTX64.EFI
RV_EFI  := $(RV_BUILD)/BOOTRISCV64.EFI
X86_BIOS := $(X86_BUILD)/bios.bin

X86_ASFLAGS := \
	--target=x86_64-unknown-none-elf \
	-ffreestanding -fno-builtin -fno-stack-protector -fPIE \
	-fno-asynchronous-unwind-tables -fno-unwind-tables \
	-mno-red-zone

RV_ASFLAGS := \
	--target=riscv64-unknown-elf \
	-march=rv64gc -mabi=lp64 -mcmodel=medany \
	-fno-builtin -fno-stack-protector -fPIE \
	-fno-asynchronous-unwind-tables -fno-unwind-tables

COMMON_LDFLAGS := \
	-nostdlib \
	-fuse-ld=lld \
	-Wl,-pie \
	-Wl,--image-base=0 \
	-Wl,-Bsymbolic \
	-Wl,--build-id=none \
	-Wl,--gc-sections \
	-Wl,--pack-dyn-relocs=none \
	-Wl,--no-undefined \
	-Wl,-z,notext

X86_LDFLAGS := $(COMMON_LDFLAGS) --target=x86_64-unknown-none-elf
RV_LDFLAGS  := $(COMMON_LDFLAGS) --target=riscv64-unknown-elf \
	-march=rv64gc -mabi=lp64 -mcmodel=medany

X86_OBJS := \
	$(X86_BUILD)/obj/pe.o \
	$(X86_BUILD)/obj/start.o \
	$(X86_BUILD)/obj/jump.o \
	$(X86_BUILD)/obj/ap_trampoline.o

RV_OBJS := \
	$(RV_BUILD)/obj/pe.o \
	$(RV_BUILD)/obj/start.o \
	$(RV_BUILD)/obj/ap_trampoline.o

.PHONY: all x86 rv lib bios clean env

all: x86 rv

x86: $(X86_EFI)
rv:  $(RV_EFI)

lib: $(X86_LIB) $(RV_LIB)

bios: $(X86_BIOS)

env:
	@echo "rustc   : $$(rustc --version)"
	@echo "cargo   : $$(cargo --version)"
	@echo "clang   : $$( $(CC) --version | head -1 )"
	@echo "ld.lld  : $$( $(LD) --version | head -1 )"
	@echo "objcopy : $$( $(OBJCOPY) --version | head -1 )"

RUST_SRCS := \
	Cargo.toml \
	Cargo.lock \
	.cargo/config.toml \
	$(sort $(shell find src -name '*.rs'))

X86_STAMP := $(X86_BUILD)/.rust.stamp
RV_STAMP  := $(RV_BUILD)/.rust.stamp

X86_CARGO_LIB := $(CARGO_OUT)/$(X86_TARGET)/release/libbootloader.a
RV_CARGO_LIB  := $(CARGO_OUT)/$(RV_TARGET)/release/libbootloader.a

X86_COPY = cmp -s $(X86_CARGO_LIB) $(X86_LIB) || { cp -f $(X86_CARGO_LIB) $(X86_LIB); echo "  A    $(X86_LIB)"; }
RV_COPY  = cmp -s $(RV_CARGO_LIB)  $(RV_LIB)  || { cp -f $(RV_CARGO_LIB)  $(RV_LIB);  echo "  A    $(RV_LIB)"; }

$(X86_BUILD) $(RV_BUILD) $(X86_BUILD)/obj $(RV_BUILD)/obj:
	@mkdir -p $@

$(X86_STAMP): $(RUST_SRCS) | $(X86_BUILD)
	$(CARGO) build --release --target $(X86_TARGET)
	@echo "$(X86_TARGET)" > $@
	@$(X86_COPY)

$(RV_STAMP): $(RUST_SRCS) | $(RV_BUILD)
	$(CARGO) build --release --target $(RV_TARGET)
	@echo "$(RV_TARGET)" > $@
	@$(RV_COPY)

$(X86_LIB): $(X86_STAMP)
	@$(X86_COPY)

$(RV_LIB): $(RV_STAMP)
	@$(RV_COPY)

$(X86_BUILD)/obj/pe.o: asm/pe.S Makefile | $(X86_BUILD)/obj
	$(CC) $(X86_ASFLAGS) -c $< -o $@

$(X86_BUILD)/obj/start.o: asm/x86_64/start.S Makefile | $(X86_BUILD)/obj
	$(CC) $(X86_ASFLAGS) -c $< -o $@

$(X86_BUILD)/obj/jump.o: asm/x86_64/jump.S Makefile | $(X86_BUILD)/obj
	$(CC) $(X86_ASFLAGS) -c $< -o $@

$(X86_BUILD)/obj/ap_trampoline.o: asm/x86_64/ap_trampoline.S Makefile | $(X86_BUILD)/obj
	$(CC) $(X86_ASFLAGS) -c $< -o $@

$(RV_BUILD)/obj/pe.o: asm/pe.S Makefile | $(RV_BUILD)/obj
	$(CC) $(RV_ASFLAGS) -c $< -o $@

$(RV_BUILD)/obj/start.o: asm/riscv64/start.S Makefile | $(RV_BUILD)/obj
	$(CC) $(RV_ASFLAGS) -c $< -o $@

$(RV_BUILD)/obj/ap_trampoline.o: asm/riscv64/ap_trampoline.S Makefile | $(RV_BUILD)/obj
	$(CC) $(RV_ASFLAGS) -c $< -o $@

$(X86_ELF): $(X86_OBJS) $(X86_LIB) link/x86_64.ld
	$(CC) $(X86_LDFLAGS) -Wl,-T,link/x86_64.ld -o $@ $(X86_OBJS) $(X86_LIB)

$(X86_EFI): $(X86_ELF)
	$(OBJCOPY) -O binary $< $@
	@printf '  EFI  %s  %s bytes\n' "$@" "$$(wc -c < $@)"

$(RV_ELF): $(RV_OBJS) $(RV_LIB) link/riscv64.ld
	$(CC) $(RV_LDFLAGS) -Wl,-T,link/riscv64.ld -o $@ $(RV_OBJS) $(RV_LIB)

$(RV_EFI): $(RV_ELF)
	$(OBJCOPY) -O binary $< $@
	@printf '  EFI  %s  %s bytes\n' "$@" "$$(wc -c < $@)"

$(X86_BUILD)/obj/bios.o: asm/x86_64/bios.S Makefile | $(X86_BUILD)/obj
	$(CC) $(X86_ASFLAGS) -c $< -o $@

$(X86_BIOS): $(X86_BUILD)/obj/bios.o link/bios-x86_64.ld
	$(LD) -T link/bios-x86_64.ld --oformat=binary -o $@ $<
	@size=$$(wc -c < $@); \
		if [ "$$size" -ne 2048 ]; then \
			echo "bios.bin size $$size != 2048" >&2; exit 1; \
		fi

clean:
	rm -rf build $(X86_BUILD) $(RV_BUILD) $(CARGO_TARGET_DIR)
