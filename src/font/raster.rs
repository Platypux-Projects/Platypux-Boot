// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 PlatypuxOS contributors
//!
//! 把字形轮廓光栅化成抗锯齿位图。
//!
//! 轮廓有两种来源：TrueType 的二次曲线（glyf）和 CFF 的三次曲线（Type 2
//! charstring）。两者最后都落到同一支「笔」上，扁平化成折线，然后按扫描线
//! 求非零环绕跨度，每像素 4 行子采样 + 横向解析覆盖率。
//!
//! 坐标统一用 16.16 定点：整数部分是像素，小数部分是亚像素。

use super::{Face, Point, Scratch as FontScratch};

pub const MAX_W: usize = 32;
pub const MAX_H: usize = 32;

const MAX_EDGES: usize = 4096;
/// 纵向子采样行数。4 行配合横向解析覆盖率，小字号下已经看不出台阶。
const SUBSAMPLES: i32 = 4;
/// 一条样本线最多穿过多少条边。真超了说明这个字形太变态，直接放弃。
const MAX_CROSS: usize = 192;

#[derive(Clone, Copy, Default)]
struct Edge {
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
}

pub struct Bitmap {
    pub w: u8,
    pub h: u8,
    /// 位图左上角相对笔位（x）与基线（y）的偏移，单位像素。
    pub left: i16,
    pub top: i16,
    pub advance: i32,
}

pub struct Scratch {
    pub font: FontScratch,
    edges: [Edge; MAX_EDGES],
    n_edges: usize,
    cov: [u8; MAX_W * MAX_H],
}

impl Scratch {
    pub const fn new() -> Self {
        Self {
            font: FontScratch::new(),
            edges: [Edge {
                x0: 0,
                y0: 0,
                x1: 0,
                y1: 0,
            }; MAX_EDGES],
            n_edges: 0,
            cov: [0; MAX_W * MAX_H],
        }
    }

    pub fn coverage(&self) -> &[u8] {
        &self.cov
    }
}

impl Default for Scratch {
    fn default() -> Self {
        Self::new()
    }
}

/// 收集折线，顺便记下包围盒。
pub struct Builder<'a> {
    edges: &'a mut [Edge; MAX_EDGES],
    n: usize,
    min_x: i32,
    min_y: i32,
    max_x: i32,
    max_y: i32,
}

fn manhattan(x0: i32, y0: i32, x1: i32, y1: i32) -> i64 {
    (x1 as i64 - x0 as i64).abs() + (y1 as i64 - y0 as i64).abs()
}

impl<'a> Builder<'a> {
    fn new(edges: &'a mut [Edge; MAX_EDGES]) -> Self {
        Self {
            edges,
            n: 0,
            min_x: i32::MAX,
            min_y: i32::MAX,
            max_x: i32::MIN,
            max_y: i32::MIN,
        }
    }

    fn touch(&mut self, x: i32, y: i32) {
        self.min_x = self.min_x.min(x);
        self.min_y = self.min_y.min(y);
        self.max_x = self.max_x.max(x);
        self.max_y = self.max_y.max(y);
    }

    fn line(&mut self, x0: i32, y0: i32, x1: i32, y1: i32) {
        self.touch(x0, y0);
        self.touch(x1, y1);
        if self.n >= MAX_EDGES || (x0 == x1 && y0 == y1) {
            return;
        }
        self.edges[self.n] = Edge { x0, y0, x1, y1 };
        self.n += 1;
    }

    /// 二次贝塞尔：按控制多边形长度定步数，0.5 像素一步。
    fn quad(&mut self, x0: i32, y0: i32, cx: i32, cy: i32, x1: i32, y1: i32) {
        let d = manhattan(x0, y0, cx, cy) + manhattan(cx, cy, x1, y1);
        let steps = ((d / 32768) as i32).clamp(1, 16) as i64;
        let den = steps * steps;
        let (mut px, mut py) = (x0, y0);
        for i in 1..=steps {
            let a = steps - i;
            let nx = ((a * a) * x0 as i64 + 2 * a * i * cx as i64 + (i * i) * x1 as i64) / den;
            let ny = ((a * a) * y0 as i64 + 2 * a * i * cy as i64 + (i * i) * y1 as i64) / den;
            let (nx, ny) = (nx as i32, ny as i32);
            self.line(px, py, nx, ny);
            px = nx;
            py = ny;
        }
    }

