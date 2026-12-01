// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 PlatypuxOS contributors
//!
//! 自己画的字符终端：直接往帧缓冲里写像素，完全不经过固件的 ConOut。
//!
//! 字体分三种角色，各自独立加载、按字符选最合适的那个：
//!
//! | 角色 | 默认字体 | 用途 |
//! |------|----------|------|
//! | 拉丁 | Adwaita Mono | 主字体，格子宽度和行高都按它算 |
//! | CJK  | Noto Sans Mono CJK | 汉字、假名、全角标点 |
//! | emoji| Noto Emoji | 表情符号 |
//!
//! 分成三个文件不是洁癖：等宽西文字体几乎没有汉字，而中文字体里的拉丁
//! 字母要么难看要么不是等宽；emoji 又常常是另一份（还可能是彩色的）。
//! 一个文件撑不住整屏界面。
//!
//! 网格按拉丁字体的前进宽度定，CJK 和 emoji 占两格。颜色沿用 EFI 的属性
//! 字节：低 4 位前景、高 4 位背景，查 16 色 VGA 调色板。

use crate::efi::display;
use crate::efi::fs;
use crate::efi::gop::{self, Fb};
use crate::font::{raster, Face, Source};
use crate::sync::SyncCell;

/// 字体角色。
pub const ROLE_LATIN: usize = 0;
pub const ROLE_CJK: usize = 1;
pub const ROLE_EMOJI: usize = 2;
pub const N_ROLES: usize = 3;

/// 字形缓存槽数。引导器的菜单顶多用到几十个字形，128 槽够用得很。
const SLOTS: usize = 128;
const SLOT_BYTES: usize = raster::MAX_W * raster::MAX_H;

pub const ATTR_DEFAULT: u8 = 0x07;

/// 默认字号（em 的像素高度）。16 px 在 1080p 上是 120x67 的网格，
/// 在 768p 上也有 80x45，足够摆菜单。
pub const DEFAULT_PX: i32 = 16;
const PX_MIN: i32 = 10;
const PX_MAX: i32 = 32;

/// 每个角色没在配置里指定时按顺序找的几个路径。
/// 名字就按发行版里的原名写，用户把字体丢到 ESP 上时直接照抄文件名即可。
pub const DEFAULT_FONTS: [&[&str]; N_ROLES] = [
    &[
        "/boot/font.ttf",
        "/boot/fonts/AdwaitaMono-Regular.ttf",
        "/EFI/Platypux/font.ttf",
        "/boot/font.ttc",
        "/EFI/Platypux/font.ttc",
    ],
    &[
        "/boot/font-cjk.ttc",
        "/boot/fonts/NotoSansMonoCJK-VF.ttc",
        "/boot/fonts/NotoSansMonoCJK-Regular.otf",
        "/boot/fonts/NotoSansCJK-Regular.ttc",
        "/EFI/Platypux/font-cjk.ttc",
    ],
    &[
        "/boot/font-emoji.ttf",
        "/boot/fonts/NotoEmoji-Regular.ttf",
        "/boot/fonts/NotoColorEmoji.ttf",
        "/EFI/Platypux/font-emoji.ttf",
    ],
];

/// 每个角色的默认 face 序号。Noto 的中文 TTC 里第 2 份是简体（SC），
/// 西文和 emoji 都是单字体文件，取 0。
pub const DEFAULT_FACE: [usize; N_ROLES] = [0, 2, 0];

const VGA: [(u8, u8, u8); 16] = [
    (0, 0, 0),
    (0, 0, 170),
    (0, 170, 0),
    (0, 170, 170),
    (170, 0, 0),
    (170, 0, 170),
    (170, 85, 0),
    (170, 170, 170),
    (85, 85, 85),
    (85, 85, 255),
    (85, 255, 85),
    (85, 255, 255),
    (255, 85, 85),
    (255, 85, 255),
    (255, 255, 85),
    (255, 255, 255),
];

#[derive(Clone, Copy)]
struct Slot {
    gid: u16,
    role: u8,
    used: bool,
    w: u8,
    h: u8,
    left: i16,
    top: i16,
}

