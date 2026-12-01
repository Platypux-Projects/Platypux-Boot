// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 PlatypuxOS contributors
//!
//! TrueType / OpenType 字体读取：TTC 集合、表目录、cmap、loca、glyf。
//!
//! **不把字体整个读进内存。** 中文字体的 TTC 动辄十几二十兆（Noto Sans CJK
//! 是 19 MB），引导器读完它得占掉半台机器的可用内存，还得在 FAT 上慢慢搬。
//! 这里只读表目录和几个小表（head/maxp/hhea/hmtx/cmap/loca），字形轮廓按需
//! 取——`loca` 表给出每个字形在 `glyf` 里的偏移和长度，一次读几百字节。
//!
//! 支持的范围：简单字形、复合字形（含平移/缩放/2×2 变换）、cmap 格式 4 与 12。
//! 不支持 hinting（指令表直接跳过）——小字号下笔画会略软，但对引导器足够了。

pub mod cff;
pub mod raster;

/// 字体文件的最小读取接口。EFI 下由 `fs::Reader` 实现；
/// 测试里把一段内存当文件用。
pub trait Source {
    fn read_at(&self, off: u64, buf: &mut [u8]) -> usize;
}

/// 测试用：`&[u8]` 就是整个字体文件。
pub struct MemSource<'a>(pub &'a [u8]);

impl Source for MemSource<'_> {
    fn read_at(&self, off: u64, buf: &mut [u8]) -> usize {
        let start = off as usize;
        if start >= self.0.len() {
            return 0;
        }
        let n = buf.len().min(self.0.len() - start);
        buf[..n].copy_from_slice(&self.0[start..start + n]);
        n
    }
}

const MAX_TABLES: usize = 64;
const TAG_TTCF: u32 = 0x7474_6366; // 'ttcf'
const TAG_HEAD: u32 = 0x6865_6164; // 'head'
const TAG_MAXP: u32 = 0x6d61_7870; // 'maxp'
const TAG_HHEA: u32 = 0x6868_6561; // 'hhea'
const TAG_HMTX: u32 = 0x686d_7478; // 'hmtx'
const TAG_CMAP: u32 = 0x636d_6170; // 'cmap'
const TAG_LOCA: u32 = 0x6c6f_6361; // 'loca'
const TAG_GLYF: u32 = 0x676c_7966; // 'glyf'
const TAG_CFF: u32 = 0x4346_4620; // 'CFF '（PostScript 轮廓）
const TAG_CFF2: u32 = 0x4346_4632; // 'CFF2'（可变字体的 PostScript 轮廓）

/// 一个字形最多记多少个点。中文笔画多的字（比如「鬱」）也就三百来个，
/// 1024 是给带一堆曲线的西文斜体留的余量。
pub const MAX_POINTS: usize = 1024;
pub const MAX_CONTOURS: usize = 128;
/// 单个字形在 glyf 里的字节上限。超出就当成不可渲染，而不是硬着头皮解析。
pub const GLYF_BUF: usize = 8192;

const MAX_COMPONENTS: usize = 8;
const MAX_DEPTH: usize = 5;

#[derive(Clone, Copy)]
pub struct Point {
    pub x: i32,
    pub y: i32,
    pub on: bool,
}

pub struct Outline {
    pub pts: [Point; MAX_POINTS],
    /// 每个轮廓的最后一个点下标（TrueType 的 endPtsOfContours）。
    pub ends: [u16; MAX_CONTOURS],
    pub n: usize,
    pub contours: usize,
}

impl Outline {
    pub const fn new() -> Self {
        Self {
            pts: [Point {
                x: 0,
                y: 0,
                on: false,
            }; MAX_POINTS],
            ends: [0; MAX_CONTOURS],
            n: 0,
            contours: 0,
        }
    }

    pub fn clear(&mut self) {
        self.n = 0;
        self.contours = 0;
    }
}

impl Default for Outline {
    fn default() -> Self {
        Self::new()
    }
}

/// 解析字形时要用的临时空间。放 static 里，别放栈上——10 KB 的 Outline
/// 加上 8 KB 的字形缓冲，UEFI 那点栈撑不住。
pub struct Scratch {
    pub glyf: [u8; GLYF_BUF],
    pub outline: Outline,
    pub cff: cff::Scratch,
}

impl Scratch {
    pub const fn new() -> Self {
        Self {
            glyf: [0; GLYF_BUF],
            outline: Outline::new(),
            cff: cff::Scratch::new(),
        }
    }
}