    /// 三次贝塞尔（CFF 用）。
    fn cubic(&mut self, p0: (i32, i32), c1: (i32, i32), c2: (i32, i32), p1: (i32, i32)) {
        let d = manhattan(p0.0, p0.1, c1.0, c1.1)
            + manhattan(c1.0, c1.1, c2.0, c2.1)
            + manhattan(c2.0, c2.1, p1.0, p1.1);
        let steps = ((d / 32768) as i32).clamp(2, 24) as i64;
        let den = steps * steps * steps;
        let (mut px, mut py) = p0;
        for i in 1..=steps {
            let t = i;
            let a = steps - t;
            let w0 = a * a * a;
            let w1 = 3 * a * a * t;
            let w2 = 3 * a * t * t;
            let w3 = t * t * t;
            let nx =
                (w0 * p0.0 as i64 + w1 * c1.0 as i64 + w2 * c2.0 as i64 + w3 * p1.0 as i64) / den;
            let ny =
                (w0 * p0.1 as i64 + w1 * c1.1 as i64 + w2 * c2.1 as i64 + w3 * p1.1 as i64) / den;
            let (nx, ny) = (nx as i32, ny as i32);
            self.line(px, py, nx, ny);
            px = nx;
            py = ny;
        }
    }

    /// 包围盒（16.16 像素）→ (左, 上, 宽, 高)，按整数像素向外取整。
    fn bbox(&self) -> (i32, i32, usize, usize) {
        if self.n == 0 {
            return (0, 0, 0, 0);
        }
        let left = self.min_x >> 16;
        let top = self.min_y >> 16;
        let right = (self.max_x + 0xffff) >> 16;
        let bottom = (self.max_y + 0xffff) >> 16;
        (
            left,
            top,
            (right - left).max(0) as usize,
            (bottom - top).max(0) as usize,
        )
    }
}

/// 一支把字体单位坐标直接送进 `Builder` 的笔：CFF 的轮廓不经过中间点表，
/// 边解释边扁平化。
pub struct Pen<'a, 'b> {
    b: &'b mut Builder<'a>,
    scale: i64,
    upem: i64,
    cur: (i32, i32),
    start: (i32, i32),
    open: bool,
}

impl<'a, 'b> Pen<'a, 'b> {
    pub fn new(b: &'b mut Builder<'a>, scale: i64, upem: i64) -> Self {
        Self {
            b,
            scale,
            upem,
            cur: (0, 0),
            start: (0, 0),
            open: false,
        }
    }

    /// 字体单位 → 16.16 像素，y 轴翻转（字体里 y 向上）。
    fn map(&self, x: i32, y: i32) -> (i32, i32) {
        let px = (x as i64 * self.scale) / self.upem;
        let py = -((y as i64 * self.scale) / self.upem);
        (px as i32, py as i32)
    }

    pub fn move_to(&mut self, x: i32, y: i32) {
        if self.open {
            self.close();
        }
        let p = self.map(x, y);
        self.cur = p;
        self.start = p;
        self.open = true;
        self.b.touch(p.0, p.1);
    }

    pub fn line_to(&mut self, x: i32, y: i32) {
        if !self.open {
            self.move_to(x, y);
            return;
        }
        let p = self.map(x, y);
        self.b.line(self.cur.0, self.cur.1, p.0, p.1);
        self.cur = p;
    }

    pub fn curve_to(&mut self, x1: i32, y1: i32, x2: i32, y2: i32, x: i32, y: i32) {
        if !self.open {
            self.move_to(x, y);
            return;
        }
        let c1 = self.map(x1, y1);
        let c2 = self.map(x2, y2);
        let p = self.map(x, y);
        self.b.cubic(self.cur, c1, c2, p);
        self.cur = p;
    }

