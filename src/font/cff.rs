// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 PlatypuxOS contributors
//!
//! CFF（PostScript 轮廓）里的字形：Type 2 charstring 解释器。
//!
//! 为什么非得有这层：Noto Sans CJK、Source Han 这些中文 TTC 都是
//! `OTTO`/CFF 的，没有 `glyf`/`loca` 表，只认 TrueType 那套根本画不出中文。
//!
//! 只做「取出轮廓」这一件事：把 charstring 里的直线和三次贝塞尔喂给
//! `raster::Pen`，hinting 全部跳过（引导器不做 hint）。CID-keyed 字体
//! 靠 FDArray/FDSelect 找每个字形的私有字典和局部 subr。

use super::Source;
use crate::font::raster::Pen;

// 转义算子（`12 x`）在 dict_walk 里编码成 `0x0c00 | x`，x 是**字节值**。
// 规范里写的 "12 36" 是十进制的 36，也就是字节 0x24 —— 这里踩过一次坑。
const OP_ROS: u16 = 0x0c00 | 30; // CID-keyed 标志
/// CFF2 的 blend 算子。
const BLEND: u16 = 16;
const OP_FDARRAY: u16 = 0x0c00 | 36;
const OP_FDSELECT: u16 = 0x0c00 | 37;
const OP_VSTORE: u16 = 24; // CFF2 的变体数据

const MAX_FD: usize = 32;
/// 一个 CFF2 里最多认多少个 ItemVariationData（vsindex 的上限）。
const MAX_VS: usize = 64;
const CS_MAX: usize = 2048;
/// 栈上限。Type 2（CFF1）的规范值是 48，但 CFF2 把默认放宽到 **513**
/// （Top DICT 没写 MaxStack 就用 513）：blend 一次压几十个操作数，且
/// blend 之间栈不清空，NotoSansMonoCJK-VF 的字形栈深能冲到 57——按 48
/// 分配的话数字被静默丢弃，blend 读到错的 n 把栈剪错，整段笔画就飞了
/// （表象是"某些汉字缺一笔"）。
const STACK_MAX: usize = 513;
/// subr 递归层数。Noto Sans CJK 的拉丁字形能嵌到 6 层（charstring → subr
/// → gsubr → subr → gsubr …），留 8 层余量；缓冲是静态的，8 × 2 KiB。
const DEPTH_MAX: usize = 8;

#[derive(Clone, Copy, Default)]
struct Idx {
    count: u16,
    off_size: u8,
    offs: u32,
    data: u32,
}

#[derive(Clone, Copy, Default)]
struct Fd {
    subrs: u32,
    n_subrs: u16,
    nominal: i32,
    default_width: i32,
}

pub struct Cff {
    /// true 表示 CFF2（可变字体用的那一版）。charstring 里没有宽度，多了 blend。
    cff2: bool,
    charstrings: Idx,
    gsubrs: Idx,
    fdselect: u32,
    fdselect_fmt: u8,
    fds: [Fd; MAX_FD],
    n_fds: usize,
    cid: bool,
    /// 每个 vsindex 对应几个变体区域。blend 时每个默认值后面就跟这么多
    /// 个增量，不知道这个数就分不清哪些操作数是增量、哪些是真坐标。
    regions: [u16; MAX_VS],
    n_vs: usize,
}

/// charstring / subr 的字节缓冲，按递归深度分配。
pub struct Scratch {
    pool: [[u8; CS_MAX]; DEPTH_MAX],
    /// 诊断用：上一次解释失败在哪一步（0 表示没失败）。
    pub code: u8,
}

impl Scratch {
    pub const fn new() -> Self {
        Self {
            pool: [[0; CS_MAX]; DEPTH_MAX],
            code: 0,
        }
    }
}

impl Default for Scratch {
    fn default() -> Self {
        Self::new()
    }
}

fn rd_u8(src: &dyn Source, off: u32) -> Option<u8> {
    let mut b = [0u8; 1];
    if src.read_at(off as u64, &mut b) != 1 {
        return None;
    }
    Some(b[0])
}

fn rd_u16(src: &dyn Source, off: u32) -> Option<u16> {
    let mut b = [0u8; 2];
    if src.read_at(off as u64, &mut b) != 2 {
        return None;
    }
    Some(u16::from_be_bytes(b))
}

fn rd_off(src: &dyn Source, off: u32, size: u8) -> Option<u32> {
    let mut b = [0u8; 4];
    let n = size as usize;
    if n == 0 || n > 4 || src.read_at(off as u64, &mut b[..n]) != n {
        return None;
    }
    let mut v = 0u32;
    for byte in &b[..n] {
        v = (v << 8) | *byte as u32;
    }
    Some(v)
}