impl Slot {
    const EMPTY: Slot = Slot {
        gid: 0,
        role: 0,
        used: false,
        w: 0,
        h: 0,
        left: 0,
        top: 0,
    };
}

/// 一个角色装进来的东西：字体本体 + 它来自哪儿（排障要打印）。
struct FaceSlot {
    face: Option<Face<'static>>,
    path: [u8; 64],
    index: usize,
}

impl FaceSlot {
    const EMPTY: FaceSlot = FaceSlot {
        face: None,
        path: [0; 64],
        index: 0,
    };

    fn path_str(&self) -> &str {
        let n = self.path.iter().position(|b| *b == 0).unwrap_or(0);
        core::str::from_utf8(&self.path[..n]).unwrap_or("")
    }

    fn set_path(&mut self, path: &str) {
        self.path = [0; 64];
        let n = path.len().min(self.path.len() - 1);
        self.path[..n].copy_from_slice(&path.as_bytes()[..n]);
    }
}

pub struct Term {
    fb: Fb,
    faces: [FaceSlot; N_ROLES],
    scratch: raster::Scratch,

    px: i32,
    ascent: i32,
    descent: i32,
    cell_w: i32,
    cell_h: i32,
    cols: i32,
    rows: i32,

    cx: i32,
    cy: i32,
    attr: u8,

    slots: [Slot; SLOTS],
    arena: [u8; SLOTS * SLOT_BYTES],
    next: usize,
}

impl Term {
    const fn new() -> Self {
        Self {
            fb: Fb::new(),
            faces: [FaceSlot::EMPTY; N_ROLES],
            scratch: raster::Scratch::new(),
            px: 16,
            ascent: 12,
            descent: 4,
            cell_w: 8,
            cell_h: 16,
            cols: 1,
            rows: 1,
            cx: 0,
            cy: 0,
            attr: ATTR_DEFAULT,
            slots: [Slot::EMPTY; SLOTS],
            arena: [0; SLOTS * SLOT_BYTES],
            next: 0,
        }
    }

    fn reset_cache(&mut self) {
        self.slots = [Slot::EMPTY; SLOTS];
        self.next = 0;
    }

    /// 量一遍网格。用拉丁字体定格宽和行高：界面里的横线、竖线、光标都
    /// 是按格子算的，拿 CJK 字体量出来会和西文标题对不上。
    fn layout(&mut self) {
        let metrics = [ROLE_LATIN, ROLE_CJK, ROLE_EMOJI]
            .into_iter()
            .find_map(|r| self.faces[r].face.as_ref().map(|f| (r, f.units_per_em)));
        let Some((role, upem)) = metrics else {
            return;
        };
        let upem = upem as i32;
        if let Some(face) = self.faces[role].face.as_ref() {
            self.ascent = (face.ascent as i32 * self.px + upem / 2) / upem;
            self.descent = (-(face.descent as i32) * self.px + upem / 2) / upem;
        }
        if self.descent < 0 {
            self.descent = 0;
        }

        // 等宽网格：取 ASCII 里最宽的前进宽度，免得 W 挤到隔壁格子里。
        let mut w = 0i32;
        if let Some(face) = self.faces[role].face.as_ref() {
            for c in ['M', 'W', 'm', 'w', '@', '0'] {
                let gid = face.glyph(c as u32);
                w = w.max(raster::advance_px(face, gid, self.px));
            }
        }
        self.cell_w = w.max(self.px / 2).max(1);
        self.cell_h = (self.ascent + self.descent + 1).max(self.px);

        let fb = self.fb;
        self.cols = ((fb.width as i32) / self.cell_w).max(1);
        self.rows = ((fb.height as i32) / self.cell_h).max(1);
    }

    // ---- 像素 ----