    pub fn close(&mut self) {
        if self.open && (self.cur.0 != self.start.0 || self.cur.1 != self.start.1) {
            self.b
                .line(self.cur.0, self.cur.1, self.start.0, self.start.1);
            self.cur = self.start;
        }
        self.open = false;
    }
}

fn midpoint(a: (i32, i32), b: (i32, i32)) -> (i32, i32) {
    ((a.0 + b.0) / 2, (a.1 + b.1) / 2)
}

/// 一个 TrueType 轮廓 → 折线。轮廓可能以 off-curve 点开头，
/// 相邻两个 off-curve 点之间还有一个隐含的 on-curve 中点。
fn contour(b: &mut Builder, pts: &[Point], start: usize, end: usize) {
    let n = end - start + 1;
    if n < 2 {
        return;
    }
    let pt = |i: usize| (pts[i].x, pts[i].y);

    let mut first_on = None;
    for k in 0..n {
        if pts[start + k].on {
            first_on = Some(start + k);
            break;
        }
    }

    let (mut cx, mut cy, start_pt) = match first_on {
        Some(i) => (pts[i].x, pts[i].y, pt(i)),
        None => {
            let m = midpoint(pt(start), pt(start + (1 % n)));
            (m.0, m.1, m)
        }
    };

    let mut ctrl: Option<(i32, i32)> = None;
    let mut idx = match first_on {
        Some(i) => (i - start + 1) % n,
        None => 0,
    };

    for _ in 0..n {
        let p = start + idx;
        if pts[p].on {
            match ctrl.take() {
                Some(c) => b.quad(cx, cy, c.0, c.1, pts[p].x, pts[p].y),
                None => b.line(cx, cy, pts[p].x, pts[p].y),
            }
            cx = pts[p].x;
            cy = pts[p].y;
        } else {
            if let Some(c) = ctrl {
                let m = midpoint(c, pt(p));
                b.quad(cx, cy, c.0, c.1, m.0, m.1);
                cx = m.0;
                cy = m.1;
            }
            ctrl = Some(pt(p));
        }
        idx = (idx + 1) % n;
    }

    match ctrl {
        Some(c) => b.quad(cx, cy, c.0, c.1, start_pt.0, start_pt.1),
        None => b.line(cx, cy, start_pt.0, start_pt.1),
    }
}

/// 把跨度 [a,b)（1/256 像素）累加进这一行的覆盖度。
fn add_span(acc: &mut [i32], a: i32, b: i32, w: usize) {
    let limit = (w as i32) << 8;
    let mut x = a.max(0);
    let b = b.min(limit);
    while x < b {
        let p = (x >> 8) as usize;
        if p >= w {
            break;
        }
        let next = ((p as i32 + 1) << 8).min(b);
        acc[p] += next - x;
        x = next;
    }
}

