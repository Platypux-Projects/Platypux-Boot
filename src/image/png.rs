// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 PlatypuxOS contributors
//!
//! PNG 解码：8 位、非隔行、颜色类型 0/2/3/4/6，输出 RGBA8888。
//!
//! 自己实现 inflate（stored / fixed / dynamic Huffman）是因为引导器没有
//! 依赖，也不能链接 zlib。主题里那些带 alpha 的图标、高亮条都是 PNG，
//! 有这一层才能直接复用 grub2-themes 的素材。

use super::Bitmap;
use crate::efi::memory;

/// 池内存里的一块字节缓冲，Drop 时释放。
struct Buf {
    ptr: *mut u8,
    len: usize,
}

impl Buf {
    fn new(len: usize) -> Option<Buf> {
        if len == 0 || len > 128 * 1024 * 1024 {
            return None;
        }
        let ptr = memory::alloc_pool(len)?;
        unsafe { core::ptr::write_bytes(ptr, 0, len) };
        Some(Buf { ptr, len })
    }

    fn as_mut_slice(&mut self) -> &mut [u8] {
        unsafe { core::slice::from_raw_parts_mut(self.ptr, self.len) }
    }
}

impl Drop for Buf {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            memory::free_pool(self.ptr);
            self.ptr = core::ptr::null_mut();
        }
    }
}

#[derive(Clone, Copy)]
struct Huff {
    counts: [u16; 16],
    symbols: [u16; 288],
}

impl Huff {
    const EMPTY: Huff = Huff {
        counts: [0; 16],
        symbols: [0; 288],
    };

    /// 从每个符号的码长构造 canonical 表。`decode` 用的累积算法要求
    /// 同一长度的符号按符号序连续存放。
    fn build(lengths: &[u8]) -> Option<Huff> {
        let mut h = Huff::EMPTY;
        for &l in lengths {
            if l > 15 {
                return None;
            }
            if l > 0 {
                h.counts[l as usize - 1] += 1;
            }
        }
        let mut next = [0usize; 16];
        let mut at = 0usize;
        for l in 1..=16 {
            next[l - 1] = at;
            at += h.counts[l - 1] as usize;
        }
        for (sym, &l) in lengths.iter().enumerate() {
            if l == 0 {
                continue;
            }
            let p = next[l as usize - 1];
            if p >= h.symbols.len() || sym > u16::MAX as usize {
                return None;
            }
            h.symbols[p] = sym as u16;
            next[l as usize - 1] += 1;
        }
        Some(h)
    }

    fn decode(&self, b: &mut Bits) -> Option<u16> {
        let mut code = 0i32;
        let mut first = 0i32;
        let mut index = 0usize;
        for l in 0..16 {
            code = (code << 1) | b.bits(1)? as i32;
            let count = self.counts[l] as i32;
            if code - first < count {
                let i = index + (code - first) as usize;
                return if i < self.symbols.len() {
                    Some(self.symbols[i])
                } else {
                    None
                };
            }
            index += count as usize;
            first = (first + count) << 1;
        }
        None
    }
}

/// deflate 位流：字节内低位在前，Huffman 码按 MSB 优先逐位累积。
struct Bits<'a> {
    d: &'a [u8],
    p: usize,
    buf: u32,
    n: u32,
}

impl<'a> Bits<'a> {
    fn new(d: &'a [u8]) -> Self {
        Bits {
            d,
            p: 0,
            buf: 0,
            n: 0,
        }
    }

    fn bits(&mut self, need: u32) -> Option<u32> {
        while self.n < need {
            let byte = *self.d.get(self.p)? as u32;
            self.p += 1;
            self.buf |= byte << self.n;
            self.n += 8;
        }
        let v = self.buf & ((1u32 << need) - 1);
        self.buf >>= need;
        self.n -= need;
        Some(v)
    }

    /// 对齐到字节边界：丢掉当前字节剩下的位，把预读进去的整字节退回去。
    fn align_byte(&mut self) {
        let whole = (self.n / 8) as usize;
        self.p = self.p.saturating_sub(whole);
        self.buf = 0;
        self.n = 0;
    }

