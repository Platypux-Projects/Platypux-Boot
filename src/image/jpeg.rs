// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 PlatypuxOS contributors
//!
//! 8-bit baseline JPEG 解码（SOF0），输出 RGBA8888。
//!
//! 支持：1/3 组件（灰度 / YCbCr）、任意 1..4 的水平垂直采样（4:4:4、
//! 4:2:2、4:2:0 等）、自定义 Huffman 表、8/16 位量化表、DRI 重启间隔。
//! 不支持：渐进式（SOF2）、算术编码、12 位精度、CMYK/YCCK。渐进式
//! 文件请用 `tools/mktheme.sh` 转一次 baseline。
//!
//! IDCT 是可分离的定点整数实现：`A[u][x] = round(128*C(u)*cos(...))`，
//! 两步累加后除以 65536。系数最大不过 10 万量级，第二步用 i64 防溢出；
//! 全程没有浮点，`riscv64imac`（无 F 扩展）也能跑。

use super::{Bitmap, clamp8};
use crate::efi::memory;

/// zigzag 序号 -> 自然序号（行*8+列）。DQT 表和熵编码系数都是 zigzag 序。
const ZIGZAG: [usize; 64] = [
    0, 1, 8, 16, 9, 2, 3, 10, 17, 24, 32, 25, 18, 11, 4, 5, 12, 19, 26, 33, 40, 48, 41,
    34, 27, 20, 13, 6, 7, 14, 21, 28, 35, 42, 49, 56, 57, 50, 43, 36, 29, 22, 15, 23, 30,
    37, 44, 51, 58, 59, 52, 45, 38, 31, 39, 46, 53, 60, 61, 54, 47, 55, 62, 63,
];

const IDCT_A: [[i32; 8]; 8] = [
    [91, 91, 91, 91, 91, 91, 91, 91],
    [126, 106, 71, 25, -25, -71, -106, -126],
    [118, 49, -49, -118, -118, -49, 49, 118],
    [106, -25, -126, -71, 71, 126, 25, -106],
    [91, -91, -91, 91, 91, -91, -91, 91],
    [71, -126, 25, 106, -106, -25, 126, -71],
    [49, -118, 118, -49, -49, 118, -118, 49],
    [25, -71, 106, -126, 126, -106, 71, -25],
];

#[derive(Clone, Copy)]
struct Huff {
    counts: [u8; 16],
    symbols: [u8; 256],
    n: usize,
}

impl Huff {
    const EMPTY: Huff = Huff {
        counts: [0; 16],
        symbols: [0; 256],
        n: 0,
    };

    fn build(seg: &[u8]) -> Option<(usize, usize, Huff)> {
        if seg.is_empty() {
            return None;
        }
        let tc = (seg[0] >> 4) as usize;
        let th = (seg[0] & 0x0f) as usize;
        if tc > 1 || th > 3 || seg.len() < 17 {
            return None;
        }
        let mut h = Huff::EMPTY;
        let mut total = 0usize;
        for i in 0..16 {
            h.counts[i] = seg[1 + i];
            total += seg[1 + i] as usize;
        }
        if total == 0 || total > 256 || seg.len() < 17 + total {
            return None;
        }
        h.symbols[..total].copy_from_slice(&seg[17..17 + total]);
        h.n = total;
        Some((tc, th, h))
    }

