// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 PlatypuxOS contributors
//!
//! 主题文件解析：GRUB2 gfxmenu `theme.txt` 的实用子集。
//!
//! 语法沿用 grub2-themes：全局用 `key: "value"`，组件用
//! `+ boot_menu { ... }` / `+ label { ... }` / `+ image { ... }` 块，
//! 块内用 `key = "value"`。坐标支持 `30%`、`100%-50`、`50%+10`、
//! `center` 和纯像素值；颜色支持 `#RRGGBB` / `#RGB`。
//!
//! 不实现 GRUB 的布局树（hbox/vbox/canvas）和九宫格拉伸贴图：引导器
//! 的菜单是固定布局，用坐标表达式已经能表达 grub2-themes 那套版式。
//! 额外加了几个 `menu_bg` / `menu_alpha` / `menu_radius` 之类的键，
//! 用来画半透明面板——原版 GRUB 靠 PNG 贴图做这件事。

use crate::config::CString;
use crate::efi::fs;
use crate::kprint;
use crate::sync::SyncCell;
use core::mem::MaybeUninit;

pub const MAX_LABELS: usize = 4;
pub const MAX_IMAGES: usize = 4;

/// 壁纸铺屏方式。
///
/// 前两档一定把整张图完整显示出来，后两档可能裁掉边缘：
///   * `Stretch` —— 非等比拉伸到整屏，画面会变形但不裁剪；
///   * `Contain` —— 等比缩放，整张图放进屏幕，多出来的边用 desktop-color 补；
///   * `Cover`   —— 等比放大到铺满整屏，多出来的部分裁掉；
///   * `Center`  —— 原尺寸居中，屏幕放不下就裁掉四周。
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Scale {
    Stretch,
    Cover,
    Contain,
    Center,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Align {
    Left,
    Center,
    Right,
}

/// 坐标 = pct * 总长 / 100 + off；`center` 时再减去对象自身尺寸的一半。
#[derive(Clone, Copy)]
pub struct Coord {
    pub pct: i32,
    pub off: i32,
    pub center: bool,
}

impl Coord {
    pub const fn px(v: i32) -> Self {
        Coord {
            pct: 0,
            off: v,
            center: false,
        }
    }

    pub fn resolve(self, total: i32, size: i32) -> i32 {
        let v = self.pct.saturating_mul(total) / 100 + self.off;
        if self.center {
            v - size / 2
        } else {
            v
        }
    }
}

#[derive(Clone, Copy)]
pub struct MenuStyle {
    pub left: Coord,
    pub top: Coord,
    pub width: Coord,
    pub height: Coord,
    pub item_height: i32,
    pub item_spacing: i32,
    pub item_padding: i32,
    pub item_color: (u8, u8, u8),
    pub selected_color: (u8, u8, u8),
    pub selected_bg: (u8, u8, u8),
    pub selected_alpha: u8,
    pub menu_bg: (u8, u8, u8),
    pub menu_alpha: u8,
    pub border_color: (u8, u8, u8),
    pub border_alpha: u8,
    pub radius: i32,
    pub align: Align,
    pub show_numbers: bool,
    pub show_protocol: bool,
    pub font_size: i32,
    pub icon_width: i32,
    pub icon_height: i32,
    pub icon_space: i32,
    pub icon_dir: CString<128>,
    pub select_image: CString<128>,
}

impl MenuStyle {
    const fn new() -> Self {
        MenuStyle {
            left: Coord {
                pct: 8,
                off: 0,
                center: false,
            },
            top: Coord {
                pct: 28,
                off: 0,
                center: false,
            },
            width: Coord {
                pct: 44,
                off: 0,
                center: false,
            },
            height: Coord {
                pct: 46,
                off: 0,
                center: false,
            },
            item_height: 44,
            item_spacing: 8,
            item_padding: 20,
            item_color: (220, 235, 242),
            selected_color: (255, 255, 255),
            selected_bg: (18, 72, 96),
            selected_alpha: 210,
            menu_bg: (8, 26, 38),
            menu_alpha: 165,
            border_color: (125, 212, 232),
            border_alpha: 160,
            radius: 14,
            align: Align::Left,
            show_numbers: true,
            show_protocol: true,
            font_size: 0,
            icon_width: 32,
            icon_height: 32,
            icon_space: 14,
            icon_dir: CString::new(),
            select_image: CString::new(),
        }
    }
}

#[derive(Clone, Copy)]
pub struct Label {
    pub used: bool,
    pub left: Coord,
    pub top: Coord,
    pub width: Coord,
    pub align: Align,
    pub id: CString<32>,
    pub text: CString<128>,
    pub color: (u8, u8, u8),
    pub font_size: i32,
    pub bg: (u8, u8, u8),
    pub bg_alpha: u8,
}

impl Label {
    const fn new() -> Self {
        Label {
            used: false,
            left: Coord::px(0),
            top: Coord::px(0),
            width: Coord {
                pct: 100,
                off: 0,
                center: false,
            },
            align: Align::Center,
            id: CString::new(),
            text: CString::new(),
            color: (220, 235, 242),
            font_size: 0,
            bg: (0, 0, 0),
            bg_alpha: 0,
        }
    }
}

#[derive(Clone, Copy)]
pub struct ImageComp {
    pub used: bool,
    pub left: Coord,
    pub top: Coord,
    pub width: Coord,
    pub height: Coord,
    pub file: CString<128>,
}

impl ImageComp {
    const fn new() -> Self {
        ImageComp {
            used: false,
            left: Coord::px(0),
            top: Coord::px(0),
            width: Coord::px(0),
            height: Coord::px(0),
            file: CString::new(),
        }
    }
}

#[derive(Clone, Copy)]
pub struct Progress {
    pub used: bool,
    pub left: Coord,
    pub top: Coord,
    pub width: Coord,
    pub height: Coord,
    pub fg: (u8, u8, u8),
    pub bg: (u8, u8, u8),
    pub alpha: u8,
}

impl Progress {
    const fn new() -> Self {
        Progress {
            used: false,
            left: Coord {
                pct: 32,
                off: 0,
                center: false,
            },
            top: Coord {
                pct: 88,
                off: 0,
                center: false,
            },
            width: Coord {
                pct: 36,
                off: 0,
                center: false,
            },
            height: Coord::px(4),
            fg: (125, 212, 232),
            bg: (255, 255, 255),
            alpha: 90,
        }
    }
}

pub struct Theme {
    pub dir: CString<192>,
    pub desktop_image: CString<128>,
    pub desktop_color: (u8, u8, u8),
    pub desktop_scale: Scale,
    pub title_text: CString<128>,
    pub title_color: (u8, u8, u8),
    pub title_left: Coord,
    pub title_top: Coord,
    pub title_width: Coord,
    pub title_align: Align,
    pub title_font_size: i32,
    pub font_size: i32,
    pub hint_color: (u8, u8, u8),
    pub hint_text: CString<128>,
    pub menu: MenuStyle,
    pub labels: [Label; MAX_LABELS],
    pub images: [ImageComp; MAX_IMAGES],
    pub progress: Progress,
}

impl Theme {
    pub const fn new() -> Self {
        Theme {
            dir: CString::new(),
            desktop_image: CString::new(),
            desktop_color: (10, 28, 40),
            // 默认拉伸铺满整屏：不留边也不裁图，代价是画面会轻微变形。
            desktop_scale: Scale::Stretch,
            title_text: CString::new(),
            title_color: (255, 255, 255),
            title_left: Coord {
                pct: 50,
                off: 0,
                center: true,
            },
            title_top: Coord {
                pct: 12,
                off: 0,
                center: false,
            },
            title_width: Coord {
                pct: 80,
                off: 0,
                center: false,
            },
            title_align: Align::Center,
            title_font_size: 0,
            font_size: 0,
            hint_color: (200, 225, 235),
            hint_text: CString::new(),
            menu: MenuStyle::new(),
            labels: [Label::new(); MAX_LABELS],
            images: [ImageComp::new(); MAX_IMAGES],
            progress: Progress::new(),
        }
    }
}

impl Default for Theme {
    fn default() -> Self {
        Self::new()
    }
}

static THEME: SyncCell<MaybeUninit<Theme>> = SyncCell::new(MaybeUninit::uninit());

/// 拼出主题里的相对资源路径。返回值是定长字符串，可直接交给 `fs`。
pub fn asset(dir: &str, file: &str) -> CString<256> {
    let mut buf = [0u8; 256];
    let mut n = 0usize;
    let push = |buf: &mut [u8; 256], n: &mut usize, s: &[u8]| {
        for &b in s {
            if *n + 1 < buf.len() {
                buf[*n] = b;
                *n += 1;
            }
        }
    };
    if file.starts_with('/') {
        push(&mut buf, &mut n, file.as_bytes());
    } else {
        push(&mut buf, &mut n, dir.as_bytes());
        if n + 1 < buf.len() {
            buf[n] = b'/';
            n += 1;
        }
        push(&mut buf, &mut n, file.as_bytes());
    }
    CString::parse(core::str::from_utf8(&buf[..n]).unwrap_or(""))
}

fn unquote(s: &str) -> &str {
    let b = s.as_bytes();
    if b.len() >= 2 && b[0] == b'"' && b[b.len() - 1] == b'"' {
        &s[1..s.len() - 1]
    } else {
        s
    }
}

fn parse_int(s: &str) -> i32 {
    let mut v: i64 = 0;
    let mut neg = false;
    let b = s.as_bytes();
    let mut i = 0;
    if b.first() == Some(&b'-') {
        neg = true;
        i = 1;
    }
    let mut any = false;
    while i < b.len() && b[i].is_ascii_digit() {
        v = v * 10 + (b[i] - b'0') as i64;
        if v > i32::MAX as i64 {
            return i32::MAX;
        }
        any = true;
        i += 1;
    }
    if !any {
        return 0;
    }
    let v = if neg { -v } else { v };
    v as i32
}

/// `30%` / `100%-50` / `50%+10` / `center` / `42`。
fn parse_coord(s: &str) -> Coord {
    let s = s.trim();
    if s.eq_ignore_ascii_case("center") {
        return Coord {
            pct: 50,
            off: 0,
            center: true,
        };
    }
    let bytes = s.as_bytes();
    let pct_end = bytes.iter().position(|&b| b == b'%');
    let (pct, rest) = match pct_end {
        Some(i) => (parse_int(&s[..i]), &s[i + 1..]),
        None => (0, s),
    };
    let off = if rest.is_empty() {
        0
    } else if let Some(stripped) = rest.strip_prefix('+') {
        parse_int(stripped)
    } else {
        parse_int(rest)
    };
    Coord {
        pct,
        off,
        center: false,
    }
}

fn hexval(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// `#RRGGBB` 或 `#RGB`。解析失败返回 None，调用方保留默认色。
fn parse_color(s: &str) -> Option<(u8, u8, u8)> {
    let s = s.trim();
    let h = s.strip_prefix('#')?;
    let b = h.as_bytes();
    if b.len() == 6 {
        let mut v = [0u8; 3];
        for i in 0..3 {
            v[i] = (hexval(b[i * 2])? << 4) | hexval(b[i * 2 + 1])?;
        }
        Some((v[0], v[1], v[2]))
    } else if b.len() == 3 {
        let mut v = [0u8; 3];
        for i in 0..3 {
            let c = hexval(b[i])?;
            v[i] = c * 17;
        }
        Some((v[0], v[1], v[2]))
    } else {
        None
    }
}

fn parse_align(s: &str) -> Align {
    let s = s.trim();
    if s.eq_ignore_ascii_case("left") || s.eq_ignore_ascii_case("start") {
        Align::Left
    } else if s.eq_ignore_ascii_case("right") || s.eq_ignore_ascii_case("end") {
        Align::Right
    } else {
        Align::Center
    }
}

/// `desktop-image-scale` 的取值。
///
/// `stretch` 非等比铺满、`contain` 等比缩放（两者都保证整张图可见），
/// `cover` 铺满并裁剪、`center` 原尺寸居中。写错或留空按 `stretch` 处理，
/// 与默认主题一致：铺满整屏，宁可轻微变形也不留边。
fn parse_scale(s: &str) -> Scale {
    let s = s.trim();
    let any = |list: &[&str]| list.iter().any(|v| s.eq_ignore_ascii_case(v));
    if any(&["stretch", "fill", "拉伸"]) {
        Scale::Stretch
    } else if any(&["contain", "fit", "scale", "缩放", "完整"]) {
        Scale::Contain
    } else if any(&["cover", "crop", "铺满", "裁剪"]) {
        Scale::Cover
    } else if any(&["center", "none", "tile", "原图"]) {
        Scale::Center
    } else {
        Scale::Stretch
    }
}

fn parse_bool(s: &str) -> bool {
    let s = s.trim();
    !["off", "no", "0", "false", "none"]
        .iter()
        .any(|v| s.eq_ignore_ascii_case(v))
}

/// 键名转小写写到栈上：no_std 没有 String，`to_ascii_lowercase` 用不了。
fn lower<'a>(key: &str, out: &'a mut [u8; 64]) -> &'a str {
    let n = key.len().min(out.len());
    for (o, &b) in out.iter_mut().zip(key.as_bytes()).take(n) {
        *o = b.to_ascii_lowercase();
    }
    core::str::from_utf8(&out[..n]).unwrap_or("")
}