/// 读一个 INDEX。
///
/// CFF2 把 count 从 Card16 换成了 Card32 —— 这一条不一样，后面全对不上：
/// 按 16 位读会把 count 读成 0（前两字节是高位），FDArray 直接空掉。
fn read_index(src: &dyn Source, off: u32, cff2: bool) -> Option<(Idx, u32)> {
    let (count, hdr) = if cff2 {
        let mut b = [0u8; 4];
        if src.read_at(off as u64, &mut b) != 4 {
            return None;
        }
        let n = u32::from_be_bytes(b);
        if n > 0xffff {
            return None;
        }
        (n as u16, 4u32)
    } else {
        (rd_u16(src, off)?, 2u32)
    };
    if count == 0 {
        return Some((
            Idx {
                count: 0,
                off_size: 1,
                offs: off + hdr,
                data: off + hdr,
            },
            off + hdr,
        ));
    }
    let off_size = rd_u8(src, off + hdr)?;
    if off_size == 0 || off_size > 4 {
        return None;
    }
    let offs = off + hdr + 1;
    let data = offs + (count as u32 + 1) * off_size as u32;
    let last = rd_off(src, offs + count as u32 * off_size as u32, off_size)?;
    Some((
        Idx {
            count,
            off_size,
            offs,
            data,
        },
        data + last.saturating_sub(1),
    ))
}

fn index_item(src: &dyn Source, idx: &Idx, i: usize) -> Option<(u32, usize)> {
    if i >= idx.count as usize {
        return None;
    }
    let os = idx.off_size as u32;
    let a = rd_off(src, idx.offs + i as u32 * os, idx.off_size)?;
    let b = rd_off(src, idx.offs + (i as u32 + 1) * os, idx.off_size)?;
    if b < a {
        return None;
    }
    Some((idx.data + a - 1, (b - a) as usize))
}

/// 走一遍 DICT：操作数是整数（实数我们不关心，直接跳过）。
///
/// `cff2` 是必须的：CFF2 的 DICT 里 0x18/0x19 是算子（vstore / maxstack），
/// 而在 CFF1 里它们只会出现在数字的编码里。不区分就会把 vstore 当成数字
/// 吞掉，整个 blend 的增量个数也就无从确定。
fn dict_walk<F: FnMut(u16, &[i32])>(buf: &[u8], cff2: bool, mut f: F) {
    let mut stack = [0i32; 32];
    let mut sp = 0usize;
    let mut i = 0usize;
    while i < buf.len() {
        let b0 = buf[i];
        i += 1;
        if b0 <= 21 || (cff2 && (22..=27).contains(&b0)) {
            let op = if b0 == 12 {
                let b1 = match buf.get(i) {
                    Some(v) => *v,
                    None => return,
                };
                i += 1;
                0x0c00 | b1 as u16
            } else {
                b0 as u16
            };
            // CFF2 的 DICT 里也可能有 blend（可变字体的默认值 + 增量）：
            // 我们不套变体，留下默认值就好，别把它当算子回调出去。
            if op == BLEND && sp >= 1 {
                // DICT 里的 blend 操作数就是整段操作数，k 未知时按「只留默认
                // 值」处理：这么多操作数里前 n 个就是默认值。
                let n = stack[sp - 1];
                sp = if n > 0 && (n as usize) < sp {
                    n as usize
                } else {
                    0
                };
                continue;
            }
            f(op, &stack[..sp]);
            sp = 0;
            continue;
        }
        let v = match b0 {
            28 => {
                if i + 1 >= buf.len() {
                    return;
                }
                let v = i16::from_be_bytes([buf[i], buf[i + 1]]) as i32;
                i += 2;
                v
            }
            29 => {
                if i + 3 >= buf.len() {
                    return;
                }
                let v = i32::from_be_bytes([buf[i], buf[i + 1], buf[i + 2], buf[i + 3]]);
                i += 4;
                v
            }
            30 => {
                // 实数（BCD）：跳过直到 nibble 末尾。
                while i < buf.len() {
                    let b = buf[i];
                    i += 1;
                    if b & 0x0f == 0x0f || b >> 4 == 0x0f {
                        break;
                    }
                }
                continue;
            }
            32..=246 => b0 as i32 - 139,
            247..=250 => {
                let b1 = match buf.get(i) {
                    Some(v) => *v as i32,
                    None => return,
                };
                i += 1;
                (b0 as i32 - 247) * 256 + b1 + 108
            }
            251..=254 => {
                let b1 = match buf.get(i) {
                    Some(v) => *v as i32,
                    None => return,
                };
                i += 1;
                -(b0 as i32 - 251) * 256 - b1 - 108
            }
            _ => continue,
        };
        if sp < stack.len() {
            stack[sp] = v;
            sp += 1;
        }
    }
}