    fn pack(&self, r: u8, g: u8, b: u8) -> u32 {
        fn scale(v: u8, size: u8) -> u32 {
            if size == 0 {
                0
            } else if size >= 8 {
                (v as u32) << (size - 8)
            } else {
                (v as u32) >> (8 - size)
            }
        }
        let fb = self.fb;
        (scale(r, fb.red_size) << fb.red_shift)
            | (scale(g, fb.green_size) << fb.green_shift)
            | (scale(b, fb.blue_size) << fb.blue_shift)
    }

    fn stride(&self) -> i32 {
        (self.fb.pitch / 4) as i32
    }

    fn put(&self, x: i32, y: i32, color: u32) {
        if x < 0 || y < 0 || x >= self.fb.width as i32 || y >= self.fb.height as i32 {
            return;
        }
        let off = y * self.stride() + x;
        unsafe {
            (self.fb.address as *mut u32)
                .add(off as usize)
                .write_volatile(color);
        }
    }

    /// 填一块矩形。裁剪只做一次，之后按行直接写——这个函数在清屏时要跑
    /// 上百万次，逐像素调 `put` 的边界判断全是白费。
    fn fill(&self, x: i32, y: i32, w: i32, h: i32, color: u32) {
        let x0 = x.max(0);
        let y0 = y.max(0);
        let x1 = (x + w).min(self.fb.width as i32);
        let y1 = (y + h).min(self.fb.height as i32);
        if x1 <= x0 || y1 <= y0 {
            return;
        }
        let stride = self.stride();
        let n = (x1 - x0) as usize;
        let base = self.fb.address as *mut u32;
        for row in y0..y1 {
            let p = unsafe { base.add((row * stride + x0) as usize) };
            for i in 0..n {
                unsafe { p.add(i).write_volatile(color) };
            }
        }
        // 帧缓冲在 GOP 下就是显存，写完即生效；virtio-gpu 的"显存"是
        // 普通内存，得由我们告诉设备哪里变了。改动都从这里过，所以标记
        // 放这一处就够，而且只标真正填过的那块。
        display::mark_dirty_rect(x0, y0, x1 - x0, y1 - y0);
    }

    fn colors(attr: u8) -> ((u8, u8, u8), (u8, u8, u8)) {
        (
            VGA[(attr & 0x0f) as usize],
            VGA[((attr >> 4) & 0x0f) as usize],
        )
    }

    pub fn clear(&mut self) {
        let (_, bg) = Self::colors(self.attr);
        let color = self.pack(bg.0, bg.1, bg.2);
        self.fill(0, 0, self.fb.width as i32, self.fb.height as i32, color);
        self.cx = 0;
        self.cy = 0;
        display::present();
    }

    // ---- 字形 ----

    /// 一个字符归哪个字体、是哪个字形。按字符的类型排优先级：汉字先问
    /// CJK 字体，emoji 先问 emoji 字体，其余先问拉丁字体。
    fn resolve(&self, c: char) -> Option<(usize, u16)> {
        let order: [usize; N_ROLES] = if is_emoji(c) {
            [ROLE_EMOJI, ROLE_CJK, ROLE_LATIN]
        } else if is_wide(c) {
            [ROLE_CJK, ROLE_LATIN, ROLE_EMOJI]
        } else {
            [ROLE_LATIN, ROLE_CJK, ROLE_EMOJI]
        };
        for role in order {
            let Some(face) = self.faces[role].face.as_ref() else {
                continue;
            };
            let gid = face.glyph(c as u32);
            if gid != 0 {
                return Some((role, gid));
            }
        }
        None
    }

    fn render_slot(&mut self, role: usize, gid: u16) -> Option<usize> {
        let slot = self.next;
        self.next = (self.next + 1) % SLOTS;

        let px = self.px;
        let Term {
            faces, scratch, ..
        } = self;
        let face = faces[role].face.as_ref()?;
        let bmp = raster::render(face, gid, px, scratch)?;

        self.slots[slot] = Slot {
            gid,
            role: role as u8,
            used: true,
            w: bmp.w,
            h: bmp.h,
            left: bmp.left,
            top: bmp.top,
        };
        if bmp.w > 0 && bmp.h > 0 {
            let dst = slot * SLOT_BYTES;
            let n = bmp.w as usize * bmp.h as usize;
            self.arena[dst..dst + n].copy_from_slice(&scratch.coverage()[..n]);
        }
        Some(slot)
    }

