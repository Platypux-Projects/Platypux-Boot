// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 PlatypuxOS contributors
//!
//! 宿主侧的字体回归工具：把一个 TTC/TTF 里的若干字符渲染出来，只输出
//! 度量（包围盒 + 前进宽度），不输出像素。`tests/fontrender.sh` 拿它和
//! 提交在仓库里的期望值逐行比对。
//!
//! 单独编译（不加入 UEFI 目标）：`src/font/` 本身是 no_std 的，宿主上
//! 只要给一个 `Source` 实现（`MemSource`）就能跑。
//!
//! 用法：check <字体路径> <face 索引> <px>

#[path = "../../src/font/mod.rs"]
mod font;

use std::io::Write;

/// 覆盖的范围：ASCII 全量（拉丁走 local subr，最容易出错）、数字标点、
/// 常用汉字、假名、全角标点。"第/试/渲染"这几个是真实踩过坑的：
/// 它们的 charstring 栈深超过 CFF1 的 48（CFF2 默认上限是 513），专门
/// 盯着栈处理。
const CHARS: &str = concat!(
    "ABCDEFGHIJKLMNOPQRSTUVWXYZ",
    "abcdefghijklmnopqrstuvwxyz",
    "0123456789",
    " !\"#$%&'()*+,-./:;<=>?@[\\]^_`{|}~",
    "中文测试字体渲染你好世界日韩語",
    "第二项启动符号",
    "，。！？（）「」【】、；：",
    "あいうえおアイウエオ",
);

fn main() {
    let mut args = std::env::args().skip(1);
    let path = args.next().expect("usage: check <font> <face> <px>");
    let face: usize = args.next().expect("face").parse().expect("face");
    let px: i32 = args.next().expect("px").parse().expect("px");

    let data = std::fs::read(&path).expect("read font");
    let src = font::MemSource(&data);
    let face = font::Face::open(&src, face).expect("open font");

    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    for c in CHARS.chars() {
        let gid = face.glyph(c as u32);
        let mut s = font::raster::Scratch::new();
        match font::raster::render(&face, gid, px, &mut s) {
            // 第一列写成码位，而不是字符本身：空格之类的字符没法直接放
            // 在按空白切分的文本里。
            Some(b) => writeln!(
                out,
                "U+{:04X} {} {} {} {} {} {}",
                c as u32, gid, b.left, b.top, b.w, b.h, b.advance
            ),
            None => writeln!(out, "U+{:04X} {} - - - - -", c as u32, gid),
        }
        .expect("write");
    }
}