    fn byte(&mut self) -> Option<u8> {
        let v = *self.d.get(self.p)?;
        self.p += 1;
        Some(v)
    }
}

const LEN_BASE: [u16; 29] = [
    3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99,
    115, 131, 163, 195, 227, 258,
];
const LEN_EXTRA: [u8; 29] = [
    0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
];
const DIST_BASE: [u16; 30] = [
    1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537,
    2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577,
];
const DIST_EXTRA: [u8; 30] = [
    0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12,
    12, 13, 13,
];
const CL_ORDER: [usize; 19] = [
    16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
];

fn fixed_tables() -> (Huff, Huff) {
    let mut lit = [0u8; 288];
    lit[..=143].fill(8);
    lit[144..=255].fill(9);
    lit[256..=279].fill(7);
    lit[280..=287].fill(8);
    let dist = [5u8; 32];
    (Huff::build(&lit).unwrap_or(Huff::EMPTY), Huff::build(&dist).unwrap_or(Huff::EMPTY))
}

fn dynamic_tables(b: &mut Bits) -> Option<(Huff, Huff)> {
    let hlit = b.bits(5)? as usize + 257;
    let hdist = b.bits(5)? as usize + 1;
    let hclen = b.bits(4)? as usize + 4;
    if hlit > 286 || hdist > 30 {
        return None;
    }
    let mut cl = [0u8; 19];
    for i in 0..hclen {
        cl[CL_ORDER[i]] = b.bits(3)? as u8;
    }
    let clh = Huff::build(&cl)?;

    let mut lengths = [0u8; 288 + 32];
    let total = hlit + hdist;
    let mut i = 0usize;
    while i < total {
        let sym = clh.decode(b)?;
        match sym {
            0..=15 => {
                lengths[i] = sym as u8;
                i += 1;
            }
            16 => {
                let prev = if i > 0 { lengths[i - 1] } else { 0 };
                let n = b.bits(2)? as usize + 3;
                if i + n > total {
                    return None;
                }
                for _ in 0..n {
                    lengths[i] = prev;
                    i += 1;
                }
            }
            17 => {
                let n = b.bits(3)? as usize + 3;
                if i + n > total {
                    return None;
                }
                i += n;
            }
            18 => {
                let n = b.bits(7)? as usize + 11;
                if i + n > total {
                    return None;
                }
                i += n;
            }
            _ => return None,
        }
    }
    let lit = Huff::build(&lengths[..hlit])?;
    let dist = Huff::build(&lengths[hlit..total])?;
    Some((lit, dist))
}

fn push(out: &mut [u8], at: &mut usize, v: u8) -> Option<()> {
    if *at >= out.len() {
        return None;
    }
    out[*at] = v;
    *at += 1;
    Some(())
}

fn inflate_block(b: &mut Bits, out: &mut [u8], at: &mut usize, lit: &Huff, dist: &Huff) -> Option<()> {
    loop {
        let sym = lit.decode(b)?;
        if sym < 256 {
            push(out, at, sym as u8)?;
        } else if sym == 256 {
            return Some(());
        } else {
            let li = sym as usize - 257;
            if li >= LEN_BASE.len() {
                return None;
            }
            let len = LEN_BASE[li] as usize + b.bits(LEN_EXTRA[li] as u32)? as usize;
            let ds = dist.decode(b)? as usize;
            if ds >= DIST_BASE.len() {
                return None;
            }
            let distance = DIST_BASE[ds] as usize + b.bits(DIST_EXTRA[ds] as u32)? as usize;
            if distance == 0 || distance > *at {
                return None;
            }
            for _ in 0..len {
                let v = out[*at - distance];
                push(out, at, v)?;
            }
        }
    }
}