    fn slot_for(&mut self, role: usize, gid: u16) -> Option<usize> {
        for (i, s) in self.slots.iter().enumerate() {
            if s.used && s.gid == gid && s.role as usize == role {
                return Some(i);
            }
        }
        self.render_slot(role, gid)
    }

    fn draw_char(&mut self, col: i32, row: i32, c: char) {
        let span = if is_wide(c) || is_emoji(c) { 2 } else { 1 };
        let (fg, bg) = Self::colors(self.attr);
        let bg_color = self.pack(bg.0, bg.1, bg.2);
        let x = col * self.cell_w;
        let y = row * self.cell_h;
        let w = self.cell_w * span;

        // 先把格子刷成背景色：字形的覆盖度是叠在背景上的。
        self.fill(x, y, w, self.cell_h, bg_color);

        let Some((role, gid)) = self.resolve(c) else {
            return;
        };
        let Some(slot) = self.slot_for(role, gid) else {
            return;
        };
        let s = self.slots[slot];
        if s.w == 0 || s.h == 0 {
            return;
        }

        // 字形可能比格子高一点（emoji 尤其如此），画到格子外面就截掉，
        // 免得压到上一行或下一行。
        let clip_y0 = y;
        let clip_y1 = y + self.cell_h;
        let clip_x1 = x + w;

        let base = slot * SLOT_BYTES;
        let px_x = x + s.left as i32;
        let px_y = y + self.ascent + s.top as i32;
        for gy in 0..s.h as i32 {
            let py = px_y + gy;
            if py < clip_y0 || py >= clip_y1 {
                continue;
            }
            for gx in 0..s.w as i32 {
                let px = px_x + gx;
                if px < x || px >= clip_x1 {
                    continue;
                }
                let cov = self.arena[base + (gy * s.w as i32 + gx) as usize];
                if cov == 0 {
                    continue;
                }
                let c = cov as u32;
                let inv = 255 - c;
                let r = ((fg.0 as u32 * c + bg.0 as u32 * inv) / 255) as u8;
                let g = ((fg.1 as u32 * c + bg.1 as u32 * inv) / 255) as u8;
                let b = ((fg.2 as u32 * c + bg.2 as u32 * inv) / 255) as u8;
                self.put(px, py, self.pack(r, g, b));
            }
        }
    }

    fn newline(&mut self) {
        self.cx = 0;
        self.cy += 1;
        if self.cy >= self.rows {
            self.scroll();
        }
    }

    fn scroll(&mut self) {
        let fb = self.fb;
        let band = (self.cell_h as usize) * (fb.pitch as usize);
        let total = (self.rows as usize) * band;
        if band == 0 || total == 0 {
            return;
        }
        unsafe {
            let base = fb.address as *mut u8;
            core::ptr::copy(base.add(band), base, total - band);
        }
        // 整屏上移了一行：被搬过的那片都算脏，不止下面新填的那一条。
        display::mark_dirty_rect(0, 0, fb.width as i32, (self.rows - 1) * self.cell_h);
        let (_, bg) = Self::colors(self.attr);
        let color = self.pack(bg.0, bg.1, bg.2);
        let top = (self.rows - 1) * self.cell_h;
        self.fill(0, top, fb.width as i32, self.cell_h, color);
        self.cy = self.rows - 1;
    }