impl Default for Scratch {
    fn default() -> Self {
        Self::new()
    }
}

/// 2×2 仿射：先用 (a,b,c,d) 缩放/旋转，再平移 (dx,dy)，都在字体单位里。
#[derive(Clone, Copy)]
struct Affine {
    a: f32,
    b: f32,
    c: f32,
    d: f32,
    dx: f32,
    dy: f32,
}

impl Affine {
    const IDENTITY: Affine = Affine {
        a: 1.0,
        b: 0.0,
        c: 0.0,
        d: 1.0,
        dx: 0.0,
        dy: 0.0,
    };

    fn apply(&self, x: i32, y: i32) -> (i32, i32) {
        let fx = x as f32;
        let fy = y as f32;
        let nx = self.a * fx + self.c * fy + self.dx;
        let ny = self.b * fx + self.d * fy + self.dy;
        (round_i32(nx), round_i32(ny))
    }

    /// `self` 之后再套一层 `outer`。
    fn then(&self, outer: &Affine) -> Affine {
        Affine {
            a: outer.a * self.a + outer.c * self.b,
            b: outer.b * self.a + outer.d * self.b,
            c: outer.a * self.c + outer.c * self.d,
            d: outer.b * self.c + outer.d * self.d,
            dx: outer.a * self.dx + outer.c * self.dy + outer.dx,
            dy: outer.b * self.dx + outer.d * self.dy + outer.dy,
        }
    }
}

#[derive(Clone, Copy)]
struct Rec {
    tag: u32,
    off: u32,
    len: u32,
}

/// 这个字体的轮廓是哪一派：TrueType 的二次曲线，还是 CFF 的三次曲线。
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum OutlineKind {
    Glyf,
    Cff,
}

pub struct Face<'a> {
    src: &'a dyn Source,
    tables: [Rec; MAX_TABLES],
    n_tables: usize,

    pub face_index: usize,
    pub num_faces: usize,
    pub units_per_em: u16,
    pub num_glyphs: u16,
    pub ascent: i16,
    pub descent: i16,
    pub line_gap: i16,

    long_loca: bool,
    num_h_metrics: u16,
    cmap_off: u32,
    cmap_format: u8,
    hmtx_off: u32,
    loca_off: u32,
    glyf_off: u32,
    kind: OutlineKind,
    cff: Option<cff::Cff>,
}

/// `f32::round` 在 core 里没有（那是 std/libm 的东西），自己来：
/// 先按符号偏半个单位再截断。
fn round_i32(v: f32) -> i32 {
    if v >= 0.0 {
        (v + 0.5) as i32
    } else {
        (v - 0.5) as i32
    }
}

fn be16(b: &[u8]) -> u16 {
    u16::from_be_bytes([b[0], b[1]])
}

fn be32(b: &[u8]) -> u32 {
    u32::from_be_bytes([b[0], b[1], b[2], b[3]])
}

fn u16_at(src: &dyn Source, off: u64) -> Option<u16> {
    let mut b = [0u8; 2];
    if src.read_at(off, &mut b) != 2 {
        return None;
    }
    Some(be16(&b))
}

fn i16_at(src: &dyn Source, off: u64) -> Option<i16> {
    u16_at(src, off).map(|v| v as i16)
}

fn u32_at(src: &dyn Source, off: u64) -> Option<u32> {
    let mut b = [0u8; 4];
    if src.read_at(off, &mut b) != 4 {
        return None;
    }
    Some(be32(&b))
}

/// 从小端/大端混合的字节流里按偏移取值，越界一律返回 None。
struct Cur<'a> {
    b: &'a [u8],
    p: usize,
}

impl<'a> Cur<'a> {
    fn new(b: &'a [u8]) -> Self {
        Self { b, p: 0 }
    }

    fn u8(&mut self) -> Option<u8> {
        let v = *self.b.get(self.p)?;
        self.p += 1;
        Some(v)
    }

    fn i8(&mut self) -> Option<i8> {
        self.u8().map(|v| v as i8)
    }

    fn u16(&mut self) -> Option<u16> {
        let b = self.b.get(self.p..self.p + 2)?;
        self.p += 2;
        Some(be16(b))
    }

    fn i16(&mut self) -> Option<i16> {
        self.u16().map(|v| v as i16)
    }

    fn skip(&mut self, n: usize) -> Option<()> {
        if self.p + n > self.b.len() {
            return None;
        }
        self.p += n;
        Some(())
    }
}