/// 解一个 zlib 流（跳过 2 字节头和末尾 adler32，不校验校验和）。
fn inflate(data: &[u8], expected: usize) -> Option<Buf> {
    if data.len() < 2 || (data[0] & 0x0f) != 8 {
        return None;
    }
    let mut out = Buf::new(expected)?;
    let mut at = 0usize;
    let mut b = Bits::new(&data[2..]);
    let dst = out.as_mut_slice();
    loop {
        let last = b.bits(1)?;
        let kind = b.bits(2)?;
        match kind {
            0 => {
                b.align_byte();
                let lo = b.byte()? as usize;
                let hi = b.byte()? as usize;
                let len = lo | (hi << 8);
                let nlo = b.byte()? as usize;
                let nhi = b.byte()? as usize;
                if (len ^ 0xffff) != (nlo | (nhi << 8)) {
                    return None;
                }
                for _ in 0..len {
                    push(dst, &mut at, b.byte()?)?;
                }
            }
            1 | 2 => {
                let (lit, dist) = if kind == 1 {
                    fixed_tables()
                } else {
                    dynamic_tables(&mut b)?
                };
                inflate_block(&mut b, dst, &mut at, &lit, &dist)?;
            }
            _ => return None,
        }
        if last != 0 {
            break;
        }
    }
    if at < expected {
        // 允许解压结果比理论值短（例如最后一行被截断），但不要留未初始化像素。
        dst[at..expected].fill(0);
    }
    Some(out)
}

#[inline]
fn be32(d: &[u8], o: usize) -> Option<u32> {
    Some(u32::from_be_bytes([
        *d.get(o)?,
        *d.get(o + 1)?,
        *d.get(o + 2)?,
        *d.get(o + 3)?,
    ]))
}

#[inline]
fn paeth(a: u8, b: u8, c: u8) -> u8 {
    let (a, b, c) = (a as i32, b as i32, c as i32);
    let p = a + b - c;
    let pa = (p - a).abs();
    let pb = (p - b).abs();
    let pc = (p - c).abs();
    if pa <= pb && pa <= pc {
        a as u8
    } else if pb <= pc {
        b as u8
    } else {
        c as u8
    }
}