/// blend 的操作数是「n 个默认值 + n×k 个增量 + n」，k 是当前 vsindex 的区域
/// 数。我们不套用变体（引导界面用默认实例就够了），把增量丢掉、留下默认值。
///
/// `sp` 里还含着最后那个 n，所以新的栈深是 `sp - 1 - n*k`。增量个数算错
/// 一个，后面的坐标就全错位——字形会画成半截，所以 k 必须从 vstore 里读，
/// 不能靠栈深度猜。
fn trim_blend(sp: usize, n: i32, k: usize) -> usize {
    if n <= 0 || (n as usize) > sp.saturating_sub(1) {
        return 0;
    }
    let n = n as usize;
    let deltas = n.saturating_mul(k);
    if n + deltas > sp - 1 {
        // 数据不够，说明 k 或 n 有一个是错的；保守清空，别画畸形。
        return 0;
    }
    sp - 1 - deltas
}

fn read_buf(src: &dyn Source, off: u32, len: usize, dst: &mut [u8]) -> bool {
    if len > dst.len() {
        return false;
    }
    src.read_at(off as u64, &mut dst[..len]) == len
}

/// 私有字典。`cff2` 只影响 Subrs INDEX 的读法（CFF2 的 count 是 32 位）。
fn parse_private(src: &dyn Source, off: u32, len: u32, cff2: bool) -> Fd {
    let mut fd = Fd::default();
    if len == 0 || len > 1024 {
        return fd;
    }
    let mut buf = [0u8; 1024];
    if !read_buf(src, off, len as usize, &mut buf) {
        return fd;
    }
    let mut subrs_rel = -1i32;
    dict_walk(&buf[..len as usize], cff2, |op, args| match op {
        19 => {
            if let Some(v) = args.last() {
                subrs_rel = *v;
            }
        }
        20 => {
            if let Some(v) = args.last() {
                fd.default_width = *v;
            }
        }
        21 => {
            if let Some(v) = args.last() {
                fd.nominal = *v;
            }
        }
        _ => {}
    });
    if subrs_rel > 0 {
        fd.subrs = off.wrapping_add(subrs_rel as u32);
        if let Some((idx, _)) = read_index(src, fd.subrs, cff2) {
            fd.n_subrs = idx.count;
        } else {
            fd.subrs = 0;
        }
    }
    fd
}

/// CFF2 的变体数据（ItemVariationStore）。我们不需要区域坐标，只要每个
/// vsindex 带几个区域——它决定 blend 每个值后面跟几个增量。
fn parse_vstore(src: &dyn Source, off: u32) -> ([u16; MAX_VS], usize) {
    let mut regions = [0u16; MAX_VS];
    let mut n = 0usize;
    // CFF2 的 vstore 块前面挂了一个 Card16 长度（OpenType 的 ItemVariationStore
    // 本身没有这个字段），跳过它才是 format。
    let off = off + 2;
    if rd_u16(src, off) != Some(1) {
        return (regions, 0);
    }
    let Some(count) = rd_u16(src, off + 6) else {
        return (regions, 0);
    };
    for i in 0..count as u32 {
        if n >= MAX_VS {
            break;
        }
        let Some(rel) = rd_off(src, off + 8 + i * 4, 4) else {
            break;
        };
        // ItemVariationData：itemCount、wordDeltaCount、regionIndexCount。
        let Some(rc) = rd_u16(src, off + rel + 4) else {
            break;
        };
        regions[n] = rc;
        n += 1;
    }
    (regions, n)
}

/// Top DICT 里我们关心的几项。偏移都已经加上表起点，是文件里的绝对位置。
struct Top {
    charstrings: u32,
    private: (u32, u32),
    fdarray: u32,
    fdselect: u32,
    vstore: u32,
    cid: bool,
}

fn read_top(dict: &[u8], off: u32, cff2: bool) -> Top {
    let mut t = Top {
        charstrings: 0,
        private: (0, 0),
        fdarray: 0,
        fdselect: 0,
        vstore: 0,
        cid: false,
    };
    dict_walk(dict, cff2, |op, args| match op {
        17 => {
            if let Some(v) = args.last() {
                t.charstrings = off + *v as u32;
            }
        }
        18 => {
            if args.len() >= 2 {
                t.private = (args[0] as u32, off + args[1] as u32);
            }
        }
        OP_ROS => t.cid = true,
        OP_FDARRAY => {
            if let Some(v) = args.last() {
                t.fdarray = off + *v as u32;
            }
        }
        OP_FDSELECT => {
            if let Some(v) = args.last() {
                t.fdselect = off + *v as u32;
            }
        }
        OP_VSTORE => {
            if let Some(v) = args.last() {
                t.vstore = off + *v as u32;
            }
        }
        _ => {}
    });
    t
}