impl<'a> Face<'a> {
    /// 打开一个字体文件里的第 `index` 个字体。`.ttc` 就是集合，
    /// 普通 `.ttf`/`.otf` 当成只有一个字体的集合。
    pub fn open(src: &'a dyn Source, index: usize) -> Option<Self> {
        let mut hdr = [0u8; 12];
        if src.read_at(0, &mut hdr) != 12 {
            return None;
        }

        let mut num_faces = 1usize;
        let mut base = 0u32;
        if be32(&hdr[0..4]) == TAG_TTCF {
            num_faces = be32(&hdr[8..12]) as usize;
            if num_faces == 0 {
                return None;
            }
            let idx = index.min(num_faces - 1);
            base = u32_at(src, 12 + idx as u64 * 4)?;
        }

        let mut sfnt = [0u8; 12];
        if src.read_at(base as u64, &mut sfnt) != 12 {
            return None;
        }
        let n_tables = be16(&sfnt[4..6]) as usize;
        if n_tables == 0 || n_tables > MAX_TABLES {
            return None;
        }

        let mut tables = [Rec {
            tag: 0,
            off: 0,
            len: 0,
        }; MAX_TABLES];
        let mut rec = [0u8; 16];
        let mut rec_off = base as u64 + 12;
        for t in tables.iter_mut().take(n_tables) {
            if src.read_at(rec_off, &mut rec) != 16 {
                return None;
            }
            t.tag = be32(&rec[0..4]);
            t.off = be32(&rec[8..12]);
            t.len = be32(&rec[12..16]);
            rec_off += 16;
        }

        let mut face = Face {
            src,
            tables,
            n_tables,
            face_index: index,
            num_faces,
            units_per_em: 0,
            num_glyphs: 0,
            ascent: 0,
            descent: 0,
            line_gap: 0,
            long_loca: false,
            num_h_metrics: 0,
            cmap_off: 0,
            cmap_format: 0,
            hmtx_off: 0,
            loca_off: 0,
            glyf_off: 0,
            kind: OutlineKind::Glyf,
            cff: None,
        };

        let head = face.table(TAG_HEAD)?;
        face.units_per_em = u16_at(src, head.off as u64 + 18)?;
        face.long_loca = i16_at(src, head.off as u64 + 50)? != 0;
        if face.units_per_em == 0 {
            return None;
        }

        let maxp = face.table(TAG_MAXP)?;
        face.num_glyphs = u16_at(src, maxp.off as u64 + 4)?;

        let hhea = face.table(TAG_HHEA)?;
        face.ascent = i16_at(src, hhea.off as u64 + 4)?;
        face.descent = i16_at(src, hhea.off as u64 + 6)?;
        face.line_gap = i16_at(src, hhea.off as u64 + 8)?;
        face.num_h_metrics = u16_at(src, hhea.off as u64 + 34)?;

        if let Some(hmtx) = face.table(TAG_HMTX) {
            face.hmtx_off = hmtx.off;
        }
        if let Some(loca) = face.table(TAG_LOCA) {
            face.loca_off = loca.off;
        }
        if let Some(glyf) = face.table(TAG_GLYF) {
            face.glyf_off = glyf.off;
        }

        // 中文 TTC 基本都是 OTTO/CFF：没有 glyf，得走 charstring 解释器。
        // 等宽的中文可变字体（Noto Sans Mono CJK VF）用的是 CFF2，两个都认。
        if face.glyf_off == 0 || face.loca_off == 0 {
            let cff_rec = face.table(TAG_CFF).or_else(|| face.table(TAG_CFF2))?;
            face.cff = Some(cff::Cff::parse(src, cff_rec.off)?);
            face.kind = OutlineKind::Cff;
        }

        let cmap = face.table(TAG_CMAP)?;
        let (off, format) = face.pick_cmap(cmap.off)?;
        face.cmap_off = off;
        face.cmap_format = format;

        Some(face)
    }

    fn table(&self, tag: u32) -> Option<Rec> {
        self.tables[..self.n_tables]
            .iter()
            .find(|r| r.tag == tag)
            .copied()
    }

