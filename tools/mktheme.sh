#!/usr/bin/env bash
# SPDX-License-Identifier: Apache-2.0
# Copyright 2026 PlatypuxOS contributors
#
# 把一张壁纸装进默认主题。
#
#   tools/mktheme.sh                       # 用外层目录的 ./background.jpg
#   tools/mktheme.sh ~/Pictures/wall.jpg   # 换一张
#   tools/mktheme.sh src.jpg out.jpg       # 指定输出
#
# 为什么要转：引导器里的 JPEG 解码器只支持 baseline（SOF0），而相机、
# 图库导出的多为 progressive（SOF2）。这里统一重编码成 baseline，
# 并等比裁成 1920x1080（1080p 主题的参考分辨率，缩放由引导器负责）。
#
# 需要 ImageMagick（magick 或 convert）与 python3。

set -euo pipefail

script_dir=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
repo_root=$(cd "$script_dir/.." && pwd)
outer_root=$(dirname "$repo_root")

src=${1:-$outer_root/background.jpg}
dst=${2:-$repo_root/themes/default/background.jpg}

[[ -f $src ]] || { echo "mktheme: no such wallpaper: $src" >&2; exit 1; }
mkdir -p "$(dirname "$dst")"

if command -v magick >/dev/null 2>&1; then
    M=magick
elif command -v convert >/dev/null 2>&1; then
    M=convert
else
    echo "mktheme: ImageMagick required (magick / convert)" >&2
    exit 1
fi

"$M" "$src" \
    -auto-orient \
    -resize 1920x1080^ -gravity center -extent 1920x1080 \
    -interlace none -sampling-factor 4:2:0 -quality 92 \
    -depth 8 \
    "$dst"

# 校验产物确实是 baseline。SOF2（progressive）在这里必须被挡住，
# 否则引导器会静默跳过壁纸，只留一块纯色桌面。
python3 - "$dst" <<'PY'
import struct, sys

d = open(sys.argv[1], 'rb').read()
if d[:2] != b'\xff\xd8':
    sys.exit('mktheme: output is not a JPEG')
i = 2
while i < len(d) - 1:
    if d[i] != 0xff:
        i += 1
        continue
    m = d[i + 1]
    if m in (0xd8, 0xd9) or 0xd0 <= m <= 0xd7:
        i += 2
        continue
    n = struct.unpack('>H', d[i + 2:i + 4])[0]
    if m in (0xc0, 0xc1, 0xc2):
        _, h, w, nc = struct.unpack('>BHHB', d[i + 4:i + 10])
        kind = {0xc0: 'baseline', 0xc1: 'extended', 0xc2: 'progressive'}[m]
        print(f'mktheme: {w}x{h}, {nc} components, {kind} JPEG -> {sys.argv[1]}')
        if m == 0xc2:
            sys.exit('mktheme: progressive JPEG produced, bootloader cannot decode it')
        break
    if m == 0xda:
        break
    i += 2 + n
PY
