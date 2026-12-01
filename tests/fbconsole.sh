#!/bin/sh
# SPDX-License-Identifier: Apache-2.0
# Copyright 2026 PlatypuxOS contributors
#
# 帧缓冲终端的端到端测试：在 OVMF 里真启一遍，把屏幕抓下来，再逐像素
# 检查"字到底画上去没有"。
#
# 为什么要抓屏：这个终端的全部意义就是不经过固件的 ConOut，正文只会出现在
# 像素里，串口日志看不见。所以这里只能对着截图断言。
#
# 用法：tests/fbconsole.sh
#      PB_TEST_TMP=/tmp/fbt tests/fbconsole.sh   # 留下产物好排查
# 前置：qemu-system-x86_64、OVMF、mtools、mkfs.vfat、python3、一个中文 TTC。
set -eu

ROOT=$(cd "$(dirname "$0")/.." && pwd)
# 调试时用 PB_TEST_TMP 指定目录，产物会留下来。
TMP=${PB_TEST_TMP:-$(mktemp -d)}
mkdir -p "$TMP"
IMG=$TMP/disk.img
SOCK=$TMP/mon.sock
SHOT=$TMP/shot.ppm
OUT=$TMP/out.txt

OVMF_CODE=${OVMF_CODE:-/usr/share/OVMF/OVMF_CODE.fd}
CJK=${PB_TEST_TTC:-/usr/share/fonts/google-noto-sans-cjk-fonts/NotoSansCJK-Regular.ttc}
LATIN=${PB_TEST_TTF:-/usr/share/fonts/adwaita-mono-fonts/AdwaitaMono-Regular.ttf}
CJK_VF=${PB_TEST_TTC_VF:-/usr/share/fonts/google-noto-sans-mono-cjk-vf-fonts/NotoSansMonoCJK-VF.ttc}
EMOJI=${PB_TEST_EMOJI:-/usr/share/fonts/google-noto-emoji-fonts/NotoEmoji-Regular.ttf}

fails=0
if [ -z "${PB_TEST_TMP:-}" ]; then
    trap 'rm -rf "$TMP"' EXIT
fi

for t in qemu-system-x86_64 mkfs.vfat mmd mcopy python3; do
    command -v "$t" >/dev/null 2>&1 || {
        echo "skip: missing $t"
        exit 0
    }
done
[ -f "$OVMF_CODE" ] || {
    echo "skip: OVMF firmware not found ($OVMF_CODE)"
    exit 0
}
[ -f "$CJK" ] || {
    echo "skip: no CJK font for the test ($CJK)"
    exit 0
}

check() {
    name=$1
    pattern=$2
    if grep -q "$pattern" "$OUT"; then
        printf '  PASS %-34s %s\n' "$name" "$pattern"
    else
        printf '  FAIL %-34s %s\n' "$name" "$pattern"
        sed 's/^/       | /' "$OUT" | tail -20
        fails=$((fails + 1))
    fi
}

echo "== building bootloader"
make -C "$ROOT" x86 >/dev/null