    /// 在一堆 cmap 子表里挑一个能用的：优先完整 Unicode（格式 12），
    /// 其次 BMP（格式 4）。
    fn pick_cmap(&self, cmap: u32) -> Option<(u32, u8)> {
        let n = u16_at(self.src, cmap as u64 + 2)? as usize;
        let mut best: Option<(u32, u8, u8)> = None; // (off, format, score)
        let mut rec = [0u8; 8];
        for i in 0..n {
            if self.src.read_at(cmap as u64 + 4 + i as u64 * 8, &mut rec) != 8 {
                break;
            }
            let platform = be16(&rec[0..2]);
            let encoding = be16(&rec[2..4]);
            let sub = cmap + be32(&rec[4..8]);
            let format = match u16_at(self.src, sub as u64) {
                Some(f) => f as u8,
                None => continue,
            };
            let score = match (format, platform, encoding) {
                (12, 3, 10) | (12, 0, 4) | (12, 0, 6) => 4u8,
                (4, 3, 1) | (4, 0, 3) => 3,
                (12, _, _) => 2,
                (4, _, _) => 2,
                _ => 0,
            };
            if score == 0 {
                continue;
            }
            if best.map(|b| score > b.2).unwrap_or(true) {
                best = Some((sub, format, score));
            }
        }
        best.map(|(off, format, _)| (off, format))
    }

    /// 字符 → 字形号。找不到就是 0（.notdef）。
    pub fn glyph(&self, c: u32) -> u16 {
        match self.cmap_format {
            12 => self.glyph_fmt12(c).unwrap_or(0),
            4 => self.glyph_fmt4(c).unwrap_or(0),
            _ => 0,
        }
    }

    fn glyph_fmt4(&self, c: u32) -> Option<u16> {
        if c > 0xffff {
            return None;
        }
        let c = c as u16;
        let sub = self.cmap_off as u64;
        let seg_x2 = u16_at(self.src, sub + 6)? as usize;
        let segs = seg_x2 / 2;
        let ends = sub + 14;
        let starts = ends + seg_x2 as u64 + 2;
        let deltas = starts + seg_x2 as u64;
        let ranges = deltas + seg_x2 as u64;

        // 段是按 endCode 升序排的，线性扫一遍就够（一般十几段）。
        for i in 0..segs {
            let end = u16_at(self.src, ends + i as u64 * 2)?;
            if end < c {
                continue;
            }
            let start = u16_at(self.src, starts + i as u64 * 2)?;
            if start > c {
                return None;
            }
            let delta = u16_at(self.src, deltas + i as u64 * 2)?;
            let range = u16_at(self.src, ranges + i as u64 * 2)?;
            if range == 0 {
                return Some(c.wrapping_add(delta));
            }
            let at = ranges + i as u64 * 2 + range as u64 + (c - start) as u64 * 2;
            let gid = u16_at(self.src, at)?;
            if gid == 0 {
                return None;
            }
            return Some(gid.wrapping_add(delta));
        }
        None
    }

    fn glyph_fmt12(&self, c: u32) -> Option<u16> {
        let sub = self.cmap_off as u64;
        let groups = u32_at(self.src, sub + 12)? as usize;
        let start = sub + 16;
        let mut lo = 0usize;
        let mut hi = groups;
        while lo < hi {
            let mid = (lo + hi) / 2;
            let g = start + mid as u64 * 12;
            let first = u32_at(self.src, g)?;
            let last = u32_at(self.src, g + 4)?;
            if c < first {
                hi = mid;
            } else if c > last {
                lo = mid + 1;
            } else {
                let glyph = u32_at(self.src, g + 8)?;
                let gid = glyph.checked_add(c - first)?;
                return u16::try_from(gid).ok();
            }
        }
        None
    }

    /// 字形在字体单位下的前进宽度。
    pub fn advance(&self, gid: u16) -> u16 {
        if self.hmtx_off == 0 || self.num_h_metrics == 0 {
            return 0;
        }
        let last = self.num_h_metrics - 1;
        let g = if gid > last { last } else { gid };
        u16_at(self.src, self.hmtx_off as u64 + g as u64 * 4).unwrap_or(0)
    }

    fn loca(&self, gid: u16) -> Option<(u64, u64)> {
        if self.loca_off == 0 || self.glyf_off == 0 {
            return None;
        }
        let base = self.loca_off as u64;
        let (a, b) = if self.long_loca {
            (
                u32_at(self.src, base + gid as u64 * 4)? as u64,
                u32_at(self.src, base + gid as u64 * 4 + 4)? as u64,
            )
        } else {
            (
                u16_at(self.src, base + gid as u64 * 2)? as u64 * 2,
                u16_at(self.src, base + gid as u64 * 2 + 2)? as u64 * 2,
            )
        };
        Some((a, b))
    }

    pub fn outline_kind(&self) -> OutlineKind {
        self.kind
    }

