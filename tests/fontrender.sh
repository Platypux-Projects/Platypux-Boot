#!/bin/sh
# SPDX-License-Identifier: Apache-2.0
# Copyright 2026 PlatypuxOS contributors
#
# 字体/光栅化的宿主侧回归：把若干字符渲染一遍，比对包围盒和前进宽度。
#
# 期望值是怎么来的：先和 fontTools（CFF 与 glyf 都走它自己的解释器）逐个
# 字符对齐过一遍，确认没有偏差，才把结果钉在这里。所以这个测试挂掉时，
# 十有八九是真的回归，不是"参考值本身错了"。
#
# 两条路径都覆盖：
#   * NotoSansCJK 是 OTTO/CFF，走 Type 2 charstring（含 local/global subr）；
#   * NotoSansMonoCJK-VF 是 CFF2（OpenType 可变字体）：INDEX 的 count 是
#     Card32、Top DICT 是裸 DICT、blend 只留默认值——这条路径最容易回归；
#   * AdwaitaMono 是 TrueType，走 glyf（简单字形 + 复合字形）。
#
# 用法：tests/fontrender.sh
#      PB_REGEN=1 tests/fontrender.sh   # 换字体版本后重新生成期望值
set -eu

ROOT=$(cd "$(dirname "$0")/.." && pwd)
GOLD=$ROOT/tests/fontrender
TMP=$(mktemp -d)
trap 'rm -rf "$TMP"' EXIT

fails=0

command -v rustc >/dev/null 2>&1 || {
    echo "skip: no rustc"
    exit 0
}

echo "== building the host-side checker"
# 这个工具只编进 src/font 的一部分，用不到的接口不报警告。
rustc --edition 2021 -O -A dead_code -o "$TMP/check" "$GOLD/check.rs" 2>&1 | grep -v '^$' || true
[ -x "$TMP/check" ] || {
    echo "FAIL: cannot build check.rs"
    exit 1
}

# 一个用例：字体文件 + 集合序号 + 期望值文件
check() {
    name=$1
    font=$2
    face=$3
    golden=$4

    if [ ! -f "$font" ]; then
        printf '  skip %-24s %s\n' "$name" "(no $font)"
        return
    fi

    if [ -n "${PB_REGEN:-}" ]; then
        "$TMP/check" "$font" "$face" 16 >"$golden"
        printf '  REGEN %-23s %s\n' "$name" "$(wc -l <"$golden") glyphs"
        return
    fi

    "$TMP/check" "$font" "$face" 16 >"$TMP/out.txt" 2>"$TMP/err.txt" || {
        printf '  FAIL %-24s renderer crashed\n' "$name"
        sed 's/^/       | /' "$TMP/err.txt" | tail -5
        fails=$((fails + 1))
        return
    }

    if diff -u "$golden" "$TMP/out.txt" >"$TMP/diff.txt" 2>&1; then
        printf '  PASS %-24s %s glyphs match\n' "$name" "$(wc -l <"$golden")"
    else
        printf '  FAIL %-24s metrics changed\n' "$name"
        sed 's/^/       | /' "$TMP/diff.txt" | head -20
        echo "       (字体版本变了就先跑 PB_REGEN=1 $0)"
        fails=$((fails + 1))
    fi
}

echo "== CFF 轮廓（TTC，Type 2 charstring）"
check "noto-sans-cjk-sc" \
    "${PB_TEST_TTC:-/usr/share/fonts/google-noto-sans-cjk-fonts/NotoSansCJK-Regular.ttc}" \
    2 "$GOLD/noto-sans-cjk16.txt"

echo "== CFF2 轮廓（可变字体 TTC，blend 只取默认实例）"
check "noto-sans-mono-cjk-vf" \
    "${PB_TEST_TTC_VF:-/usr/share/fonts/google-noto-sans-mono-cjk-vf-fonts/NotoSansMonoCJK-VF.ttc}" \
    2 "$GOLD/noto-sans-mono-cjk-vf16.txt"

echo "== TrueType 轮廓（glyf）"
check "adwaita-mono" \
    "${PB_TEST_TTF:-/usr/share/fonts/adwaita-mono-fonts/AdwaitaMono-Regular.ttf}" \
    0 "$GOLD/adwaita-mono16.txt"

if [ "$fails" -ne 0 ]; then
    echo "FAILED: $fails"
    exit 1
fi
echo "ALL PASS"