    pub fn puts(&mut self, s: &str) {
        for c in s.chars() {
            match c {
                '\n' => self.newline(),
                '\r' => self.cx = 0,
                '\u{8}' => {
                    if self.cx > 0 {
                        self.cx -= 1;
                    }
                    let (_, bg) = Self::colors(self.attr);
                    let color = self.pack(bg.0, bg.1, bg.2);
                    let x = self.cx * self.cell_w;
                    let y = self.cy * self.cell_h;
                    self.fill(x, y, self.cell_w, self.cell_h, color);
                }
                // 变体选择符和零宽连接符不占格子：emoji 常带着它们一起来，
                // 每个都画一遍会把后面的字顶开。
                '\u{fe0f}' | '\u{200d}' | '\u{fe0e}' => {}
                _ => {
                    let span = if is_wide(c) || is_emoji(c) { 2 } else { 1 };
                    if self.cx + span > self.cols {
                        self.newline();
                    }
                    let (col, row) = (self.cx, self.cy);
                    self.draw_char(col, row, c);
                    self.cx += span;
                }
            }
        }
        // 一行画完再提交一次：virtio-gpu 的像素在内存里，设备不知道我们
        // 什么时候写完，得由我们推一把。
        display::present();
    }

    pub fn set_cursor(&mut self, x: i32, y: i32) {
        self.cx = x.max(0).min(self.cols - 1);
        self.cy = y.max(0).min(self.rows - 1);
    }

    pub fn set_attr(&mut self, attr: u8) {
        self.attr = attr;
    }

    pub fn attr(&self) -> u8 {
        self.attr
    }

    /// 主题用的像素级字形：不铺格子背景，coverage 直接与帧缓冲上已有的
    /// 颜色（壁纸、半透明面板）混合，返回该字形的像素前进宽度。
    /// `baseline` 是基线 y，等价于字符网格里的 `row * cell_h + ascent`。
    fn glyph_px(&mut self, x: i32, baseline: i32, c: char, fg: (u8, u8, u8)) -> i32 {
        let px = self.px;
        let Some((role, gid)) = self.resolve(c) else {
            return self.cell_w;
        };
        let adv = match self.faces[role].face.as_ref() {
            Some(f) => raster::advance_px(f, gid, px),
            None => self.cell_w,
        };
        let Some(slot) = self.slot_for(role, gid) else {
            return adv.max(1);
        };
        let s = self.slots[slot];
        if s.w == 0 || s.h == 0 {
            return adv.max(1);
        }
        let base = slot * SLOT_BYTES;
        let px_x = x + s.left as i32;
        let px_y = baseline + s.top as i32;
        let (vw, vh) = (self.fb.width as i32, self.fb.height as i32);
        for gy in 0..s.h as i32 {
            let py = px_y + gy;
            if py < 0 || py >= vh {
                continue;
            }
            for gx in 0..s.w as i32 {
                let p = px_x + gx;
                if p < 0 || p >= vw {
                    continue;
                }
                let cov = self.arena[base + (gy * s.w as i32 + gx) as usize];
                if cov != 0 {
                    crate::gfx::blend_at(p, py, fg.0, fg.1, fg.2, cov);
                }
            }
        }
        adv.max(1)
    }
}

/// 东亚宽字符：占两格。范围按 Unicode 的 East Asian Width 粗分，
/// 覆盖中日韩、全角标点和假名就够引导器用了。
pub fn is_wide(c: char) -> bool {
    matches!(
        c as u32,
        0x1100..=0x115f
            | 0x2e80..=0xa4cf
            | 0xac00..=0xd7a3
            | 0xf900..=0xfaff
            | 0xfe30..=0xfe4f
            | 0xff00..=0xff60
            | 0xffe0..=0xffe6
            | 0x20000..=0x3fffd
    )
}

/// 表情符号：也占两格。范围只挑常见的几块，够覆盖 Noto Emoji 里
/// 引导界面用得上的那部分。
pub fn is_emoji(c: char) -> bool {
    matches!(
        c as u32,
        0x2190..=0x21ff      // 箭头
            | 0x2300..=0x23ff // 技术符号（⌚⏰）
            | 0x25a0..=0x27bf // 几何图形、杂项符号、装饰符号
            | 0x2900..=0x297f // 补充箭头
            | 0x2b00..=0x2bff // 杂项符号和箭头
            | 0x1f000..=0x1f0ff // 麻将、扑克
            | 0x1f100..=0x1f1ff // 带圈字母数字
            | 0x1f300..=0x1f5ff // 杂项符号和象形文字
            | 0x1f600..=0x1f64f // 表情
            | 0x1f680..=0x1f6ff // 交通和地图
            | 0x1f700..=0x1f77f // 炼金术符号
            | 0x1f780..=0x1f7ff // 几何图形扩展
            | 0x1f800..=0x1f8ff // 补充箭头-C
            | 0x1f900..=0x1f9ff // 补充符号和象形文字
            | 0x1fa00..=0x1faff // 符号扩展-A
    )
}