    /// canonical Huffman：`first` 是本长度码空间的起点，`code` 逐位累积。
    /// 命中时 `symbols[index + (code - first)]` 就是符号。
    fn decode(&self, br: &mut BitReader) -> Option<u8> {
        let mut code = 0i32;
        let mut first = 0i32;
        let mut index = 0usize;
        for l in 0..16 {
            code = (code << 1) | br.bit()?;
            let count = self.counts[l] as i32;
            if code - first < count {
                let i = index + (code - first) as usize;
                return if i < self.n {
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

/// 熵编码位流。0xFF 0x00 是字节填充；0xFF D0..D7 是重启标记，直接吞掉
/// （DC 预测值由 MCU 循环按 DRI 周期重置）；0xFF D9 是图像结束。
struct BitReader<'a> {
    d: &'a [u8],
    p: usize,
    cur: u8,
    left: i32,
}

impl<'a> BitReader<'a> {
    fn new(d: &'a [u8]) -> Self {
        BitReader {
            d,
            p: 0,
            cur: 0,
            left: 0,
        }
    }

    fn ensure(&mut self) -> bool {
        if self.left > 0 {
            return true;
        }
        loop {
            if self.p >= self.d.len() {
                return false;
            }
            let b = self.d[self.p];
            self.p += 1;
            if b != 0xff {
                self.cur = b;
                self.left = 8;
                return true;
            }
            if self.p >= self.d.len() {
                return false;
            }
            let b2 = self.d[self.p];
            self.p += 1;
            if b2 == 0x00 {
                self.cur = 0xff;
                self.left = 8;
                return true;
            }
            if (0xd0..=0xd7).contains(&b2) {
                continue;
            }
            // EOI 或其它 marker：熵数据到此为止。
            return false;
        }
    }

    fn bit(&mut self) -> Option<i32> {
        if !self.ensure() {
            return None;
        }
        self.left -= 1;
        Some(((self.cur >> self.left) & 1) as i32)
    }

    fn bits(&mut self, n: i32) -> Option<i32> {
        let mut v = 0i32;
        for _ in 0..n {
            v = (v << 1) | self.bit()?;
        }
        Some(v)
    }

    /// 重启前丢掉字节里剩下的填充位。
    fn align(&mut self) {
        self.left = 0;
    }
}

#[inline]
fn receive_extend(br: &mut BitReader, n: i32) -> Option<i32> {
    if n == 0 {
        return Some(0);
    }
    let v = br.bits(n)?;
    let half = 1i32 << (n - 1);
    Some(if v < half { v - ((1i32 << n) - 1) } else { v })
}

#[derive(Clone, Copy)]
struct Comp {
    id: u8,
    h: u32,
    v: u32,
    tq: usize,
    td: usize,
    ta: usize,
    pred: i32,
    pw: u32,
    ph: u32,
    plane: *mut u8,
}

impl Comp {
    const EMPTY: Comp = Comp {
        id: 0,
        h: 1,
        v: 1,
        tq: 0,
        td: 0,
        ta: 0,
        pred: 0,
        pw: 0,
        ph: 0,
        plane: core::ptr::null_mut(),
    };
}

/// 三份组件平面统一释放。
struct Planes {
    p: [*mut u8; 3],
    n: usize,
}

impl Planes {
    fn new() -> Self {
        Planes {
            p: [core::ptr::null_mut(); 3],
            n: 0,
        }
    }
    fn alloc(&mut self, i: usize, len: usize) -> bool {
        let ptr = match memory::alloc_pool(len) {
            Some(p) => p,
            None => return false,
        };
        unsafe { core::ptr::write_bytes(ptr, 128, len) };
        self.p[i] = ptr;
        self.n = self.n.max(i + 1);
        true
    }
}

impl Drop for Planes {
    fn drop(&mut self) {
        for &p in self.p.iter().take(self.n) {
            if !p.is_null() {
                memory::free_pool(p);
            }
        }
    }
}

fn idct(coef: &[i32; 64]) -> [u8; 64] {
    // 只有 DC 的大片平坦区域走捷径：f = F00 / 8。
    if coef[1..].iter().all(|&v| v == 0) {
        let v = clamp8((coef[0] + 4) / 8 + 128);
        return [v; 64];
    }

    // 第一遍：固定垂直频率 v，对水平频率 u 做 1D IDCT，得 g[x][v]。
    // 系数是自然序 coef[v*8+u]（行=垂直频率、列=水平频率），别转置。
    let mut g = [0i64; 64];
    for x in 0..8 {
        for v in 0..8 {
            let mut s = 0i32;
            for u in 0..8 {
                s += IDCT_A[u][x] * coef[v * 8 + u];
            }
            g[x * 8 + v] = s as i64;
        }
    }

    // 第二遍：对 g 的行做 1D IDCT，除以 65536 并抬 128。
    let mut out = [0u8; 64];
    for x in 0..8 {
        for y in 0..8 {
            let mut s = 0i64;
            for v in 0..8 {
                s += IDCT_A[v][y] as i64 * g[x * 8 + v];
            }
            let f = (s + 32768) / 65536;
            out[y * 8 + x] = clamp8(f as i32 + 128);
        }
    }
    out
}

fn decode_block(
    br: &mut BitReader,
    comp: &mut Comp,
    qt: &[[i32; 64]; 4],
    dc: &[Huff; 4],
    ac: &[Huff; 4],
) -> Option<[u8; 64]> {
    let mut coef = [0i32; 64];
    let t = dc[comp.td].decode(br)? as i32;
    comp.pred += receive_extend(br, t)?;
    coef[0] = comp.pred * qt[comp.tq][0];

    let mut k = 1usize;
    while k < 64 {
        let rs = ac[comp.ta].decode(br)?;
        let r = (rs >> 4) as usize;
        let s = (rs & 0x0f) as i32;
        if s == 0 {
            if r == 15 {
                k += 16;
                continue;
            }
            break; // EOB
        }
        k += r;
        if k >= 64 {
            break;
        }
        let v = receive_extend(br, s)?;
        coef[ZIGZAG[k]] = v * qt[comp.tq][k];
        k += 1;
    }
    Some(idct(&coef))
}

fn put_block(comp: &Comp, bx: u32, by: u32, block: &[u8; 64]) {
    let x0 = bx * 8;
    let y0 = by * 8;
    for y in 0..8u32 {
        for x in 0..8u32 {
            let (xx, yy) = (x0 + x, y0 + y);
            if xx < comp.pw && yy < comp.ph {
                unsafe {
                    *comp.plane.add((yy * comp.pw + xx) as usize) = block[(y * 8 + x) as usize];
                }
            }
        }
    }
}

#[inline]
fn be16(d: &[u8], o: usize) -> Option<u16> {
    Some(u16::from_be_bytes([*d.get(o)?, *d.get(o + 1)?]))
}

fn parse_dqt(seg: &[u8], qt: &mut [[i32; 64]; 4]) -> bool {
    let mut p = 0usize;
    while p < seg.len() {
        let pq = seg[p] >> 4;
        let id = (seg[p] & 0x0f) as usize;
        p += 1;
        if id > 3 {
            return false;
        }
        let step = if pq == 0 { 1 } else { 2 };
        if p + 64 * step > seg.len() {
            return false;
        }
        for k in 0..64 {
            qt[id][k] = if pq == 0 {
                seg[p + k] as i32
            } else {
                ((seg[p + k * 2] as i32) << 8) | seg[p + k * 2 + 1] as i32
            };
            if qt[id][k] == 0 {
                qt[id][k] = 1;
            }
        }
        p += 64 * step;
    }
    true
}

pub fn decode(data: &[u8]) -> Option<Bitmap> {
    if data.len() < 4 || data[0] != 0xff || data[1] != 0xd8 {
        return None;
    }

    let mut qt = [[0i32; 64]; 4];
    let mut dc = [Huff::EMPTY; 4];
    let mut ac = [Huff::EMPTY; 4];
    let mut comps = [Comp::EMPTY; 3];
    let mut ncomp = 0usize;
    let mut width = 0u32;
    let mut height = 0u32;
    let mut restart = 0usize;
    let mut scan_at = 0usize;
    let mut scan_order = [0usize; 3];
    let mut scan_ns = 0usize;

    let mut pos = 2usize;
    loop {
        // 找 marker：跳过填充字节，连续的 0xFF 都算前缀。
        while pos < data.len() && data[pos] != 0xff {
            pos += 1;
        }
        while pos < data.len() && data[pos] == 0xff {
            pos += 1;
        }
        if pos >= data.len() {
            return None;
        }
        let m = data[pos];
        pos += 1;
        if m == 0xd9 {
            break;
        }
        if m == 0x01 || m == 0x00 || (0xd0..=0xd7).contains(&m) {
            continue;
        }
        let len = be16(data, pos)? as usize;
        if len < 2 || pos + len > data.len() {
            return None;
        }
        let seg = &data[pos + 2..pos + len];
        match m {
            0xdb => {
                if !parse_dqt(seg, &mut qt) {
                    return None;
                }
            }
            0xc4 => {
                // 一个段里可以放多张表。
                let mut p = 0usize;
                while p < seg.len() {
                    let (tc, th, h) = Huff::build(&seg[p..])?;
                    if tc == 0 {
                        dc[th] = h;
                    } else {
                        ac[th] = h;
                    }
                    p += 17 + h.n;
                }
            }
            0xc0 | 0xc1 => {
                if seg.len() < 6 || seg[0] != 8 {
                    return None;
                }
                height = be16(seg, 1)? as u32;
                width = be16(seg, 3)? as u32;
                ncomp = seg[5] as usize;
                if width == 0 || height == 0 || !(ncomp == 1 || ncomp == 3) {
                    return None;
                }
                if seg.len() < 6 + ncomp * 3 {
                    return None;
                }
                for (i, comp) in comps.iter_mut().take(ncomp).enumerate() {
                    let b = 6 + i * 3;
                    comp.id = seg[b];
                    comp.h = (seg[b + 1] >> 4).max(1) as u32;
                    comp.v = (seg[b + 1] & 0x0f).max(1) as u32;
                    comp.tq = (seg[b + 2] & 0x0f) as usize;
                }
            }
            0xc2 => return None, // progressive：明确拒绝，别默默画个花屏
            0xdd => {
                if seg.len() >= 2 {
                    restart = be16(seg, 0)? as usize;
                }
            }
            0xda => {
                let ns = *seg.first()? as usize;
                if ns == 0 || ns > ncomp || seg.len() < 1 + ns * 2 + 3 {
                    return None;
                }
                for i in 0..ns {
                    let id = seg[1 + i * 2];
                    let t = seg[2 + i * 2];
                    let c = comps.iter().position(|c| c.id == id)?;
                    comps[c].td = (t >> 4) as usize;
                    comps[c].ta = (t & 0x0f) as usize;
                    scan_order[i] = c;
                }
                let p = 1 + ns * 2;
                // baseline 必须是 Ss=0, Se=63, Ah=Al=0
                if seg[p] != 0 || seg[p + 1] != 63 || seg[p + 2] != 0 {
                    return None;
                }
                scan_ns = ns;
                scan_at = pos + len;
                break;
            }
            _ => {}
        }
        pos += len;
    }

    if width == 0 || height == 0 || ncomp == 0 || scan_at >= data.len() {
        return None;
    }

    let max_h = comps[..ncomp].iter().map(|c| c.h).max().unwrap_or(1);
    let max_v = comps[..ncomp].iter().map(|c| c.v).max().unwrap_or(1);
    let mcus_x = width.div_ceil(8 * max_h);
    let mcus_y = height.div_ceil(8 * max_v);

    let mut planes = Planes::new();
    for i in 0..ncomp {
        comps[i].pw = mcus_x * comps[i].h * 8;
        comps[i].ph = mcus_y * comps[i].v * 8;
        let len = (comps[i].pw as usize).checked_mul(comps[i].ph as usize)?;
        if !planes.alloc(i, len) {
            return None;
        }
        comps[i].plane = planes.p[i];
    }

    {
        let mut br = BitReader::new(&data[scan_at..]);
        let nscan = scan_ns.min(ncomp);
        let mut mcu_no = 0usize;
        for my in 0..mcus_y {
            for mx in 0..mcus_x {
                if restart > 0 && mcu_no > 0 && mcu_no.is_multiple_of(restart) {
                    br.align();
                    for c in comps[..ncomp].iter_mut() {
                        c.pred = 0;
                    }
                }
                for &ci in scan_order.iter().take(nscan) {
                    for by in 0..comps[ci].v {
                        for bx in 0..comps[ci].h {
                            let block = decode_block(
                                &mut br, &mut comps[ci], &qt, &dc, &ac,
                            )?;
                            put_block(
                                &comps[ci],
                                mx * comps[ci].h + bx,
                                my * comps[ci].v + by,
                                &block,
                            );
                        }
                    }
                }
                mcu_no += 1;
            }
        }
    }

    let mut out = Bitmap::new(width, height)?;
    {
        let px = out.pixels_mut();
        let (p0, p1, p2) = (comps[0].plane, comps[1].plane, comps[2].plane);
        for y in 0..height {
            for x in 0..width {
                let yy = unsafe { *p0.add((y * comps[0].pw + x) as usize) } as i32;
                let (r, g, b) = if ncomp == 1 {
                    (yy, yy, yy)
                } else {
                    let cx1 = x * comps[1].h / max_h;
                    let cy1 = y * comps[1].v / max_v;
                    let cx2 = x * comps[2].h / max_h;
                    let cy2 = y * comps[2].v / max_v;
                    let cb = unsafe { *p1.add((cy1 * comps[1].pw + cx1) as usize) } as i32 - 128;
                    let cr = unsafe { *p2.add((cy2 * comps[2].pw + cx2) as usize) } as i32 - 128;
                    (
                        yy + ((91881 * cr + 32768) >> 16),
                        yy - ((22554 * cb + 46802 * cr + 32768) >> 16),
                        yy + ((116130 * cb + 32768) >> 16),
                    )
                };
                let o = ((y as usize * width as usize) + x as usize) * 4;
                px[o] = clamp8(r);
                px[o + 1] = clamp8(g);
                px[o + 2] = clamp8(b);
                px[o + 3] = 255;
            }
        }
    }
    Some(out)
}