/// 光栅化一个字形。`px` 是 em 的像素高度。
pub fn render(face: &Face, gid: u16, px: i32, s: &mut Scratch) -> Option<Bitmap> {
    if px <= 0 {
        return None;
    }
    let advance = (face.advance(gid) as i64 * px as i64 / face.units_per_em as i64) as i32;
    let upem = face.units_per_em as i64;
    let scale = (px as i64) << 16;

    let Scratch {
        font,
        edges,
        n_edges,
        cov,
    } = s;
    *n_edges = 0;

    let mut b = Builder::new(edges);
    match face.outline_kind() {
        super::OutlineKind::Glyf => {
            if !face.glyf_outline(gid, font) {
                return None;
            }
            let outline = &mut font.outline;
            for p in outline.pts.iter_mut().take(outline.n) {
                p.x = ((p.x as i64 * scale) / upem) as i32;
                p.y = -((p.y as i64 * scale) / upem) as i32;
            }
            let mut start = 0usize;
            for c in 0..outline.contours {
                let end = outline.ends[c] as usize;
                if end < start || end >= outline.n {
                    return None;
                }
                contour(&mut b, &outline.pts, start, end);
                start = end + 1;
            }
        }
        super::OutlineKind::Cff => {
            let mut pen = Pen::new(&mut b, scale, upem);
            if !face.cff_glyph(gid, &mut pen, &mut font.cff) {
                return None;
            }
            pen.close();
        }
    }

    let (left, top, w, h) = b.bbox();
    *n_edges = b.n;

    if w == 0 || h == 0 {
        return Some(Bitmap {
            w: 0,
            h: 0,
            left: 0,
            top: 0,
            advance,
        });
    }
    if w > MAX_W || h > MAX_H {
        // 字比格子大太多，画了也是糊的；宁可留空。
        return None;
    }

    *cov = [0u8; MAX_W * MAX_H];
    let mut sum = [0i32; MAX_W * MAX_H];
    let mut cross_x = [0i32; MAX_CROSS];
    let mut cross_d = [0i8; MAX_CROSS];

    for row in 0..h {
        for sub in 0..SUBSAMPLES {
            let y = ((top + row as i32) << 16) + (2 * sub + 1) * 65536 / (2 * SUBSAMPLES);

            let mut n_cross = 0usize;
            for e in edges[..*n_edges].iter() {
                let (y0, y1) = (e.y0, e.y1);
                if y0 == y1 {
                    continue;
                }
                let (lo, hi) = if y0 < y1 { (y0, y1) } else { (y1, y0) };
                if y < lo || y >= hi {
                    continue;
                }
                if n_cross == MAX_CROSS {
                    break;
                }
                let dy = (y1 - y0) as i64;
                let x = e.x0 as i64 + ((y - y0) as i64 * (e.x1 - e.x0) as i64) / dy;
                cross_x[n_cross] = x as i32;
                cross_d[n_cross] = if y1 > y0 { 1 } else { -1 };
                n_cross += 1;
            }
            if n_cross == 0 {
                continue;
            }

            for i in 1..n_cross {
                let x = cross_x[i];
                let d = cross_d[i];
                let mut j = i;
                while j > 0 && cross_x[j - 1] > x {
                    cross_x[j] = cross_x[j - 1];
                    cross_d[j] = cross_d[j - 1];
                    j -= 1;
                }
                cross_x[j] = x;
                cross_d[j] = d;
            }

            // 非零环绕：绕组从 0 变非 0 的地方是跨度起点。
            let row_acc = &mut sum[row * MAX_W..row * MAX_W + MAX_W];
            let base = left << 16;
            let mut winding = 0i32;
            let mut span_start = 0i32;
            for i in 0..n_cross {
                let before = winding;
                winding += cross_d[i] as i32;
                if before == 0 && winding != 0 {
                    span_start = cross_x[i];
                } else if before != 0 && winding == 0 {
                    add_span(
                        row_acc,
                        (span_start - base) >> 8,
                        (cross_x[i] - base) >> 8,
                        w,
                    );
                }
            }
        }
    }

    // 紧凑存放：覆盖度是 w*h 的位图，第 row 行从 row*w 开始。
    // 别用 MAX_W 当步长——调用方按真实宽度读，两边不一致就会把图撕成条。
    let denom = 256 * SUBSAMPLES;
    for row in 0..h {
        for p in 0..w {
            let v = sum[row * MAX_W + p] * 255 / denom;
            cov[row * w + p] = v.clamp(0, 255) as u8;
        }
    }

    Some(Bitmap {
        w: w as u8,
        h: h as u8,
        left: left as i16,
        top: top as i16,
        advance,
    })
}

/// 只算前进宽度，不画。用于空格之类没有轮廓的字形。
pub fn advance_px(face: &Face, gid: u16, px: i32) -> i32 {
    (face.advance(gid) as i64 * px as i64 / face.units_per_em as i64) as i32
}