static TERM: SyncCell<Term> = SyncCell::new(Term::new());
/// 每个角色一个文件句柄：字体解析是按偏移随机读的，句柄得一直开着。
static READERS: SyncCell<[Option<fs::Reader>; N_ROLES]> = SyncCell::new([None, None, None]);

/// 装一个角色的字体。成功后重算网格。
///
/// 失败的语义是「这个角色保持原样」：文件打不开就什么都不动；文件能打开
/// 但解析失败，就把之前的字体装回去——换 reader 之后旧 `Face` 里缓存的表
/// 偏移全部对不上新文件，留着它只会画出乱码。
fn open_font(role: usize, path: &str, face: usize, px: i32) -> Option<()> {
    if role >= N_ROLES {
        return None;
    }
    let reader = fs::Reader::open(path)?;

    let mut prev = [0u8; 64];
    let prev_len;
    let prev_face;
    let prev_px;
    {
        let term = unsafe { TERM.as_mut() };
        let p = term.faces[role].path_str();
        prev_len = p.len().min(prev.len() - 1);
        prev[..prev_len].copy_from_slice(&p.as_bytes()[..prev_len]);
        prev_face = term.faces[role].index;
        prev_px = term.px;
        // 先摘掉，避免下面任何一条失败路径留下"旧 Face + 新文件"的组合。
        term.faces[role].face = None;
    }

    let readers = unsafe { READERS.as_mut() };
    readers[role] = Some(reader);
    let reader = readers[role].as_mut()?;
    let src: &'static dyn Source = reader;

    let ok = {
        let term = unsafe { TERM.as_mut() };
        match Face::open(src, face) {
            Some(f) => {
                let px = px.clamp(PX_MIN, PX_MAX);
                term.faces[role].face = Some(f);
                term.faces[role].index = face;
                term.faces[role].set_path(path);
                term.px = px;
                term.reset_cache();
                term.layout();
                true
            }
            None => false,
        }
    };
    if ok {
        return Some(());
    }

    if prev_len > 0 {
        let prev = core::str::from_utf8(&prev[..prev_len]).unwrap_or("");
        // 之前那个字体是能打开的，这次也应该能；真不行就保持空屏幕。
        open_font(role, prev, prev_face, prev_px);
    }
    None
}

/// 按默认候选表装一圈。返回拉丁字体的路径（装不上就是 None）。
pub fn init(px: i32) -> Option<&'static str> {
    let fb = gop::fb();
    if !fb.valid || fb.bpp != 32 {
        return None;
    }
    let px = px.clamp(PX_MIN, PX_MAX);
    unsafe {
        let term = TERM.as_mut();
        term.fb = fb;
        term.px = px;
    }

    let mut latin = None;
    for role in 0..N_ROLES {
        for path in DEFAULT_FONTS[role] {
            if open_font(role, path, DEFAULT_FACE[role], px).is_some() {
                if role == ROLE_LATIN {
                    latin = Some(*path);
                }
                break;
            }
        }
    }
    // 拉丁字体一个都没找到时，CJK 字体也能撑起整屏（只是西文难看）。
    let main = latin.or_else(|| {
        if unsafe { TERM.as_mut() }.faces[ROLE_CJK].face.is_some() {
            Some(DEFAULT_FONTS[ROLE_CJK][0])
        } else {
            None
        }
    })?;
    unsafe { TERM.as_mut() }.clear();
    Some(main)
}

