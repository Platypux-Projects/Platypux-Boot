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

# 签名密钥目录与工具，见 tools/sign.sh 与 docs/secureboot.md
KEYS  ?= keys
SIGN  := tools/sign.sh
EFIDB := tools/efidb.py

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

.PHONY: all x86 rv lib bios clean env keys sign sign-install sign-install-dry \
	sign-install-files db-esl sign-remove sign-remove-dry sign-factory-keys \
	sign-factory-keys-dry

all: x86 rv

x86: $(X86_EFI)
rv:  $(RV_EFI)

lib: $(X86_LIB) $(RV_LIB)

bios: $(X86_BIOS)

# 生成签名密钥，并把证书指纹写进 $(KEYS)/trusted.sha256（只需做一次）
keys:
	KEYS=$(KEYS) $(SIGN) init

# 用 sbsign 给两个 EFI 产物签名，输出 *-signed.EFI，不覆盖未签名的那份
sign: x86 rv
	KEYS=$(KEYS) $(SIGN) efi $(X86_EFI) $(X86_BUILD)/BOOTX64-signed.EFI
	KEYS=$(KEYS) $(SIGN) efi $(RV_EFI) $(RV_BUILD)/BOOTRISCV64-signed.EFI

# 装到本机：签 EFI → 拷进 ESP → enroll 证书 → 清掉旧的 PlatypuxBoot。
# 要写 ESP 和固件变量，必须 root；以 sudo 跑完之后把构建产物还给调用者，
# 免得下次普通用户编译时碰到 root 属主的中间文件。
sign-install:
	@if [ "$$(id -u)" != 0 ]; then \
		echo "需要 root 权限写 ESP 和固件变量：sudo make sign-install" >&2; \
		exit 1; \
	fi
	@$(MAKE) --no-print-directory sign
	KEYS=$(KEYS) $(SIGN) install --boot-entry
	@if [ -n "$$SUDO_UID" ]; then \
		chown -R "$$SUDO_UID:$$SUDO_GID" $(X86_BUILD) $(RV_BUILD) $(CARGO_TARGET_DIR) 2>/dev/null || true; \
	fi

# 只把文件装进 ESP，不碰固件变量：db 走固件设置页"从文件载入"，见 db-esl。
# 故意不重新签名，直接复用 db-esl 刚签出来的那两份，db 里的哈希才对得上。
sign-install-files:
	@if [ "$$(id -u)" != 0 ]; then \
		echo "需要 root 权限写 ESP：sudo make sign-install-files" >&2; \
		exit 1; \
	fi
	KEYS=$(KEYS) $(SIGN) install --no-enroll
	@if [ -n "$$SUDO_UID" ]; then \
		chown -R "$$SUDO_UID:$$SUDO_GID" $(X86_BUILD) $(RV_BUILD) $(CARGO_TARGET_DIR) 2>/dev/null || true; \
	fi

# 给固件设置页用的 db 文件：厂商证书（dbDefault）打底，再放我们的签名证书
# 和当前两个 EFI 的 SHA256。固件只认 EFI Signature List，不认 PEM 证书。
# 证书条目保证重签之后照样能起；哈希条目只是给"只看哈希"的固件兜底，
# 重新编译/重签之后哈希就变了，得重跑本目标、在设置页重新载入一次。
db-esl: sign
	$(EFIDB) esl --base dbDefault --x509 $(KEYS)/db.crt \
		--sha256 $(X86_BUILD)/BOOTX64-signed.EFI $(RV_BUILD)/BOOTRISCV64-signed.EFI \
		-o $(KEYS)/db.dbx

# 只看会做什么，不碰磁盘和固件变量。不需要 root。
sign-install-dry: sign
	KEYS=$(KEYS) $(SIGN) install --dry-run --boot-entry

# 从本机撤掉：ESP 上的目录退休 → 删指向它的启动项 → 删 db 里的证书。
# 不碰构建产物，所以不依赖 x86/rv，也不用 chown 回来。
sign-remove:
	@if [ "$$(id -u)" != 0 ]; then \
		echo "需要 root 权限写 ESP 和固件变量：sudo make sign-remove" >&2; \
		exit 1; \
	fi
	KEYS=$(KEYS) $(SIGN) remove

sign-remove-dry:
	KEYS=$(KEYS) $(SIGN) remove --dry-run

# 把固件自带的出厂 PK/KEK/dbx 装回去，机器才可能离开 SetupMode=1。
# 只动 PK/KEK/dbx，不碰 db：db 里已经有签发证书了，Secure Boot 一开就能用。
sign-factory-keys:
	@if [ "$$(id -u)" != 0 ]; then \
		echo "需要 root 权限写固件变量：sudo make sign-factory-keys" >&2; \
		exit 1; \
	fi
	$(EFIDB) factory

sign-factory-keys-dry:
	$(EFIDB) --dry-run factory

env:
	@echo "rustc   : $$(rustc --version)"
	@echo "cargo   : $$(cargo --version)"
	@echo "clang   : $$( $(CC) --version | head -1 )"
	@echo "ld.lld  : $$( $(LD) --version | head -1 )"
	@echo "objcopy : $$( $(OBJCOPY) --version | head -1 )"

RUST_SRCS := \
	Cargo.toml \
	.cargo/config.toml \
	$(sort $(shell find src -name '*.rs')) \
	$(KEYS)/trusted.sha256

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
