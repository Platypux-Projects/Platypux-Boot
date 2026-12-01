#!/bin/sh
# SPDX-License-Identifier: Apache-2.0
# Copyright 2026 PlatypuxOS contributors
#
# 端到端验签测试：造一张 FAT 镜像，签上内核/模块，在 OVMF 里真启一遍，
# 按启动日志判断放行还是拒绝。
#
# 用法：
#   tests/secureboot.sh            # 用 keys/ 下的密钥，跑全部用例
#   KEYS=/tmp/k tests/secureboot.sh
#
# 前置：qemu-system-x86_64、OVMF（含 secboot 版本）、mtools、mkfs.vfat。
# 没有 /dev/kvm 也能跑，只是慢一点。
set -eu

ROOT=$(cd "$(dirname "$0")/.." && pwd)
KEYS=${KEYS:-$ROOT/keys}
SIGN=$ROOT/tools/sign.sh
TMP=$(mktemp -d)
IMG=$TMP/disk.img
VARS=$TMP/vars.fd
OUT=$TMP/out.txt
TRUSTED=$ROOT/keys/trusted.sha256

OVMF_CODE=${OVMF_CODE:-/usr/share/OVMF/OVMF_CODE.secboot.fd}
OVMF_VARS=${OVMF_VARS:-/usr/share/OVMF/OVMF_VARS.fd}

fails=0
# 备份放在目标文件旁边而不是 $TMP：脚本被 Ctrl-C 或超时打断时 $TMP 会没，
# 而这里留下的 .orig 能让下一次运行把仓库的信任表还原回去。
BACKUP=$TRUSTED.orig
cleanup() {
    if [ -f "$BACKUP" ]; then
        mv -f "$BACKUP" "$TRUSTED"
    fi
    rm -rf "$TMP"
}
trap cleanup EXIT
trap 'exit 130' INT TERM

for t in qemu-system-x86_64 mkfs.vfat mmd mcopy; do
    command -v "$t" >/dev/null 2>&1 || {
        echo "skip: missing $t"
        exit 0
    }
done
[ -f "$OVMF_CODE" ] && [ -f "$OVMF_VARS" ] || {
    echo "skip: OVMF secboot firmware not found ($OVMF_CODE)"
    exit 0
}

# ---- 密钥与带信任表的引导器 -------------------------------------------------
if [ ! -f "$KEYS/db.crt" ]; then
    echo "== generating signing keys in $KEYS"
    KEYS=$KEYS "$SIGN" init >/dev/null
fi
[ -f "$BACKUP" ] || cp "$TRUSTED" "$BACKUP"
KEYS=$KEYS "$SIGN" trust >/dev/null
# KEYS 默认就是仓库里的 keys/，这时候两个路径是同一个文件，cp 会报"同一文件"。
[ "$KEYS/trusted.sha256" = "$TRUSTED" ] || cp "$KEYS/trusted.sha256" "$TRUSTED"

echo "== building bootloader with the test fingerprint"
make -C "$ROOT" x86 >/dev/null
cp "$OVMF_VARS" "$VARS"

# ---- 镜像 ------------------------------------------------------------------
KERNEL=$TMP/kernel.elf
cp "$ROOT/tests/ap/build-x86/ap-test.elf" "$KERNEL"
KEYS=$KEYS "$SIGN" sign "$KERNEL" >/dev/null

MODULE=$TMP/module.bin
printf 'platypux module payload\n' >"$MODULE"
KEYS=$KEYS "$SIGN" append "$MODULE" >/dev/null

mkimage() {
    rm -f "$IMG"
    mkfs.vfat -C -n BOOT "$IMG" 65536 >/dev/null
    mmd -i "$IMG" ::/EFI ::/EFI/BOOT ::/boot
    mcopy -i "$IMG" "$ROOT/build-x86/BOOTX64.EFI" ::/EFI/BOOT/BOOTX64.EFI
    mcopy -i "$IMG" "$KERNEL" ::/boot/kernel.elf
    [ -f "$KERNEL.sig" ] && mcopy -i "$IMG" "$KERNEL.sig" ::/boot/kernel.elf.sig
    [ -f "$MODULE" ] && mcopy -i "$IMG" "$MODULE" ::/boot/module.bin
    mcopy -i "$IMG" "$TMP/boot.cfg" ::/boot/boot.cfg
}