/// 配置里指定了某个角色的字体时改用它。失败保持原样。
pub fn load(role: usize, path: &str, face: usize) -> bool {
    // 先把路径抄到栈上：open_font 会把它写进 Term 自己的缓冲区，
    // 而调用方手上的 &str 很可能就指着那块缓冲区（resize 就是这么用的）。
    let mut buf = [0u8; 64];
    let n = path.len().min(buf.len() - 1);
    buf[..n].copy_from_slice(&path.as_bytes()[..n]);
    let Some(path) = core::str::from_utf8(&buf[..n]).ok() else {
        return false;
    };
    let px = unsafe { TERM.as_mut() }.px;
    if open_font(role, path, face, px).is_none() {
        return false;
    }
    unsafe { TERM.as_mut() }.clear();
    true
}

/// 换字号，所有角色都跟着换。
pub fn resize(px: i32) -> bool {
    let px = px.clamp(PX_MIN, PX_MAX);
    let mut ok = false;
    for role in 0..N_ROLES {
        let mut buf = [0u8; 64];
        let (n, face) = {
            let t = unsafe { TERM.as_mut() };
            let p = t.faces[role].path_str();
            let n = p.len().min(buf.len() - 1);
            buf[..n].copy_from_slice(&p.as_bytes()[..n]);
            (n, t.faces[role].index)
        };
        if n == 0 {
            continue;
        }
        let path = core::str::from_utf8(&buf[..n]).unwrap_or("");
        if open_font(role, path, face, px).is_some() {
            ok = true;
        }
    }
    if ok {
        unsafe { TERM.as_mut() }.clear();
    }
    ok
}

/// (列, 行, 格宽, 格高, units/em, 字形数, 拉丁字体在集合里的序号, 集合里共几个)
pub fn info() -> (i32, i32, i32, i32, u16, u16, usize, usize) {
    let t = unsafe { TERM.as_mut() };
    let (upem, glyphs, faces) = match t.faces[ROLE_LATIN].face.as_ref() {
        Some(f) => (f.units_per_em, f.num_glyphs, f.num_faces),
        None => (0, 0, 0),
    };
    (
        t.cols,
        t.rows,
        t.cell_w,
        t.cell_h,
        upem,
        glyphs,
        t.faces[ROLE_LATIN].index,
        faces,
    )
}

/// 某个角色实际用的字体路径；没装上就是空串。
pub fn font_path_of(role: usize) -> &'static str {
    if role >= N_ROLES {
        return "";
    }
    unsafe { TERM.as_mut() }.faces[role].path_str()
}

pub fn font_path() -> &'static str {
    font_path_of(ROLE_LATIN)
}

/// 某个角色装上了几个字形（0 表示没装）。
pub fn glyphs_of(role: usize) -> u16 {
    if role >= N_ROLES {
        return 0;
    }
    match unsafe { TERM.as_mut() }.faces[role].face.as_ref() {
        Some(f) => f.num_glyphs,
        None => 0,
    }
}

pub fn clear() {
    unsafe { TERM.as_mut() }.clear();
}

pub fn puts(s: &str) {
    unsafe { TERM.as_mut() }.puts(s);
}

pub fn set_cursor(x: i32, y: i32) {
    unsafe { TERM.as_mut() }.set_cursor(x, y);
}

pub fn set_attr(attr: u8) {
    unsafe { TERM.as_mut() }.set_attr(attr);
}

pub fn columns() -> i32 {
    unsafe { TERM.as_mut() }.cols
}

pub fn rows() -> i32 {
    unsafe { TERM.as_mut() }.rows
}

// ---- 主题渲染用的像素文字接口 -------------------------------------------
//
// 字符终端按"格子"画字，主题要的是任意坐标、任意颜色、透明背景的文字。
// 字形缓存、字体角色选择都复用上面那套，只是落笔位置换成像素。

/// 在 `(x, baseline)` 画一行文字，返回它的像素宽度。
/// `fg` 是 0..255 的 RGB；不铺背景，抗锯齿边缘直接叠在现有画面上。
pub fn text_px(x: i32, baseline: i32, s: &str, fg: (u8, u8, u8)) -> i32 {
    let t = unsafe { TERM.as_mut() };
    let mut cx = x;
    for c in s.chars() {
        match c {
            '\n' | '\r' | '\u{fe0f}' | '\u{200d}' | '\u{fe0e}' => {}
            _ => cx += t.glyph_px(cx, baseline, c, fg),
        }
    }
    cx - x
}

