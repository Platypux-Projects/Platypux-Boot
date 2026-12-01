#!/bin/sh
# SPDX-License-Identifier: Apache-2.0
# Copyright 2026 PlatypuxOS contributors
#
# 链式加载 / Windows 自动扫描的端到端测试：在 OVMF 里真启一遍，看引导器
# 有没有把控制权交给另一个 .EFI，以及有没有自己发现 \EFI\Microsoft\Boot\bootmgfw.efi。
#
# 用法：tests/chainload.sh
# 前置：qemu-system-x86_64、OVMF、mtools、mkfs.vfat、clang、lld-link。
set -eu

ROOT=$(cd "$(dirname "$0")/.." && pwd)
TMP=$(mktemp -d)
IMG=$TMP/disk.img
OUT=$TMP/out.txt

OVMF_CODE=${OVMF_CODE:-/usr/share/OVMF/OVMF_CODE.fd}

fails=0
trap 'rm -rf "$TMP"' EXIT

for t in qemu-system-x86_64 mkfs.vfat mmd mcopy clang lld-link; do
    command -v "$t" >/dev/null 2>&1 || {
        echo "skip: missing $t"
        exit 0
    }
done
[ -f "$OVMF_CODE" ] || {
    echo "skip: OVMF firmware not found ($OVMF_CODE)"
    exit 0
}

echo "== building bootloader"
make -C "$ROOT" x86 >/dev/null

echo "== building the stand-in for another boot manager"
clang -target x86_64-unknown-windows-gnu -ffreestanding -fno-stack-protector \
    -fshort-wchar -O2 -c "$ROOT/tests/chainload/stub.c" -o "$TMP/stub.o"
lld-link /subsystem:efi_application /entry:efi_main /nodefaultlib \
    /out:"$TMP/stub.efi" "$TMP/stub.o" >/dev/null 2>&1
[ -s "$TMP/stub.efi" ] || {
    echo "skip: cannot link an EFI stub"
    exit 0
}

mkimage() {
    rm -f "$IMG"
    mkfs.vfat -C -n ESP "$IMG" 65536 >/dev/null
    mmd -i "$IMG" ::/EFI ::/EFI/BOOT ::/EFI/Microsoft ::/EFI/Microsoft/Boot ::/boot
    mcopy -i "$IMG" "$ROOT/build-x86/BOOTX64.EFI" ::/EFI/BOOT/BOOTX64.EFI
    mcopy -i "$IMG" "$TMP/stub.efi" ::/EFI/Microsoft/Boot/bootmgfw.efi
    # 不要写成 `[ -f ... ] && mcopy`：最后一个命令失败会让整个函数返回非 0，
    # set -e 下直接就退出了。
    if [ -f "$TMP/boot.cfg" ]; then
        mcopy -i "$IMG" "$TMP/boot.cfg" ::/boot/boot.cfg
    fi
}

# 退出码恒为 0：超时也算跑完，结论交给日志。
boot() {
    : >"$OUT"
    timeout 15 qemu-system-x86_64 \
        -machine q35 -cpu max -m 512 -no-reboot \
        -bios "$OVMF_CODE" \
        -drive file="$IMG",format=raw,if=virtio \
        -nographic -serial mon:stdio -monitor none >>"$OUT" 2>&1 || true
}

check() {
    name=$1
    pattern=$2
    if grep -q "$pattern" "$OUT"; then
        printf '  PASS %-30s %s\n' "$name" "$pattern"
    else
        printf '  FAIL %-30s %s\n' "$name" "$pattern"
        sed 's/^/       | /' "$OUT" | tail -15
        fails=$((fails + 1))
    fi
}

# 反面断言：某个模式**不能**出现。设备路径拼错（比如 End 节点长度写成
# 0x0404）时，固件只会回 EFI_NOT_FOUND，然后我们悄悄退到"自己读进内存"，
# 一切照旧能跑——不专门盯住这条日志，路径拼错就永远发现不了。
check_absent() {
    name=$1
    pattern=$2
    if grep -q "$pattern" "$OUT"; then
        printf '  FAIL %-30s %s (should not appear)\n' "$name" "$pattern"
        sed 's/^/       | /' "$OUT" | tail -15
        fails=$((fails + 1))
    else
        printf '  PASS %-30s no "%s"\n' "$name" "$pattern"
    fi
}

echo "== case 1: Windows Boot Manager 是扫出来的，默认条目指向它"
cat >"$TMP/boot.cfg" <<'EOF'
timeout = 2
default = 1

entry "not the point" {
    protocol = chainload
    kernel = /EFI/BOOT/missing.efi
}
EOF
mkimage
boot
check "menu shows both entries" 'Entries: 2, default: 1'
check "windows was found" 'Found Windows Boot Manager at /EFI/Microsoft/Boot/bootmgfw.efi'
check "chainload started" 'Chainloading /EFI/Microsoft/Boot/bootmgfw.efi'
check "the other image really ran" 'PLATYPUX-CHAINLOAD-STUB'
check "control went back to firmware" 'Returning to firmware'
check_absent "firmware opened it by path" 'by path failed'

echo "== case 2: 关掉扫描，配置里直接写一条 chainload"
cat >"$TMP/boot.cfg" <<'EOF'
timeout = 0
default = 0
scan = off

entry "windows" {
    protocol = chainload
    kernel = /EFI/Microsoft/Boot/bootmgfw.efi
}
EOF
mkimage
boot
check "scan=off keeps one entry" 'Entries: 1, default: 0'
check "explicit chainload ran" 'PLATYPUX-CHAINLOAD-STUB'
if grep -q 'Found Windows Boot Manager' "$OUT"; then
    printf '  FAIL %-30s scan should be off\n' "scan=off"
    fails=$((fails + 1))
else
    printf '  PASS %-30s %s\n' "scan=off" "nothing scanned"
fi

echo "== case 3: 连 boot.cfg 都没有，靠扫描也能进 Windows"
rm -f "$TMP/boot.cfg"
mkimage
boot
check "no config is not fatal" 'No boot.cfg found, scanning'
check "scanned entry boots" 'PLATYPUX-CHAINLOAD-STUB'

echo
if [ "$fails" -eq 0 ]; then
    echo "chainload: all cases passed"
else
    echo "chainload: $fails check(s) failed"
    exit 1
fi