/// GRUB 的字体描述是 `"DejaVu Sans Regular 16"`，只取末尾的字号。
fn font_size(s: &str) -> i32 {
    let mut last = 0;
    for part in s.split_whitespace() {
        if part.bytes().all(|b| b.is_ascii_digit()) {
            last = parse_int(part);
        }
    }
    last
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Block {
    Global,
    BootMenu,
    Label(usize),
    Image(usize),
    Progress,
    Unknown,
}

fn set_global(t: &mut Theme, key: &str, value: &str) {
    match key {
        "desktop-image" | "background" => t.desktop_image.set(value),
        "desktop-color" | "background-color" => {
            if let Some(c) = parse_color(value) {
                t.desktop_color = c;
            }
        }
        "desktop-image-scale" | "background-scale" => t.desktop_scale = parse_scale(value),
        "title-text" => t.title_text.set(value),
        "title-color" => {
            if let Some(c) = parse_color(value) {
                t.title_color = c;
            }
        }
        "title-left" => t.title_left = parse_coord(value),
        "title-top" => t.title_top = parse_coord(value),
        "title-width" => t.title_width = parse_coord(value),
        "title-align" => t.title_align = parse_align(value),
        "title-font" => t.title_font_size = font_size(value),
        "font-size" | "item-font-size" => t.font_size = parse_int(value),
        "hint-color" | "help-color" | "status-color" => {
            if let Some(c) = parse_color(value) {
                t.hint_color = c;
            }
        }
        "hint-text" | "help-text" => t.hint_text.set(value),
        _ => {}
    }
}

fn set_menu(m: &mut MenuStyle, key: &str, value: &str) {
    match key {
        "left" => m.left = parse_coord(value),
        "top" => m.top = parse_coord(value),
        "width" => m.width = parse_coord(value),
        "height" => m.height = parse_coord(value),
        "item_font" | "item-font" => m.font_size = font_size(value),
        "item_color" => {
            if let Some(c) = parse_color(value) {
                m.item_color = c;
            }
        }
        "selected_item_color" => {
            if let Some(c) = parse_color(value) {
                m.selected_color = c;
            }
        }
        "selected_item_bg" => {
            if let Some(c) = parse_color(value) {
                m.selected_bg = c;
            }
        }
        "selected_item_alpha" => m.selected_alpha = parse_int(value).clamp(0, 255) as u8,
        "selected_item_pixmap_style" | "select-image" => {
            // 原版的 "select_*.png" 是九宫格，这里只认单个文件名。
            if !value.contains('*') {
                m.select_image.set(value);
            }
        }
        "menu_bg" | "menu-color" => {
            if let Some(c) = parse_color(value) {
                m.menu_bg = c;
            }
        }
        "menu_alpha" => m.menu_alpha = parse_int(value).clamp(0, 255) as u8,
        "menu_radius" | "menu-corner-radius" => m.radius = parse_int(value).max(0),
        "menu_border_color" => {
            if let Some(c) = parse_color(value) {
                m.border_color = c;
            }
        }
        "menu_border_alpha" => m.border_alpha = parse_int(value).clamp(0, 255) as u8,
        "item_height" => m.item_height = parse_int(value).max(8),
        "item_spacing" => m.item_spacing = parse_int(value).max(0),
        "item_padding" => m.item_padding = parse_int(value).max(0),
        "item_align" => m.align = parse_align(value),
        "show_numbers" => m.show_numbers = parse_bool(value),
        "show_protocol" => m.show_protocol = parse_bool(value),
        "icon_width" => m.icon_width = parse_int(value).max(0),
        "icon_height" => m.icon_height = parse_int(value).max(0),
        "item_icon_space" => m.icon_space = parse_int(value).max(0),
        "icon_dir" => m.icon_dir.set(value),
        _ => {}
    }
}

fn set_label(l: &mut Label, key: &str, value: &str) {
    l.used = true;
    match key {
        "left" => l.left = parse_coord(value),
        "top" => l.top = parse_coord(value),
        "width" => l.width = parse_coord(value),
        "align" => l.align = parse_align(value),
        "id" => l.id.set(value),
        "text" => l.text.set(value),
        "color" => {
            if let Some(c) = parse_color(value) {
                l.color = c;
            }
        }
        "font" => l.font_size = font_size(value),
        "bg_color" => {
            if let Some(c) = parse_color(value) {
                l.bg = c;
            }
        }
        "bg_alpha" => l.bg_alpha = parse_int(value).clamp(0, 255) as u8,
        _ => {}
    }
}

fn set_image(im: &mut ImageComp, key: &str, value: &str) {
    im.used = true;
    match key {
        "left" => im.left = parse_coord(value),
        "top" => im.top = parse_coord(value),
        "width" => im.width = parse_coord(value),
        "height" => im.height = parse_coord(value),
        "file" => im.file.set(value),
        _ => {}
    }
}

fn set_progress(p: &mut Progress, key: &str, value: &str) {
    p.used = true;
    match key {
        "left" => p.left = parse_coord(value),
        "top" => p.top = parse_coord(value),
        "width" => p.width = parse_coord(value),
        "height" => p.height = parse_coord(value),
        "fg_color" | "color" => {
            if let Some(c) = parse_color(value) {
                p.fg = c;
            }
        }
        "bg_color" => {
            if let Some(c) = parse_color(value) {
                p.bg = c;
            }
        }
        "alpha" => p.alpha = parse_int(value).clamp(0, 255) as u8,
        _ => {}
    }
}

fn parse(t: &mut Theme, bytes: &[u8]) {
    let mut block = Block::Global;
    let mut label_n = 0usize;
    let mut image_n = 0usize;

    for raw in bytes.split(|&b| b == b'\n') {
        let Ok(line) = core::str::from_utf8(raw) else {
            continue;
        };
        let line = line.trim_matches([' ', '\t', '\r']);
        // '#' 只在行首是注释：颜色值 "#RRGGBB" 里也有 #，不能行内截断。
        if line.is_empty() || line.starts_with('#') {
            continue;
        }

        if let Some(rest) = line.strip_prefix('+') {
            let name = rest.trim().trim_end_matches('{').trim();
            block = match name {
                "boot_menu" | "menu" => Block::BootMenu,
                "label" => {
                    let i = label_n.min(MAX_LABELS - 1);
                    label_n += 1;
                    Block::Label(i)
                }
                "image" => {
                    let i = image_n.min(MAX_IMAGES - 1);
                    image_n += 1;
                    Block::Image(i)
                }
                "progress_bar" | "progress" => Block::Progress,
                _ => Block::Unknown,
            };
            continue;
        }
        if line.starts_with('}') {
            block = Block::Global;
            continue;
        }

        // 全局用冒号，块内用等号；两种都接受，宽松一点更好改配置。
        let Some((key, value)) = line.split_once(':').or_else(|| line.split_once('=')) else {
            continue;
        };
        let mut kbuf = [0u8; 64];
        let key = lower(key.trim(), &mut kbuf);
        let value = unquote(value.trim_matches([' ', '\t', '\r']));
        if value.is_empty() {
            continue;
        }
        match block {
            Block::Global => set_global(t, key, value),
            Block::BootMenu => set_menu(&mut t.menu, key, value),
            Block::Label(i) => set_label(&mut t.labels[i], key, value),
            Block::Image(i) => set_image(&mut t.images[i], key, value),
            Block::Progress => set_progress(&mut t.progress, key, value),
            Block::Unknown => {}
        }
    }
}

/// 支持的主题文件位置。找不到就退回字符菜单，不让一个装饰性文件
/// 挡住开机。
const CANDIDATES: [&str; 3] = [
    "/boot/themes/default/theme.txt",
    "/themes/default/theme.txt",
    "/EFI/Platypux/themes/default/theme.txt",
];

fn dirname(path: &str) -> &str {
    match path.rfind('/') {
        Some(0) => "/",
        Some(i) => &path[..i],
        None => "",
    }
}

/// 装载主题。`request` 来自 boot.cfg 的 `theme`：
/// 空 / `default` / `auto` 按候选表找；`off`/`none` 关闭；以 `/` 开头
/// 当完整路径；其它值当主题名，拼到 `/boot/themes/<name>/theme.txt`。
pub fn load(request: &str) -> Option<&'static mut Theme> {
    let req = request.trim();
    if ["off", "none", "0", "false", "no"]
        .iter()
        .any(|v| req.eq_ignore_ascii_case(v))
    {
        return None;
    }

    let mut chosen: CString<256> = CString::new();
    let mut found = false;
    if req.is_empty() || req.eq_ignore_ascii_case("default") || req.eq_ignore_ascii_case("auto") {
        for c in CANDIDATES {
            if fs::size(c).is_some() {
                chosen = CString::parse(c);
                found = true;
                break;
            }
        }
    } else if req.starts_with('/') {
        chosen = CString::parse(req);
        found = fs::size(req).is_some();
    } else {
        let mut buf = [0u8; 256];
        let mut n = 0usize;
        for &b in b"/boot/themes/" {
            buf[n] = b;
            n += 1;
        }
        for &b in req.as_bytes() {
            if n + 1 < buf.len() {
                buf[n] = b;
                n += 1;
            }
        }
        for &b in b"/theme.txt" {
            if n + 1 < buf.len() {
                buf[n] = b;
                n += 1;
            }
        }
        let path = core::str::from_utf8(&buf[..n]).unwrap_or("");
        chosen = CString::parse(path);
        found = fs::size(path).is_some();
    }
    if !found {
        return None;
    }

    let path = chosen.as_str();
    let blob = fs::load_alloc(path)?;
    let t: &mut Theme = unsafe { &mut *THEME.as_mut().as_mut_ptr() };
    *t = Theme::new();
    t.dir.set(dirname(path));
    parse(t, blob.as_slice());
    kprint!("Theme: {}\n", path);
    Some(t)
}
