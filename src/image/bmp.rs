// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 PlatypuxOS contributors
//! 未压缩 BMP（24/32bpp、BITMAPINFOHEADER、自下而上）的兜底解码。
//! 主题里若不想带 JPEG/PNG，直接给一张 32bpp BMP 也能显示。

use super::Bitmap;

#[inline]
fn le16(d: &[u8], o: usize) -> Option<u16> {
    Some(u16::from_le_bytes([*d.get(o)?, *d.get(o + 1)?]))
}

#[inline]
fn le32(d: &[u8], o: usize) -> Option<u32> {
    Some(u32::from_le_bytes([
        *d.get(o)?,
        *d.get(o + 1)?,
        *d.get(o + 2)?,
        *d.get(o + 3)?,
    ]))
}

pub fn decode(data: &[u8]) -> Option<Bitmap> {
    if data.len() < 54 || &data[0..2] != b"BM" {
        return None;
    }
    let off = le32(data, 10)? as usize;
    let hdr = le32(data, 14)?;
    // 只认最常见的 40 字节头；OS/2 的 12 字节头没有压缩字段，直接放弃。
    if hdr < 40 {
        return None;
    }
    let w = le32(data, 18)? as i32;
    let h = le32(data, 22)? as i32;
    let planes = le16(data, 26)?;
    let bpp = le16(data, 28)?;
    let comp = le32(data, 30)?;
    if w <= 0 || h == 0 || planes != 1 || comp != 0 || !matches!(bpp, 24 | 32) {
        return None;
    }
    let top_down = h < 0;
    let (w, h) = (w as u32, h.unsigned_abs());
    let bpp = bpp as usize / 8;
    let stride = (w as usize * bpp + 3) & !3;
    if off > data.len() || stride.checked_mul(h as usize)? > data.len() - off {
        return None;
    }

    let mut out = Bitmap::new(w, h)?;
    for y in 0..h {
        let src_y = if top_down { y } else { h - 1 - y };
        let row = off + src_y as usize * stride;
        for x in 0..w {
            let p = row + x as usize * bpp;
            let b = *data.get(p)?;
            let g = *data.get(p + 1)?;
            let r = *data.get(p + 2)?;
            let a = if bpp == 4 { *data.get(p + 3)? } else { 255 };
            out.set(x, y, r, g, b, a);
        }
    }
    Some(out)
}