impl Cff {
    /// `off` 是 CFF / CFF2 表在文件里的起点。
    pub fn parse(src: &dyn Source, off: u32) -> Option<Cff> {
        match rd_u8(src, off)? {
            1 => Self::parse_v1(src, off),
            // CFF2：同样是 PostScript 光栅化，但索引和 charstring 都有改动，
            // 中文等宽可变字体（Noto Sans Mono CJK VF）就是这一种。
            2 => Self::parse_v2(src, off),
            _ => None,
        }
    }

    fn parse_v1(src: &dyn Source, off: u32) -> Option<Cff> {
        let hdr_size = rd_u8(src, off + 2)? as u32;
        if hdr_size < 4 {
            return None;
        }
        let mut pos = off + hdr_size;

        // 顺序是 Header → Name → Top DICT → String → Global Subr。
        // Top DICT 排在 String 前面，写反了会一路读成垃圾。
        let (_, next) = read_index(src, pos, false)?; // Name INDEX
        pos = next;
        let (top_index, next) = read_index(src, pos, false)?; // Top DICT INDEX
        pos = next;
        let (_, next) = read_index(src, pos, false)?; // String INDEX
        pos = next;
        let (gsubrs, _) = read_index(src, pos, false)?; // Global Subr INDEX

        let (top_off, top_len) = index_item(src, &top_index, 0)?;
        if top_len > 1024 {
            return None;
        }
        let mut top = [0u8; 1024];
        if !read_buf(src, top_off, top_len, &mut top) {
            return None;
        }
        let t = read_top(&top[..top_len], off, false);
        Self::build(src, off, t, gsubrs, false)
    }

    fn parse_v2(src: &dyn Source, off: u32) -> Option<Cff> {
        let hdr_size = rd_u8(src, off + 2)? as u32;
        let top_len = rd_u16(src, off + 3)? as u32;
        if hdr_size < 5 || top_len == 0 || top_len > 1024 {
            return None;
        }
        let top_off = off + hdr_size;
        // CFF2 没有 Name / String INDEX，Top DICT 也不是 INDEX 而是一段裸
        // DICT 数据（长度写在头里），后面紧跟 Global Subr INDEX。
        let (gsubrs, _) = read_index(src, top_off + top_len, true)?;
        let mut top = [0u8; 1024];
        if !read_buf(src, top_off, top_len as usize, &mut top) {
            return None;
        }
        let mut t = read_top(&top[..top_len as usize], off, true);
        // CFF2 没有 ROS，但有 FDArray 就是 CID 风格（每个字形归一个 FD）。
        t.cid = t.fdarray != 0;
        Self::build(src, off, t, gsubrs, true)
    }

    fn build(src: &dyn Source, off: u32, t: Top, gsubrs: Idx, cff2: bool) -> Option<Cff> {
        if t.charstrings == 0 {
            return None;
        }
        let (charstrings, _) = read_index(src, t.charstrings, cff2)?;

        let mut fds = [Fd::default(); MAX_FD];
        let mut n_fds = 0usize;
        if t.fdarray != 0 {
            let (idx, _) = read_index(src, t.fdarray, cff2)?;
            for i in 0..idx.count as usize {
                if n_fds >= MAX_FD {
                    break;
                }
                let Some((d_off, d_len)) = index_item(src, &idx, i) else {
                    break;
                };
                if d_len > 1024 {
                    continue;
                }
                let mut dict = [0u8; 1024];
                if !read_buf(src, d_off, d_len, &mut dict) {
                    continue;
                }
                let mut priv_off = 0u32;
                let mut priv_len = 0u32;
                dict_walk(&dict[..d_len], cff2, |op, args| {
                    if op == 18 && args.len() >= 2 {
                        // Font DICT 里的 Private 偏移是相对 **CFF 表起点** 的，
                        // 不是相对这个 Font DICT 自己的起点（规范原文如此，
                        // 按后者算会读到一堆垃圾，字形直接空掉）。
                        priv_len = args[0] as u32;
                        priv_off = off + args[1] as u32;
                    }
                });
                fds[n_fds] = parse_private(src, priv_off, priv_len, cff2);
                n_fds += 1;
            }
        }
        if n_fds == 0 {
            fds[0] = parse_private(src, t.private.1, t.private.0, cff2);
            n_fds = 1;
        }

        let fdselect_fmt = if t.fdselect != 0 {
            rd_u8(src, t.fdselect).unwrap_or(0)
        } else {
            0
        };

        let (regions, n_vs) = if cff2 && t.vstore != 0 {
            parse_vstore(src, t.vstore)
        } else {
            ([0u16; MAX_VS], 0)
        };

        Some(Cff {
            cff2,
            regions,
            n_vs,
            charstrings,
            gsubrs,
            fdselect: t.fdselect,
            fdselect_fmt,
            fds,
            n_fds,
            cid: t.cid,
        })
    }