    /// 诊断用：CFF charstring 的原始位置和长度。
    pub fn cff_charstring(&self, gid: u16) -> Option<(u32, usize)> {
        self.cff.as_ref()?.charstring(self.src, gid)
    }

    /// 诊断用：CFF2 的变体数据规模。
    pub fn cff_vstore_info(&self) -> (usize, u16) {
        match self.cff.as_ref() {
            Some(c) => c.vstore_info(),
            None => (0, 0),
        }
    }

    /// 诊断用：CFF 里这个字形归哪个 Font DICT 管。
    pub fn cff_fd(&self, gid: u16) -> usize {
        match self.cff.as_ref() {
            Some(c) => c.fd_of(self.src, gid),
            None => 0,
        }
    }

    /// 诊断用：CFF 里这个字形所属 FD 的局部 subr 位置和条数。
    pub fn cff_fd_subrs(&self, gid: u16) -> (u32, u16) {
        match self.cff.as_ref() {
            Some(c) => c.fd_subrs(self.src, gid),
            None => (0, 0),
        }
    }

    /// CFF 字形：解释 charstring，把轮廓喂给笔。
    pub fn cff_glyph(&self, gid: u16, pen: &mut raster::Pen, scratch: &mut cff::Scratch) -> bool {
        match self.cff.as_ref() {
            Some(cff) => cff.glyph(self.src, gid, pen, scratch),
            None => false,
        }
    }

    /// 取 TrueType 字形轮廓。返回 false 表示这个字形画不出来（空字形算成功）。
    pub fn glyf_outline(&self, gid: u16, scratch: &mut Scratch) -> bool {
        let Scratch { glyf, outline, .. } = scratch;
        outline.clear();
        if gid >= self.num_glyphs {
            return false;
        }
        self.add_glyph(gid, 0, &Affine::IDENTITY, glyf, outline)
    }

    fn add_glyph(
        &self,
        gid: u16,
        depth: usize,
        xf: &Affine,
        buf: &mut [u8; GLYF_BUF],
        out: &mut Outline,
    ) -> bool {
        if depth > MAX_DEPTH {
            return false;
        }
        let Some((start, end)) = self.loca(gid) else {
            return false;
        };
        if end <= start {
            // 空字形（空格之类）：合法，但什么也不贡献。
            return true;
        }
        let len = (end - start) as usize;
        if len > GLYF_BUF {
            return false;
        }
        if self
            .src
            .read_at(self.glyf_off as u64 + start, &mut buf[..len])
            != len
        {
            return false;
        }

        let (contours, body) = {
            let mut cur = Cur::new(&buf[..len]);
            let Some(contours) = cur.i16() else {
                return false;
            };
            let _ = cur.skip(8); // xMin/yMin/xMax/yMax 用不上，边界自己算
            (contours, cur.p)
        };

        if contours >= 0 {
            self.parse_simple(&buf[..len], contours as usize, xf, out)
        } else {
            // parse_composite 自己从 buf 里切出切片，解析完组件表才递归，
            // 这样递归复用 buf 时不会有悬垂借用。
            self.parse_composite(buf, len, body, depth, xf, out)
        }
    }