mkimage() {
    cfg=$1
    shift
    rm -f "$IMG"
    mkfs.vfat -C -n ESP "$IMG" 200000 >/dev/null
    mmd -i "$IMG" ::/EFI ::/EFI/BOOT ::/boot
    mcopy -i "$IMG" "$ROOT/build-x86/BOOTX64.EFI" ::/EFI/BOOT/BOOTX64.EFI
    # 剩下的参数是要放进 /boot 的文件（host 路径 名字 成对出现）。
    while [ $# -ge 2 ]; do
        mcopy -i "$IMG" "$1" "::/boot/$2"
        shift 2
    done
    mcopy -i "$IMG" "$cfg" ::/boot/boot.cfg
}

# 起 QEMU 抓屏。
#   $1 expect=yes：反复抓到画面"像有字且已经稳定"为止，抓不到返回非 0。
#      expect=no ：等固定时间拍一张就行，仅留作证据（走固件 ConOut 的用例
#                 只有 2 种颜色，用帧缓冲那套判据没有意义）。
#   $2 图形设备参数：默认 `-vga std`（OVMF 给一个 32bpp 的 GOP）；
#      virtio-gpu 用例传 `-vga none -device virtio-gpu-pci`——固件在这种
#      设备上拿不到 GOP，正好逼出自带的 virtio-gpu 驱动。
boot_and_shot() {
    expect=${1:-no}
    video=${2:--vga std}
    : >"$SHOT"
    : >"$OUT"
    rm -f "$SOCK"
    qemu-system-x86_64 \
        -machine q35 -cpu max -m 512 -no-reboot \
        -bios "$OVMF_CODE" \
        -drive file="$IMG",format=raw,if=virtio \
        $video -display none \
        -serial file:"$OUT" \
        -monitor unix:"$SOCK",server,nowait >/dev/null 2>&1 &
    qemu=$!

    n=0
    while [ ! -S "$SOCK" ] && [ "$n" -lt 100 ]; do
        sleep 0.1
        n=$((n + 1))
    done

    # 抓屏和分析都在 python 里：固件快慢不定，隔一会儿再抓一次，
    # 画面一达标就收工。
    rc=0
    python3 - "$SOCK" "$SHOT" "$expect" <<'PYEOF' || rc=$?
import socket, sys, time, collections

sock, shot, expect = sys.argv[1], sys.argv[2], sys.argv[3]


def dump():
    s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    s.connect(sock)
    time.sleep(0.2)
    try:
        s.recv(65536)
    except Exception:
        pass
    s.sendall(("screendump %s\n" % shot).encode())
    time.sleep(1.0)
    try:
        s.recv(65536)
    except Exception:
        pass
    s.close()


def report(path):
    """返回 (是否像有字, 描述)。背景取出现次数最多的颜色。"""
    data = open(path, 'rb').read()
    if not data.startswith(b'P6'):
        return False, "no PPM yet (%d bytes)" % len(data)
    i, fields = 2, []
    while len(fields) < 3:
        while data[i:i + 1].isspace():
            i += 1
        if data[i:i + 1] == b'#':
            while data[i:i + 1] not in (b'\n', b''):
                i += 1
            continue
        j = i
        while data[j:j + 1].isdigit():
            j += 1
        fields.append(int(data[i:j]))
        i = j
    w, h, _ = fields
    i += 1
    px = data[i:]
    if len(px) < w * h * 3:
        return False, "short pixel data"

    cnt = collections.Counter()
    for k in range(0, w * h * 3, 3):
        cnt[px[k:k + 3]] += 1
    bg = cnt.most_common(1)[0][0]

    ink = 0
    rows = [0] * h
    for y in range(h):
        base = y * w * 3
        c = 0
        for x in range(w):
            k = base + x * 3
            if px[k:k + 3] != bg:
                c += 1
        rows[y] = c
        ink += c

    # 文字的"行"：连续 4 行以上有墨迹算一条带
    bands, run = 0, 0
    for y in range(h):
        if rows[y]:
            run += 1
        elif run:
            if run >= 4:
                bands += 1
            run = 0
    if run >= 4:
        bands += 1

    ok = ink > 3000 and bands >= 5 and len(cnt) >= 8
    return ok, "size %dx%d, %d colours, bg=%s, ink %d px (%.2f%%), %d text bands" % (
        w, h, len(cnt), bg.hex(), ink, 100.0 * ink / (w * h), bands)


def ink_count(path):
    """只要墨迹总数，用来判断画面是不是还在半帧上。"""
    data = open(path, 'rb').read()
    i, fields = 2, []
    while len(fields) < 3:
        while data[i:i + 1].isspace():
            i += 1
        if data[i:i + 1] == b'#':
            while data[i:i + 1] not in (b'\n', b''):
                i += 1
            continue
        j = i
        while data[j:j + 1].isdigit():
            j += 1
        fields.append(int(data[i:j]))
        i = j
    w, h, _ = fields
    i += 1
    px = data[i:]
    cnt = collections.Counter()
    for k in range(0, w * h * 3, 3):
        cnt[px[k:k + 3]] += 1
    bg = cnt.most_common(1)[0][0]
    return sum(1 for k in range(0, w * h * 3, 3) if px[k:k + 3] != bg)


if expect != "yes":
    # 只留证据，不判定
    time.sleep(9)
    try:
        dump()
    except Exception:
        pass
    sys.exit(0)

ok, msg, first = False, "no frame", 0
for _ in range(14):
    time.sleep(1.5)
    try:
        dump()
    except Exception:
        continue
    ok, msg = report(shot)
    if ok:
        first = ink_count(shot)
        break

# 再抓一张：两次墨迹量差不多，说明重绘是"一口气画完"的，而不是永远
# 停在半帧上（整屏每秒重绘一次就会这样，屏幕上一直缺一块）。
stable = False
if ok:
    time.sleep(1.2)
    try:
        dump()
        again = ink_count(shot)
        stable = abs(again - first) <= max(first, again) * 0.15
        msg += ", reframe ink %d" % again
    except Exception:
        pass

if not ok:
    print("frame: " + msg + " (not a text frame)")
    sys.exit(1)
if not stable:
    print("frame: " + msg + " (still redrawing: second frame differs a lot)")
    sys.exit(1)
print("frame: " + msg)
sys.exit(0)
PYEOF

    kill "$qemu" 2>/dev/null || true
    wait "$qemu" 2>/dev/null || true
    return $rc
}

echo "== case 1: 帧缓冲上画菜单（TTC + CFF 轮廓）"
cat >"$TMP/boot.cfg" <<'EOF'
timeout = 30
default = 0
font = /boot/font.ttc
font_size = 20

entry "PlatypuxOS (native)" {
    protocol = native
    kernel = /boot/kernel.elf
}
entry "Second entry for the menu" {
    protocol = chainload
    kernel = /EFI/BOOT/missing.efi
}
EOF
mkimage "$TMP/boot.cfg" "$CJK" font.ttc
if boot_and_shot yes; then
    printf '  PASS %-34s framebuffer has text, redraw settled\n' "menu drawn"
else
    printf '  FAIL %-34s framebuffer looks blank or keeps flickering\n' "menu drawn"
    fails=$((fails + 1))
fi

echo "== case 2: console = efi 时退回固件 ConOut，串口里能看到状态行"
cat >"$TMP/boot.cfg" <<'EOF'
timeout = 0
default = 0
font = /boot/font.ttc
font_size = 20
console = efi

entry "PlatypuxOS (native)" {
    protocol = native
    kernel = /boot/kernel.elf
}
EOF
mkimage "$TMP/boot.cfg" "$CJK" font.ttc
boot_and_shot no
check "font was loaded" 'Display: /boot/font.ttc \[0/9\]'
check "console switched to firmware" 'backend=conout'
check "framebuffer is write-combining" 'fb=wc'

echo "== case 3: 没有字体就退回固件的 ConOut，不崩"
cat >"$TMP/boot.cfg" <<'EOF'
timeout = 0
default = 0

entry "PlatypuxOS (native)" {
    protocol = native
    kernel = /boot/kernel.elf
}
EOF
mkimage "$TMP/boot.cfg"
boot_and_shot no
check "falls back to ConOut" 'Console: firmware ConOut'

echo "== case 4: 默认三字体（拉丁 Adwaita + CJK Noto + emoji Noto）"
# 不写 font=：靠 /boot 下按默认名摆放的文件把三个角色都装上。
# console = efi 让 Display 行落在串口上，才好断言三份字体都认到了。
cat >"$TMP/boot.cfg" <<'EOF'
timeout = 0
default = 0
font_size = 20
console = efi

entry "PlatypuxOS (native)" {
    protocol = native
    kernel = /boot/kernel.elf
}
EOF
mkimage "$TMP/boot.cfg" "$LATIN" font.ttf "$CJK_VF" font-cjk.ttc "$EMOJI" font-emoji.ttf
boot_and_shot no
check "default latin font loaded" 'Display: /boot/font.ttf'
check "default cjk font loaded" 'fallback: cjk=/boot/font-cjk.ttc emoji=/boot/font-emoji.ttf'

echo "== case 5: gpu = virtio 时用自带的 virtio-gpu 驱动出画面"
# virtio-gpu 不提供 GOP 帧缓冲，固件在 `-vga none` 下也无显示输出可给：
# 画面必须完全由我们自己的驱动（PCI 枚举 → virtqueue → 2D 资源 →
# transfer/flush）画出来。抓屏判定沿用帧缓冲那套"有字且稳定"。
cat >"$TMP/boot.cfg" <<'EOF'
timeout = 30
default = 0
gpu = virtio
font_size = 20

entry "PlatypuxOS 中文启动 测试" {
    protocol = native
    kernel = /boot/kernel.elf
}
entry "Second entry for the menu" {
    protocol = chainload
    kernel = /EFI/BOOT/missing.efi
}
EOF
mkimage "$TMP/boot.cfg" "$LATIN" font.ttf "$CJK_VF" font-cjk.ttc "$EMOJI" font-emoji.ttf
if boot_and_shot yes "-vga none -device virtio-gpu-pci"; then
    printf '  PASS %-34s virtio-gpu framebuffer has text\n' "virtio menu drawn"
else
    printf '  FAIL %-34s virtio-gpu framebuffer blank or flickering\n' "virtio menu drawn"
    fails=$((fails + 1))
fi
check "virtio-gpu device found" 'virtio-gpu: scanout 0 is'

if [ "$fails" -ne 0 ]; then
    echo "FAILED: $fails"
    exit 1
fi
echo "ALL PASS"