    fn fd_index(&self, src: &dyn Source, gid: u16) -> usize {
        if !self.cid || self.fdselect == 0 {
            return 0;
        }
        let f = match self.fdselect_fmt {
            0 => rd_u8(src, self.fdselect + 1 + gid as u32).map(|v| v as usize),
            3 => {
                let n_ranges = rd_u16(src, self.fdselect + 1).unwrap_or(0) as usize;
                let base = self.fdselect + 3;
                let mut found = None;
                let mut i = 0usize;
                while i < n_ranges && i < 512 {
                    let first = match rd_u16(src, base + i as u32 * 3) {
                        Some(v) => v,
                        None => break,
                    };
                    let fd = match rd_u8(src, base + i as u32 * 3 + 2) {
                        Some(v) => v as usize,
                        None => break,
                    };
                    if gid >= first {
                        if i + 1 >= n_ranges {
                            found = Some(fd);
                            break;
                        }
                        let next = rd_u16(src, base + (i as u32 + 1) * 3).unwrap_or(u16::MAX);
                        if gid < next {
                            found = Some(fd);
                            break;
                        }
                    }
                    i += 1;
                }
                found
            }
            _ => None,
        };
        match f {
            Some(v) if v < self.n_fds => v,
            _ => 0,
        }
    }

    /// 诊断用：这个字形归哪个 Font DICT 管。
    pub fn fd_of(&self, src: &dyn Source, gid: u16) -> usize {
        self.fd_index(src, gid)
    }

    /// 诊断用：这个字形所属 FD 的局部 subr INDEX 位置与条数。
    pub fn fd_subrs(&self, src: &dyn Source, gid: u16) -> (u32, u16) {
        let fd = &self.fds[self.fd_index(src, gid)];
        (fd.subrs, fd.n_subrs)
    }

    /// 诊断用：取 charstring 原始字节。
    pub fn charstring(&self, src: &dyn Source, gid: u16) -> Option<(u32, usize)> {
        index_item(src, &self.charstrings, gid as usize)
    }

    pub fn fd_count(&self) -> usize {
        self.n_fds
    }

    /// 诊断用：(vsindex 个数, 第一个 vsindex 的区域数)。
    pub fn vstore_info(&self) -> (usize, u16) {
        (self.n_vs, self.regions.first().copied().unwrap_or(0))
    }

    /// 解释 gid 对应的 charstring，把轮廓喂给 `pen`。
    pub fn glyph(&self, src: &dyn Source, gid: u16, pen: &mut Pen, scratch: &mut Scratch) -> bool {
        let Some((off, len)) = index_item(src, &self.charstrings, gid as usize) else {
            return false;
        };
        if len == 0 {
            return true; // 空字形，比如空格
        }
        if len > CS_MAX || !read_buf(src, off, len, &mut scratch.pool[0]) {
            return false;
        }
        let fd = self.fds[self.fd_index(src, gid)];
        let mut st = State::new();
        self.run(src, 0, len, &fd, pen, &mut st, scratch)
    }