write_cfg() {
    {
        echo "timeout = 0"
        echo "default = 0"
        echo "$1"
        echo
        echo 'entry "secureboot" {'
        echo "    protocol = native"
        echo "    kernel = /boot/kernel.elf"
        echo "    kaslr = off"
        [ -n "${2:-}" ] && echo "    module = $2"
        echo '}'
    } >"$TMP/boot.cfg"
}

# boot 把启动日志写到 $OUT，退出码恒为 0（超时也算跑完）。
boot() {
    : >"$OUT"
    timeout 30 qemu-system-x86_64 \
        -machine q35 -cpu max -m 512 -no-reboot \
        -drive if=pflash,format=raw,readonly=on,file="$OVMF_CODE" \
        -drive if=pflash,format=raw,file="$VARS" \
        -drive file="$IMG",format=raw,if=virtio \
        -nographic -serial mon:stdio -monitor none >>"$OUT" 2>&1 || true
}

check() {
    name=$1
    pattern=$2
    if grep -q "$pattern" "$OUT"; then
        printf '  PASS %-34s %s\n' "$name" "$pattern"
    else
        printf '  FAIL %-34s %s\n' "$name" "$pattern"
        sed 's/^/       | /' "$OUT" | tail -12
        fails=$((fails + 1))
    fi
}

reject() {
    name=$1
    if grep -q 'signature check failed' "$OUT" && grep -q 'System halted' "$OUT"; then
        printf '  PASS %-34s refused\n' "$name"
    else
        printf '  FAIL %-34s expected a halt\n' "$name"
        sed 's/^/       | /' "$OUT" | tail -10
        fails=$((fails + 1))
    fi
}

echo "== case 1: unsigned kernel, verify=auto, Secure Boot off"
rm -f "$KERNEL.sig"
write_cfg ''
mkimage
boot
check "signature reported missing" 'unsigned, allowed'
check "kernel still boots" 'ap-test: payload entered'

echo "== case 2: signed kernel, verify=auto"
KEYS=$KEYS "$SIGN" sign "$KERNEL" >/dev/null
write_cfg ''
mkimage
boot
check "detached signature accepted" 'Verify /boot/kernel.elf: ok, detached cert'
check "kernel still boots" 'ap-test: payload entered'

echo "== case 3: tampered kernel, verify=auto"
printf 'X' | dd of="$KERNEL" bs=1 seek=2000 count=1 conv=notrunc 2>/dev/null
mkimage
boot
check "tampering detected" 'signature does not match the file'
reject "tampered kernel"
# 还原成干净的内核，后面几个用例还要用。
cp "$ROOT/tests/ap/build-x86/ap-test.elf" "$KERNEL"
KEYS=$KEYS "$SIGN" sign "$KERNEL" >/dev/null

echo "== case 4: unsigned kernel, verify=on"
rm -f "$KERNEL.sig"
write_cfg 'verify = on'
mkimage
boot
check "missing signature refused" 'no signature, refusing to boot'
reject "unsigned kernel under verify=on"
KEYS=$KEYS "$SIGN" sign "$KERNEL" >/dev/null

echo "== case 5: appended module signature, verify=on"
write_cfg 'verify = on' /boot/module.bin
mkimage
boot
check "appended module signature" 'Verify /boot/module.bin: ok, appended cert'
check "kernel boots with modules" 'ap-test: payload entered'

echo
if [ "$fails" -eq 0 ]; then
    echo "secureboot: all cases passed"
else
    echo "secureboot: $fails check(s) failed"
    exit 1
fi