/// 量一行文字的像素宽度，不画。用于居中/右对齐。
pub fn text_width(s: &str) -> i32 {
    let t = unsafe { TERM.as_mut() };
    let mut w = 0i32;
    for c in s.chars() {
        match t.resolve(c) {
            Some((role, gid)) => {
                let adv = match t.faces[role].face.as_ref() {
                    Some(f) => raster::advance_px(f, gid, t.px),
                    None => t.cell_w,
                };
                w += adv.max(1);
            }
            None => w += t.cell_w,
        }
    }
    w
}

/// (格宽, 格高, 升部, 当前字号像素)。主题的 item_height、行距按这些算。
pub fn metrics() -> (i32, i32, i32, i32) {
    let t = unsafe { TERM.as_mut() };
    (t.cell_w, t.cell_h, t.ascent, t.px)
}

pub fn font_px() -> i32 {
    unsafe { TERM.as_mut() }.px
}

/// 三个角色里至少有一个装上了字体。只装 CJK 时 `font_path()` 是空的，
/// 但照样能画字——主题是否可用要看这个，而不是看拉丁字体路径。
pub fn has_font() -> bool {
    unsafe { TERM.as_mut() }.faces.iter().any(|f| f.face.is_some())
}

/// 同上，但这一行用指定字号画（标题要比菜单项大）。字号与当前不同时
/// 单独光栅化、不进字形缓存，免得把 128 个缓存槽冲掉。
pub fn text_px_sized(x: i32, baseline: i32, s: &str, fg: (u8, u8, u8), px: i32) -> i32 {
    let px = px.clamp(10, 48);
    let t = unsafe { TERM.as_mut() };
    let mut cx = x;
    for c in s.chars() {
        match c {
            '\n' | '\r' | '\u{fe0f}' | '\u{200d}' | '\u{fe0e}' => {}
            _ => cx += glyph_px_sized(t, cx, baseline, c, fg, px),
        }
    }
    cx - x
}

fn glyph_px_sized(t: &mut Term, x: i32, baseline: i32, c: char, fg: (u8, u8, u8), px: i32) -> i32 {
    if px == t.px {
        return t.glyph_px(x, baseline, c, fg);
    }
    let Some((role, gid)) = t.resolve(c) else {
        return px;
    };
    let Term { faces, scratch, fb, .. } = &mut *t;
    let Some(face) = faces[role].face.as_ref() else {
        return px;
    };
    let adv = raster::advance_px(face, gid, px).max(1);
    let Some(bmp) = raster::render(face, gid, px, scratch) else {
        return adv;
    };
    let (w, h) = (bmp.w as i32, bmp.h as i32);
    let cov = scratch.coverage();
    let px_x = x + bmp.left as i32;
    let px_y = baseline + bmp.top as i32;
    let (vw, vh) = (fb.width as i32, fb.height as i32);
    for gy in 0..h {
        let py = px_y + gy;
        if py < 0 || py >= vh {
            continue;
        }
        for gx in 0..w {
            let p = px_x + gx;
            if p < 0 || p >= vw {
                continue;
            }
            let v = cov[(gy * w + gx) as usize];
            if v != 0 {
                crate::gfx::blend_at(p, py, fg.0, fg.1, fg.2, v);
            }
        }
    }
    adv
}

/// 指定字号下量一行文字的宽度。
pub fn text_width_sized(s: &str, px: i32) -> i32 {
    let px = px.clamp(10, 48);
    let t = unsafe { TERM.as_mut() };
    let mut w = 0i32;
    for c in s.chars() {
        match t.resolve(c) {
            Some((role, gid)) => {
                let adv = match t.faces[role].face.as_ref() {
                    Some(f) => raster::advance_px(f, gid, px),
                    None => px,
                };
                w += adv.max(1);
            }
            None => w += px,
        }
    }
    w
}