    #[allow(clippy::too_many_arguments)]
    fn run(
        &self,
        src: &dyn Source,
        depth: usize,
        len: usize,
        fd: &Fd,
        pen: &mut Pen,
        st: &mut State,
        scratch: &mut Scratch,
    ) -> bool {
        if depth >= DEPTH_MAX {
            return false;
        }
        let mut i = 0usize;
        // 借用池子里这一层的缓冲；递归前先把长度算出来，避免交叉借用。
        let mut stack = st.stack;
        let mut sp = st.sp;
        let mut x = st.x;
        let mut y = st.y;

        macro_rules! flush {
            () => {{
                st.stack = stack;
                st.sp = sp;
                st.x = x;
                st.y = y;
            }};
        }

        // 失败时顺手记下原因编号，方便在宿主侧定位（code=0 表示成功）。
        macro_rules! fail {
            ($n:expr) => {{
                flush!();
                scratch.code = $n;
                return false;
            }};
        }

        loop {
            if i >= len {
                st.stack = stack;
                st.sp = sp;
                st.x = x;
                st.y = y;
                return true;
            }
            let b0 = scratch.pool[depth][i];
            i += 1;

            if b0 == 28 || b0 >= 32 {
                let v = match b0 {
                    28 => {
                        if i + 1 >= len {
                            fail!(1);
                        }
                        let v = i16::from_be_bytes([
                            scratch.pool[depth][i],
                            scratch.pool[depth][i + 1],
                        ]) as i32;
                        i += 2;
                        v
                    }
                    32..=246 => b0 as i32 - 139,
                    247..=250 => {
                        if i >= len {
                            fail!(2);
                        }
                        let b1 = scratch.pool[depth][i] as i32;
                        i += 1;
                        (b0 as i32 - 247) * 256 + b1 + 108
                    }
                    251..=254 => {
                        if i >= len {
                            fail!(3);
                        }
                        let b1 = scratch.pool[depth][i] as i32;
                        i += 1;
                        -(b0 as i32 - 251) * 256 - b1 - 108
                    }
                    _ => {
                        // 255：16.16 定点
                        if i + 3 >= len {
                            fail!(4);
                        }
                        let b = &scratch.pool[depth];
                        let v = i32::from_be_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]]);
                        i += 4;
                        v / 65536
                    }
                };
                if sp < STACK_MAX {
                    stack[sp] = v;
                    sp += 1;
                }
                continue;
            }

            // 宽度：CFF1 的第一个清除栈的算子可能多带一个操作数，丢掉。
            // CFF2 的 charstring 不带宽度，多出来的操作数是真坐标，不能丢。
            let mut base = 0usize;
            match b0 {
                1 | 3 | 18 | 23 | 19 | 20 => {
                    if !self.cff2 && sp % 2 == 1 {
                        base = 1;
                    }
                    // 竖笔画数决定 hintmask 后面要跳过几个字节，两种版本都算。
                    st.stems += (sp - base) / 2;
                }
                21 if !self.cff2 && sp == 3 => base = 1,
                22 | 4 if !self.cff2 && sp == 2 => base = 1,
                14 if !self.cff2 && (sp == 1 || sp == 5) => base = 1,
                _ => {}
            }
            let a = &stack[base..sp];

            match b0 {
                // ---- 提示：只统计数量，不执行 ----
                1 | 3 | 18 | 23 => sp = 0,
                19 | 20 => {
                    sp = 0;
                    i += st.stems.div_ceil(8);
                }

                // ---- 移动 ----
                21 => {
                    if a.len() >= 2 {
                        x += a[0];
                        y += a[1];
                    }
                    pen.move_to(x, y);
                    sp = 0;
                }
                22 => {
                    if let Some(d) = a.last() {
                        x += *d;
                    }
                    pen.move_to(x, y);
                    sp = 0;
                }
                4 => {
                    if let Some(d) = a.last() {
                        y += *d;
                    }
                    pen.move_to(x, y);
                    sp = 0;
                }

                // ---- 直线 ----
                5 => {
                    let mut k = 0;
                    while k + 1 < a.len() {
                        x += a[k];
                        y += a[k + 1];
                        pen.line_to(x, y);
                        k += 2;
                    }
                    sp = 0;
                }
                6 | 7 => {
                    let mut horiz = b0 == 6;
                    for d in a {
                        if horiz {
                            x += *d;
                        } else {
                            y += *d;
                        }
                        pen.line_to(x, y);
                        horiz = !horiz;
                    }
                    sp = 0;
                }

                // ---- 曲线 ----
                8 => {
                    let mut k = 0;
                    while k + 5 < a.len() {
                        let c1 = (x + a[k], y + a[k + 1]);
                        let c2 = (c1.0 + a[k + 2], c1.1 + a[k + 3]);
                        x = c2.0 + a[k + 4];
                        y = c2.1 + a[k + 5];
                        pen.curve_to(c1.0, c1.1, c2.0, c2.1, x, y);
                        k += 6;
                    }
                    sp = 0;
                }
                24 => {
                    // rcurveline：曲线若干 + 最后一条直线
                    let n = a.len();
                    if n >= 8 {
                        let mut k = 0;
                        while k + 5 < n - 2 {
                            let c1 = (x + a[k], y + a[k + 1]);
                            let c2 = (c1.0 + a[k + 2], c1.1 + a[k + 3]);
                            x = c2.0 + a[k + 4];
                            y = c2.1 + a[k + 5];
                            pen.curve_to(c1.0, c1.1, c2.0, c2.1, x, y);
                            k += 6;
                        }
                        x += a[n - 2];
                        y += a[n - 1];
                        pen.line_to(x, y);
                    }
                    sp = 0;
                }
                25 => {
                    // rlinecurve：直线若干 + 一条曲线
                    let n = a.len();
                    if n >= 8 {
                        let mut k = 0;
                        while k + 1 < n - 6 {
                            x += a[k];
                            y += a[k + 1];
                            pen.line_to(x, y);
                            k += 2;
                        }
                        let c1 = (x + a[n - 6], y + a[n - 5]);
                        let c2 = (c1.0 + a[n - 4], c1.1 + a[n - 3]);
                        x = c2.0 + a[n - 2];
                        y = c2.1 + a[n - 1];
                        pen.curve_to(c1.0, c1.1, c2.0, c2.1, x, y);
                    }
                    sp = 0;
                }
                26 => {
                    // vvcurveto：可选的 dx1，然后 dy1 dx2 dy2 dy3 ...
                    let mut k = 0;
                    let mut dx1 = 0;
                    if a.len() % 4 == 1 {
                        dx1 = a[0];
                        k = 1;
                    }
                    while k + 3 < a.len() {
                        let c1 = (x + dx1, y + a[k]);
                        let c2 = (c1.0 + a[k + 1], c1.1 + a[k + 2]);
                        x = c2.0;
                        y = c2.1 + a[k + 3];
                        pen.curve_to(c1.0, c1.1, c2.0, c2.1, x, y);
                        dx1 = 0;
                        k += 4;
                    }
                    sp = 0;
                }
                27 => {
                    // hhcurveto：可选的 dy1
                    let mut k = 0;
                    let mut dy1 = 0;
                    if a.len() % 4 == 1 {
                        dy1 = a[0];
                        k = 1;
                    }
                    while k + 3 < a.len() {
                        let c1 = (x + a[k], y + dy1);
                        let c2 = (c1.0 + a[k + 1], c1.1 + a[k + 2]);
                        x = c2.0 + a[k + 3];
                        y = c2.1;
                        pen.curve_to(c1.0, c1.1, c2.0, c2.1, x, y);
                        dy1 = 0;
                        k += 4;
                    }
                    sp = 0;
                }
                30 | 31 => {
                    // vhcurveto / hvcurveto：方向交替
                    let mut horiz = b0 == 31;
                    let mut k = 0;
                    let n = a.len();
                    while k + 3 < n {
                        // 最后一个四元组可能多带一个 delta
                        let last = k + 4 == n - 1;
                        let extra = if last { a[n - 1] } else { 0 };
                        let (c1, c2);
                        if horiz {
                            c1 = (x + a[k], y);
                            c2 = (c1.0 + a[k + 1], c1.1 + a[k + 2]);
                            x = c2.0 + extra;
                            y = c2.1 + a[k + 3];
                        } else {
                            c1 = (x, y + a[k]);
                            c2 = (c1.0 + a[k + 1], c1.1 + a[k + 2]);
                            x = c2.0 + a[k + 3];
                            y = c2.1 + extra;
                        }
                        pen.curve_to(c1.0, c1.1, c2.0, c2.1, x, y);
                        horiz = !horiz;
                        k += 4;
                    }
                    sp = 0;
                }

                // ---- CFF2 可变字体 ----
                15 => {
                    // vsindex：挑一组变体区域，决定后面 blend 的增量个数。
                    if let Some(v) = a.last() {
                        st.vsindex = (*v).clamp(0, MAX_VS as i32 - 1) as usize;
                    }
                    sp = 0;
                }
                16 => {
                    if sp == 0 {
                        continue;
                    }
                    let k = self.regions[st.vsindex.min(self.n_vs.saturating_sub(1))] as usize;
                    sp = trim_blend(sp, stack[sp - 1], k);
                }

                // ---- subr ----
                10 | 29 => {
                    let Some(rel) = a.last().copied() else {
                        fail!(5);
                    };
                    let index = if b0 == 10 {
                        if fd.subrs == 0 {
                            fail!(6);
                        }
                        match read_index(src, fd.subrs, self.cff2) {
                            Some((i, _)) => i,
                            None => {
                                fail!(7);
                            }
                        }
                    } else {
                        self.gsubrs
                    };
                    let bias = if index.count < 1240 {
                        107
                    } else if index.count < 33900 {
                        1131
                    } else {
                        32768
                    };
                    let want = rel + bias;
                    if want < 0 {
                        fail!(8);
                    }
                    let Some((sub_off, sub_len)) = index_item(src, &index, want as usize) else {
                        fail!(9);
                    };
                    if sub_len > CS_MAX {
                        fail!(10);
                    }
                    // 池子只有 DEPTH_MAX 层，递归前必须自己把住边界，
                    // 否则 pool[depth + 1] 会越界 panic。
                    if depth + 1 >= DEPTH_MAX {
                        fail!(12);
                    }

                    // 只弹出索引这一个操作数；前面的操作数（比如宽度）要留给
                    // subr 里的算子，所以栈里剩下的原样带进去。
                    st.stack = stack;
                    st.sp = sp - 1;
                    st.x = x;
                    st.y = y;
                    if !read_buf(src, sub_off, sub_len, &mut scratch.pool[depth + 1]) {
                        fail!(11);
                    }
                    if !self.run(src, depth + 1, sub_len, fd, pen, st, scratch) {
                        return false;
                    }
                    stack = st.stack;
                    sp = st.sp;
                    x = st.x;
                    y = st.y;
                }
                11 => {
                    flush!();
                    return true;
                }
                14 => {
                    flush!();
                    return true;
                }

                // ---- 12 开头的扩展算子 ----
                12 => {
                    if i >= len {
                        fail!(11);
                    }
                    let b1 = scratch.pool[depth][i];
                    i += 1;
                    match b1 {
                        35 => {
                            // flex：13 个操作数
                            if a.len() >= 13 {
                                let mut k = 0;
                                for _ in 0..2 {
                                    let c1 = (x + a[k], y + a[k + 1]);
                                    let c2 = (c1.0 + a[k + 2], c1.1 + a[k + 3]);
                                    x = c2.0 + a[k + 4];
                                    y = c2.1 + a[k + 5];
                                    pen.curve_to(c1.0, c1.1, c2.0, c2.1, x, y);
                                    k += 6;
                                }
                                x += a[12];
                            }
                        }
                        34 => {
                            // hflex：7 个操作数
                            if a.len() >= 7 {
                                let y0 = y;
                                let c1 = (x + a[0], y);
                                let c2 = (c1.0 + a[1], c1.1 + a[2]);
                                let p1 = (c2.0 + a[3], y0);
                                pen.curve_to(c1.0, c1.1, c2.0, c2.1, p1.0, p1.1);
                                let c3 = (p1.0 + a[4], y0);
                                let c4 = (c3.0 + a[5], y0 - a[2]);
                                let p2 = (c4.0 + a[6], y0);
                                pen.curve_to(c3.0, c3.1, c4.0, c4.1, p2.0, p2.1);
                                x = p2.0;
                                y = y0;
                            }
                        }
                        36 => {
                            // hflex1：9 个操作数
                            if a.len() >= 9 {
                                let y0 = y;
                                let c1 = (x + a[0], y + a[1]);
                                let c2 = (c1.0 + a[2], c1.1 + a[3]);
                                let p1 = (c2.0 + a[4], c2.1);
                                pen.curve_to(c1.0, c1.1, c2.0, c2.1, p1.0, p1.1);
                                let c3 = (p1.0 + a[5], p1.1);
                                let c4 = (c3.0 + a[6], c3.1 + a[7]);
                                let p2 = (c4.0 + a[8], y0 - (a[1] + a[3] + a[7]));
                                pen.curve_to(c3.0, c3.1, c4.0, c4.1, p2.0, p2.1);
                                x = p2.0;
                                y = p2.1;
                            }
                        }
                        37 => {
                            // flex1：11 个操作数
                            if a.len() >= 11 {
                                let (sx, sy) = (x, y);
                                let dx: i32 = a[0] + a[2] + a[4] + a[6] + a[8];
                                let dy: i32 = a[1] + a[3] + a[5] + a[7] + a[9];
                                let mut k = 0;
                                for _ in 0..2 {
                                    let c1 = (x + a[k], y + a[k + 1]);
                                    let c2 = (c1.0 + a[k + 2], c1.1 + a[k + 3]);
                                    x = c2.0 + a[k + 4];
                                    y = c2.1 + a[k + 5];
                                    pen.curve_to(c1.0, c1.1, c2.0, c2.1, x, y);
                                    k += 6;
                                }
                                if dx.abs() > dy.abs() {
                                    x = sx + dx + a[10];
                                    y = sy;
                                } else {
                                    x = sx;
                                    y = sy + dy + a[10];
                                }
                                pen.curve_to(x, y, x, y, x, y);
                            }
                        }
                        _ => {}
                    }
                    sp = 0;
                }
                _ => sp = 0,
            }
        }
    }
}

struct State {
    stack: [i32; STACK_MAX],
    sp: usize,
    x: i32,
    y: i32,
    stems: usize,
    /// CFF2：当前用的那组变体区域（blend 的增量个数由它决定）。
    vsindex: usize,
}

impl State {
    fn new() -> Self {
        Self {
            stack: [0; STACK_MAX],
            sp: 0,
            x: 0,
            y: 0,
            stems: 0,
            vsindex: 0,
        }
    }
}