pub fn decode(data: &[u8]) -> Option<Bitmap> {
    if data.len() < 33 || &data[0..8] != b"\x89PNG\r\n\x1a\n" {
        return None;
    }
    let mut width = 0u32;
    let mut height = 0u32;
    let mut depth = 0u8;
    let mut color = 0u8;
    let mut interlace = 0u8;
    let mut palette = [0u8; 256 * 3];
    let mut pal_len = 0usize;
    let mut trns = [255u8; 256];
    let mut trns_gray = [0u8; 2];
    let mut trns_rgb = [0u8; 6];
    let mut has_trns_gray = false;
    let mut has_trns_rgb = false;
    let mut idat_total = 0usize;

    // 第一遍：量 IDAT 总长，顺手把 IHDR / PLTE / tRNS 读出来。
    let mut p = 8usize;
    loop {
        let len = be32(data, p)? as usize;
        let o = p + 8;
        if o + len + 4 > data.len() {
            return None;
        }
        let typ = &data[p + 4..p + 8];
        let body = &data[o..o + len];
        match typ {
            b"IHDR" => {
                if len < 13 {
                    return None;
                }
                width = be32(body, 0)?;
                height = be32(body, 4)?;
                depth = body[8];
                color = body[9];
                interlace = body[12];
            }
            b"PLTE" => {
                pal_len = (len / 3).min(256);
                let n = pal_len * 3;
                palette[..n].copy_from_slice(&body[..n]);
            }
            b"tRNS" => {
                if color == 3 {
                    for (i, &v) in body.iter().take(256).enumerate() {
                        trns[i] = v;
                    }
                } else if color == 0 && len >= 2 {
                    trns_gray.copy_from_slice(&body[..2]);
                    has_trns_gray = true;
                } else if color == 2 && len >= 6 {
                    trns_rgb.copy_from_slice(&body[..6]);
                    has_trns_rgb = true;
                }
            }
            b"IDAT" => idat_total = idat_total.checked_add(len)?,
            b"IEND" => break,
            _ => {}
        }
        p = o + len + 4;
    }
    if width == 0 || height == 0 || width > 8192 || height > 8192 {
        return None;
    }
    // 8/16 位、非隔行。16 位取高字节降成 8 位：ImageMagick 默认就出
    // 16 位 RGBA，引导器没必要为它多留一套 16 位像素管线。
    if !matches!(depth, 8 | 16) || interlace != 0 || !matches!(color, 0 | 2 | 3 | 4 | 6) {
        return None;
    }
    if color == 3 && (depth != 8 || pal_len == 0) {
        return None;
    }
    let channels: usize = match color {
        0 => 1,
        2 => 3,
        3 => 1,
        4 => 2,
        _ => 4,
    };
    let step = (depth / 8) as usize;
    let bpp = channels.checked_mul(step)?;
    let stride = (width as usize).checked_mul(bpp)?;
    let raw_len = (stride.checked_add(1)?).checked_mul(height as usize)?;

    // 第二遍：把散落的 IDAT 拼成一段连续的 zlib 流。
    let mut z = Buf::new(idat_total)?;
    let mut at = 0usize;
    let mut p = 8usize;
    loop {
        let len = be32(data, p)? as usize;
        let o = p + 8;
        if o + len + 4 > data.len() {
            return None;
        }
        if &data[p + 4..p + 8] == b"IDAT" {
            let dst = z.as_mut_slice();
            if at + len > dst.len() {
                return None;
            }
            dst[at..at + len].copy_from_slice(&data[o..o + len]);
            at += len;
        }
        if &data[p + 4..p + 8] == b"IEND" {
            break;
        }
        p = o + len + 4;
    }
    let mut raw = inflate(z.as_mut_slice(), raw_len)?;
    let src = raw.as_mut_slice();

    // 逐行反滤波。cur 是解出来的当前行，prev 是上一行（filter 2/3/4 要用）。
    let mut out = Bitmap::new(width, height)?;
    let mut prev = Buf::new(stride)?;
    let mut cur = Buf::new(stride)?;
    for y in 0..height as usize {
        let row = y * (stride + 1);
        let ft = src[row];
        {
            let pprev = prev.as_mut_slice();
            let l = cur.as_mut_slice();
            for i in 0..stride {
                let v = src[row + 1 + i];
                let a = if i >= bpp { l[i - bpp] } else { 0 };
                let b = pprev[i];
                let c = if i >= bpp { pprev[i - bpp] } else { 0 };
                l[i] = match ft {
                    0 => v,
                    1 => v.wrapping_add(a),
                    2 => v.wrapping_add(b),
                    3 => v.wrapping_add(((a as u16 + b as u16) / 2) as u8),
                    4 => v.wrapping_add(paeth(a, b, c)),
                    _ => return None,
                };
            }
        }
        {
            let l = cur.as_mut_slice();
            // `i` 是这一行的字节偏移，`step` 是每通道字节数（1 或 2）。
            // 16 位 PNG 是大端，高字节就在 i 处，直接取它折算成 8 位。
            for x in 0..width as usize {
                let i = x * bpp;
                let (r, g, bl, a) = match color {
                    0 => {
                        let v = l[i];
                        let al = if has_trns_gray && v == trns_gray[1] { 0 } else { 255 };
                        (v, v, v, al)
                    }
                    2 => {
                        let (r, g, bl) = (l[i], l[i + step], l[i + 2 * step]);
                        let al = if has_trns_rgb
                            && r == trns_rgb[1]
                            && g == trns_rgb[3]
                            && bl == trns_rgb[5]
                        {
                            0
                        } else {
                            255
                        };
                        (r, g, bl, al)
                    }
                    3 => {
                        let k = l[i] as usize;
                        let o = (k * 3).min(pal_len.saturating_sub(1) * 3);
                        (palette[o], palette[o + 1], palette[o + 2], trns[k])
                    }
                    4 => (l[i], l[i], l[i], l[i + step]),
                    _ => (l[i], l[i + step], l[i + 2 * step], l[i + 3 * step]),
                };
                out.set(x as u32, y as u32, r, g, bl, a);
            }
        }
        let (p, c) = (prev.as_mut_slice(), cur.as_mut_slice());
        p.copy_from_slice(&c[..]);
    }
    Some(out)
}