    fn parse_simple(&self, bytes: &[u8], contours: usize, xf: &Affine, out: &mut Outline) -> bool {
        if contours == 0 || out.contours + contours > MAX_CONTOURS {
            return contours == 0;
        }
        let mut cur = Cur::new(bytes);
        if cur.skip(10).is_none() {
            return false;
        }

        let mut ends = [0u16; MAX_CONTOURS];
        for e in ends.iter_mut().take(contours) {
            match cur.u16() {
                Some(v) => *e = v,
                None => return false,
            }
        }
        let n_points = ends[contours - 1] as usize + 1;
        if n_points > MAX_POINTS || out.n + n_points > MAX_POINTS {
            return false;
        }

        // 跳过 hinting 指令：引导器不跑 hint，跳过去就行。
        let Some(instr_len) = cur.u16() else {
            return false;
        };
        if cur.skip(instr_len as usize).is_none() {
            return false;
        }

        // 标志位，带重复计数。
        let mut flags = [0u8; MAX_POINTS];
        let mut i = 0usize;
        while i < n_points {
            let Some(f) = cur.u8() else {
                return false;
            };
            flags[i] = f;
            i += 1;
            if f & 0x08 != 0 {
                let Some(rep) = cur.u8() else {
                    return false;
                };
                for _ in 0..rep {
                    if i >= n_points {
                        break;
                    }
                    flags[i] = f;
                    i += 1;
                }
            }
        }

        let mut xs = [0i32; MAX_POINTS];
        let mut acc = 0i32;
        for i in 0..n_points {
            let f = flags[i];
            let v = if f & 0x02 != 0 {
                let d = match cur.u8() {
                    Some(d) => d as i32,
                    None => return false,
                };
                if f & 0x10 != 0 {
                    d
                } else {
                    -d
                }
            } else if f & 0x10 != 0 {
                0
            } else {
                match cur.i16() {
                    Some(d) => d as i32,
                    None => return false,
                }
            };
            acc += v;
            xs[i] = acc;
        }

        let mut ys = [0i32; MAX_POINTS];
        acc = 0;
        for i in 0..n_points {
            let f = flags[i];
            let v = if f & 0x04 != 0 {
                let d = match cur.u8() {
                    Some(d) => d as i32,
                    None => return false,
                };
                if f & 0x20 != 0 {
                    d
                } else {
                    -d
                }
            } else if f & 0x20 != 0 {
                0
            } else {
                match cur.i16() {
                    Some(d) => d as i32,
                    None => return false,
                }
            };
            acc += v;
            ys[i] = acc;
        }

        let base = out.n;
        for i in 0..n_points {
            let (x, y) = xf.apply(xs[i], ys[i]);
            out.pts[base + i] = Point {
                x,
                y,
                on: flags[i] & 0x01 != 0,
            };
        }
        for (i, e) in ends.iter().take(contours).enumerate() {
            out.ends[out.contours + i] = base as u16 + *e;
        }
        out.n += n_points;
        out.contours += contours;
        true
    }

    /// 复合字形：先把这个字形的组件列表抄出来，再逐个把被引用的字形
    /// 叠上去。抄出来是必须的——递归会复用同一个 `buf`。
    fn parse_composite(
        &self,
        buf: &mut [u8; GLYF_BUF],
        len: usize,
        start: usize,
        depth: usize,
        xf: &Affine,
        out: &mut Outline,
    ) -> bool {
        let mut cur = Cur::new(&buf[..len]);
        cur.p = start;

        let mut comps = [Affine::IDENTITY; MAX_COMPONENTS];
        let mut gids = [0u16; MAX_COMPONENTS];
        let mut count = 0usize;

        loop {
            if count >= MAX_COMPONENTS {
                return false;
            }
            let Some(flags) = cur.u16() else {
                return false;
            };
            let Some(gid) = cur.u16() else {
                return false;
            };

            let (dx, dy) = if flags & 0x0001 != 0 {
                let a = match cur.i16() {
                    Some(v) => v,
                    None => return false,
                };
                let b = match cur.i16() {
                    Some(v) => v,
                    None => return false,
                };
                if flags & 0x0002 != 0 {
                    (a as f32, b as f32)
                } else {
                    (0.0, 0.0)
                }
            } else {
                let a = match cur.i8() {
                    Some(v) => v,
                    None => return false,
                };
                let b = match cur.i8() {
                    Some(v) => v,
                    None => return false,
                };
                if flags & 0x0002 != 0 {
                    (a as f32, b as f32)
                } else {
                    (0.0, 0.0)
                }
            };

            let mut m = Affine {
                dx,
                dy,
                ..Affine::IDENTITY
            };
            if flags & 0x0008 != 0 {
                let Some(s) = cur.i16() else {
                    return false;
                };
                let s = s as f32 / 16384.0;
                m.a = s;
                m.d = s;
            } else if flags & 0x0040 != 0 {
                let (Some(sx), Some(sy)) = (cur.i16(), cur.i16()) else {
                    return false;
                };
                m.a = sx as f32 / 16384.0;
                m.d = sy as f32 / 16384.0;
            } else if flags & 0x0080 != 0 {
                let (Some(a), Some(b), Some(c), Some(d)) =
                    (cur.i16(), cur.i16(), cur.i16(), cur.i16())
                else {
                    return false;
                };
                m.a = a as f32 / 16384.0;
                m.b = b as f32 / 16384.0;
                m.c = c as f32 / 16384.0;
                m.d = d as f32 / 16384.0;
            }

            comps[count] = m.then(xf);
            gids[count] = gid;
            count += 1;

            if flags & 0x0020 == 0 {
                break;
            }
        }

        for i in 0..count {
            // 每个组件各自递归；buf 被复用没关系，组件表已经抄走了。
            if !self.add_glyph(gids[i], depth + 1, &comps[i], buf, out) {
                return false;
            }
        }
        true
    }
}
