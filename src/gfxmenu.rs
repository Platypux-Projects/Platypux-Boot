// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 PlatypuxOS contributors
//!
//! 主题化图形菜单。壁纸铺底，半透明圆角面板承载条目，标题/图标/选中
//! 高亮/倒计时标签/进度条都由 `theme.txt` 描述。没有主题、没有帧缓冲
//! 或没有字体时，`menu::menu_select` 会退回原来的字符菜单。
//!
//! 重绘策略沿用字符菜单的经验：选中项变化才画整帧；倒计时每秒只把
//! 状态区那一小条恢复成壁纸再重画，避免整屏重绘在慢设备上停在半帧。
//! 编辑命令行复用 `menu::edit_entry`（那段是纯文本界面），退出后整帧重画。

use crate::config::{protocol_name, Config, Entry, PB_PROTO_CHAINLOAD};
use crate::efi::{EFI_SCAN_DOWN, EFI_SCAN_UP};
use crate::theme::{self, Align, Scale, Theme, MAX_IMAGES, MAX_LABELS};
use crate::{gfx, image, menu, term};

#[derive(Clone, Copy)]
struct Rect {
    x: i32,
    y: i32,
    w: i32,
    h: i32,
}

impl Rect {
    const fn new(x: i32, y: i32, w: i32, h: i32) -> Self {
        Rect { x, y, w, h }
    }
    fn full() -> Self {
        let (w, h) = gfx::size();
        Rect::new(0, 0, w, h)
    }
    fn is_empty(&self) -> bool {
        self.w <= 0 || self.h <= 0
    }
    fn union(self, o: Rect) -> Rect {
        if self.is_empty() {
            return o;
        }
        let x = self.x.min(o.x);
        let y = self.y.min(o.y);
        let x1 = (self.x + self.w).max(o.x + o.w);
        let y1 = (self.y + self.h).max(o.y + o.h);
        Rect::new(x, y, x1 - x, y1 - y)
    }
    fn intersect(self, o: Rect) -> Rect {
        let x = self.x.max(o.x);
        let y = self.y.max(o.y);
        let x1 = (self.x + self.w).min(o.x + o.w);
        let y1 = (self.y + self.h).min(o.y + o.h);
        Rect::new(x, y, (x1 - x).max(0), (y1 - y).max(0))
    }
    fn overlaps(self, o: Rect) -> bool {
        !self.intersect(o).is_empty()
    }
}

/// 壁纸在全屏上的目标矩形。算一次，局部重画时反复用。
#[derive(Clone, Copy)]
struct Backdrop {
    dx: i32,
    dy: i32,
    dw: i32,
    dh: i32,
}

fn compute_backdrop(wall: Option<&image::Bitmap>, t: &Theme) -> Backdrop {
    let (vw, vh) = gfx::size();
    let Some(b) = wall else {
        return Backdrop {
            dx: 0,
            dy: 0,
            dw: vw,
            dh: vh,
        };
    };
    let (sw, sh) = (b.width as i64, b.height as i64);
    if sw <= 0 || sh <= 0 {
        return Backdrop {
            dx: 0,
            dy: 0,
            dw: vw,
            dh: vh,
        };
    }
    match t.desktop_scale {
        Scale::Stretch => Backdrop {
            dx: 0,
            dy: 0,
            dw: vw,
            dh: vh,
        },
        Scale::Center => Backdrop {
            dx: (vw - b.width as i32) / 2,
            dy: (vh - b.height as i32) / 2,
            dw: b.width as i32,
            dh: b.height as i32,
        },
        Scale::Cover => {
            if sw * (vh as i64) > sh * (vw as i64) {
                let dw = (sw * vh as i64 / sh) as i32;
                Backdrop {
                    dx: (vw - dw) / 2,
                    dy: 0,
                    dw,
                    dh: vh,
                }
            } else {
                let dh = (sh * vw as i64 / sw) as i32;
                Backdrop {
                    dx: 0,
                    dy: (vh - dh) / 2,
                    dw: vw,
                    dh,
                }
            }
        }
        Scale::Contain => {
            if sw * (vh as i64) > sh * (vw as i64) {
                let dh = (sh * vw as i64 / sw) as i32;
                Backdrop {
                    dx: 0,
                    dy: (vh - dh) / 2,
                    dw: vw,
                    dh,
                }
            } else {
                let dw = (sw * vh as i64 / sh) as i32;
                Backdrop {
                    dx: (vw - dw) / 2,
                    dy: 0,
                    dw,
                    dh: vh,
                }
            }
        }
    }
}

struct Layout {
    panel: Rect,
    item_x: i32,
    item_y: i32,
    item_w: i32,
    item_h: i32,
    step: i32,
    status: Rect,
    label_boxes: [Rect; MAX_LABELS],
    progress: Rect,
    hint_y: i32,
    title_x: i32,
    title_y: i32,
    title_w: i32,
    title_px: i32,
}

fn compute_layout(t: &Theme, count: usize) -> Layout {
    let (vw, vh) = gfx::size();
    let (_, cell_h, _, _) = term::metrics();

    let mw = t.menu.width.resolve(vw, 0).clamp(180, (vw - 8).max(180));
    let mh = t.menu.height.resolve(vh, 0).clamp(100, (vh - 8).max(100));
    let mx = t.menu.left.resolve(vw, mw).clamp(4, (vw - mw - 4).max(4));
    let my = t.menu.top.resolve(vh, mh).clamp(4, (vh - mh - 4).max(4));
    let pad = t.menu.item_padding.clamp(6, mw / 3);
    let mut item_h = t.menu.item_height.max(cell_h + 10);
    let mut step = item_h + t.menu.item_spacing;
    // 条目多到面板放不下时压缩行距，别让下面几条画到面板外面去。
    // 上限 16 条是 config 的硬限制，1080p 上挤一挤仍能全部显示。
    let avail = mh - 2 * pad;
    let tight_space = t.menu.item_spacing.min(4);
    if count > 0 && count as i32 * step - t.menu.item_spacing > avail {
        step = (avail / count as i32).max(cell_h + 6 + tight_space);
        item_h = (step - tight_space).max(cell_h + 6);
    }

    let title_px = if t.title_font_size > 0 {
        t.title_font_size
    } else {
        (term::font_px() * 2).clamp(20, 48)
    };
    let title_w = t.title_width.resolve(vw, 0).clamp(100, vw);
    let title_x = t.title_left.resolve(vw, title_w);
    let title_y = t.title_top.resolve(vh, 0) + title_px;

    let mut label_boxes = core::array::from_fn(|_| Rect::new(0, 0, 0, 0));
    let mut status: Option<Rect> = None;
    for i in 0..MAX_LABELS {
        let l = &t.labels[i];
        if !l.used {
            continue;
        }
        let lw = l.width.resolve(vw, 0).clamp(60, vw);
        let lx = l.left.resolve(vw, lw);
        let ly = l.top.resolve(vh, 0);
        let px = if l.font_size > 0 { l.font_size } else { term::font_px() };
        let lh = px + 14;
        let r = Rect::new(lx, ly, lw, lh);
        label_boxes[i] = r;
        status = Some(match status {
            Some(s) => s.union(r),
            None => r,
        });
    }

    let pw = t.progress.width.resolve(vw, 0).clamp(20, vw);
    let ph = t.progress.height.resolve(vh, 0).clamp(2, 24);
    let progress = Rect::new(t.progress.left.resolve(vw, pw), t.progress.top.resolve(vh, 0), pw, ph);
    if t.progress.used {
        status = Some(match status {
            Some(s) => s.union(progress),
            None => progress,
        });
    }

    let hint_y = (vh - 22).max(cell_h + 4);
    let hint_r = Rect::new(0, hint_y - cell_h - 4, vw, cell_h + 10);
    status = Some(match status {
        Some(s) => s.union(hint_r),
        None => hint_r,
    });

    let s = status.unwrap_or(Rect::new(0, vh - 90, vw, 90));
    let status = Rect::new(
        (s.x - 8).max(0),
        (s.y - 8).max(0),
        (s.w + 16).min(vw),
        (s.h + 16).min(vh),
    );

    Layout {
        panel: Rect::new(mx, my, mw, mh),
        item_x: mx + pad,
        item_y: my + pad,
        item_w: (mw - 2 * pad).max(40),
        item_h,
        step,
        status,
        label_boxes,
        progress,
        hint_y,
        title_x,
        title_y,
        title_w,
        title_px,
    }
}

fn paint_bg(bd: &Backdrop, wall: Option<&image::Bitmap>, t: &Theme, clip: Rect) {
    let c = gfx::pack(t.desktop_color.0, t.desktop_color.1, t.desktop_color.2);
    gfx::fill_rect(clip.x, clip.y, clip.w, clip.h, c);
    if let Some(b) = wall {
        gfx::blit_scaled_clipped(b, bd.dx, bd.dy, bd.dw, bd.dh, clip.x, clip.y, clip.w, clip.h);
    }
}

fn draw_images(t: &Theme, imgs: &[Option<image::Bitmap>; MAX_IMAGES], clip: Rect) {
    let (vw, vh) = gfx::size();
    for i in 0..MAX_IMAGES {
        let im = &t.images[i];
        if !im.used || im.file.is_empty() {
            continue;
        }
        let Some(b) = imgs[i].as_ref() else {
            continue;
        };
        let w = im.width.resolve(vw, 0);
        let h = im.height.resolve(vh, 0);
        let (dw, dh) = if w <= 0 || h <= 0 {
            (b.width as i32, b.height as i32)
        } else {
            (w, h)
        };
        let x = im.left.resolve(vw, dw);
        let y = im.top.resolve(vh, dh);
        if clip.overlaps(Rect::new(x, y, dw, dh)) {
            gfx::blit_scaled_clipped(b, x, y, dw, dh, clip.x, clip.y, clip.w, clip.h);
        }
    }
}

fn draw_title(t: &Theme, l: &Layout, clip: Rect) {
    let s = t.title_text.as_str();
    if s.is_empty() {
        return;
    }
    let tw = term::text_width_sized(s, l.title_px);
    let x = match t.title_align {
        Align::Left => l.title_x,
        Align::Right => l.title_x + l.title_w - tw,
        Align::Center => l.title_x + (l.title_w - tw) / 2,
    };
    let r = Rect::new(x, l.title_y - l.title_px, tw, l.title_px + 8);
    if !clip.overlaps(r) {
        return;
    }
    // 明亮壁纸上先落一层暗影，白字才不糊在背景里。
    term::text_px_sized(x + 2, l.title_y + 2, s, (4, 18, 28), l.title_px);
    term::text_px_sized(x, l.title_y, s, t.title_color, l.title_px);
}

fn draw_panel(t: &Theme, l: &Layout, clip: Rect) {
    if !clip.overlaps(l.panel) {
        return;
    }
    let p = l.panel;
    // 外圈一层淡描边，内缩 1px 再铺面板色，露出来的就是 1px 圆角边。
    gfx::round_rect(
        p.x, p.y, p.w, p.h, t.menu.radius,
        t.menu.border_color.0, t.menu.border_color.1, t.menu.border_color.2,
        t.menu.border_alpha,
    );
    gfx::round_rect(
        p.x + 1, p.y + 1, p.w - 2, p.h - 2, (t.menu.radius - 1).max(0),
        t.menu.menu_bg.0, t.menu.menu_bg.1, t.menu.menu_bg.2, t.menu.menu_alpha,
    );
    // 顶部一道高光，面板不至于像一块死板的黑矩形。
    let r = t.menu.radius;
    gfx::blend_rect(
        p.x + r, p.y + 1, p.w - 2 * r, 1,
        t.menu.border_color.0, t.menu.border_color.1, t.menu.border_color.2,
        (t.menu.border_alpha / 2).max(60),
    );
}

fn format_item(buf: &mut [u8; 192], index: usize, e: &Entry, t: &Theme) -> usize {
    let mut n = 0usize;
    let push = |buf: &mut [u8; 192], n: &mut usize, b: u8| {
        if *n + 1 < buf.len() {
            buf[*n] = b;
            *n += 1;
        }
    };
    if t.menu.show_numbers {
        if index < 9 {
            push(buf, &mut n, b'1' + index as u8);
        } else {
            push(buf, &mut n, b'1' + (index / 10) as u8);
            push(buf, &mut n, b'0' + (index % 10) as u8);
        }
        push(buf, &mut n, b'.');
        push(buf, &mut n, b' ');
    }
    let title = if e.title.is_empty() {
        "(unnamed)"
    } else {
        e.title.as_str()
    };
    for &b in title.as_bytes() {
        push(buf, &mut n, b);
    }
    if t.menu.show_protocol {
        let p = protocol_name(e.protocol);
        for &b in b"  [" {
            push(buf, &mut n, b);
        }
        for &b in p.as_bytes() {
            push(buf, &mut n, b);
        }
        push(buf, &mut n, b']');
    }
    n
}

fn draw_items(
    cfg: &Config, t: &Theme, sel: usize, l: &Layout,
    icons: &[Option<image::Bitmap>; 4], select_img: Option<&image::Bitmap>, clip: Rect,
) {
    let (_, cell_h, ascent, _) = term::metrics();
    for (i, entry) in cfg.entries.iter().take(cfg.entry_count).enumerate() {
        let y = l.item_y + i as i32 * l.step;
        let row = Rect::new(l.item_x, y, l.item_w, l.item_h);
        if !clip.overlaps(row) {
            continue;
        }

        if i == sel {
            let hl = Rect::new(l.item_x - 6, y, l.item_w + 12, l.item_h);
            if let Some(simg) = select_img {
                gfx::blit_scaled_clipped(
                    simg, hl.x, hl.y, hl.w, hl.h, clip.x, clip.y, clip.w, clip.h,
                );
            } else {
                gfx::round_rect(
                    hl.x, hl.y, hl.w, hl.h, t.menu.radius.min(l.item_h / 2),
                    t.menu.selected_bg.0, t.menu.selected_bg.1, t.menu.selected_bg.2,
                    t.menu.selected_alpha,
                );
                // 左侧一条亮色强调线。
                gfx::blend_rect(hl.x + 2, y + 4, 3, l.item_h - 8, 125, 212, 232, 230);
            }
        }

        let mut tx = l.item_x + (t.menu.item_padding / 2).min(16);
        let pi = (entry.protocol as usize).min(3);
        if let Some(icon) = icons[pi].as_ref() {
            let iw = t.menu.icon_width.min(l.item_h - 6).max(8);
            let ih = t.menu.icon_height.min(l.item_h - 6).max(8);
            gfx::blit_scaled_clipped(
                icon, tx, y + (l.item_h - ih) / 2, iw, ih,
                clip.x, clip.y, clip.w, clip.h,
            );
            tx += iw + t.menu.icon_space;
        }

        let mut buf = [0u8; 192];
        let n = format_item(&mut buf, i, entry, t);
        let text = core::str::from_utf8(&buf[..n]).unwrap_or("");
        let color = if i == sel {
            t.menu.selected_color
        } else {
            t.menu.item_color
        };
        let tw = term::text_width(text);
        let x = match t.menu.align {
            Align::Left => tx,
            Align::Right => l.item_x + l.item_w - tw,
            Align::Center => l.item_x + (l.item_w - tw) / 2,
        };
        let baseline = y + (l.item_h - cell_h) / 2 + ascent;
        term::text_px(x + 1, baseline + 1, text, (0, 0, 0));
        term::text_px(x, baseline, text, color);
    }
}

fn format_label<'a>(buf: &'a mut [u8; 192], text: &str, secs: i32, timeout: bool) -> &'a str {
    if timeout && secs <= 0 {
        let s = b"Autoboot paused. Press Enter to boot";
        buf[..s.len()].copy_from_slice(s);
        return core::str::from_utf8(&buf[..s.len()]).unwrap_or("");
    }
    let bytes = text.as_bytes();
    let mut i = 0usize;
    let mut n = 0usize;
    while i < bytes.len() && n + 1 < buf.len() {
        if timeout && i + 1 < bytes.len() && bytes[i] == b'%' && bytes[i + 1] == b'd' {
            let mut digits = [0u8; 12];
            let mut d = 0usize;
            let mut v = secs;
            if v == 0 {
                digits[0] = b'0';
                d = 1;
            } else {
                while v > 0 && d < digits.len() {
                    digits[d] = b'0' + (v % 10) as u8;
                    d += 1;
                    v /= 10;
                }
            }
            while d > 0 && n + 1 < buf.len() {
                d -= 1;
                buf[n] = digits[d];
                n += 1;
            }
            i += 2;
        } else {
            buf[n] = bytes[i];
            n += 1;
            i += 1;
        }
    }
    core::str::from_utf8(&buf[..n]).unwrap_or("")
}

fn draw_status(cfg: &Config, t: &Theme, remaining: i32, l: &Layout, clip: Rect) {
    for i in 0..MAX_LABELS {
        let lab = &t.labels[i];
        if !lab.used {
            continue;
        }
        let r = l.label_boxes[i];
        if !clip.overlaps(r) {
            continue;
        }
        let is_timeout = lab.id.as_str().eq_ignore_ascii_case("__timeout__");
        let mut buf = [0u8; 192];
        let text = format_label(&mut buf, lab.text.as_str(), remaining, is_timeout);
        if text.is_empty() {
            continue;
        }
        if lab.bg_alpha > 0 {
            gfx::round_rect(r.x, r.y, r.w, r.h, 8, lab.bg.0, lab.bg.1, lab.bg.2, lab.bg_alpha);
        }
        let px = if lab.font_size > 0 { lab.font_size } else { term::font_px() };
        let tw = term::text_width_sized(text, px);
        let x = match lab.align {
            Align::Left => r.x,
            Align::Right => r.x + r.w - tw,
            Align::Center => r.x + (r.w - tw) / 2,
        };
        let baseline = r.y + (r.h - px) / 2 + px * 3 / 4;
        term::text_px_sized(x + 1, baseline + 1, text, (2, 14, 22), px);
        term::text_px_sized(x, baseline, text, lab.color, px);
    }

    if t.progress.used && clip.overlaps(l.progress) {
        let p = l.progress;
        gfx::blend_rect(p.x, p.y, p.w, p.h, t.progress.bg.0, t.progress.bg.1, t.progress.bg.2, t.progress.alpha);
        let total = cfg.timeout.max(1);
        let frac = if remaining > 0 {
            ((total - remaining) as i64 * p.w as i64 / total as i64) as i32
        } else {
            p.w
        };
        gfx::blend_rect(
            p.x, p.y, frac.clamp(0, p.w), p.h,
            t.progress.fg.0, t.progress.fg.1, t.progress.fg.2, 255,
        );
    }

    let hint = if t.hint_text.is_empty() {
        "UP/DOWN select   ENTER boot   E edit cmdline   ESC reset"
    } else {
        t.hint_text.as_str()
    };
    let tw = term::text_width(hint);
    let (vw, _) = gfx::size();
    let x = ((vw - tw) / 2).max(0);
    term::text_px(x + 1, l.hint_y + 1, hint, (2, 14, 22));
    term::text_px(x, l.hint_y, hint, t.hint_color);
}

fn load_icons(t: &Theme) -> [Option<image::Bitmap>; 4] {
    const NAMES: [&str; 4] = ["native", "multiboot2", "linux", "chainload"];
    let mut out: [Option<image::Bitmap>; 4] = core::array::from_fn(|_| None);
    if t.menu.icon_dir.is_empty() || t.menu.icon_width <= 0 {
        return out;
    }
    for (k, name) in NAMES.iter().enumerate() {
        let mut rel = [0u8; 160];
        let mut n = 0usize;
        for &b in t.menu.icon_dir.as_str().as_bytes() {
            if n + 1 < rel.len() {
                rel[n] = b;
                n += 1;
            }
        }
        for &b in b"/" {
            rel[n] = b;
            n += 1;
        }
        for &b in name.as_bytes() {
            if n + 1 < rel.len() {
                rel[n] = b;
                n += 1;
            }
        }
        for &b in b".png" {
            if n + 1 < rel.len() {
                rel[n] = b;
                n += 1;
            }
        }
        if let Ok(r) = core::str::from_utf8(&rel[..n]) {
            let p = theme::asset(t.dir.as_str(), r);
            out[k] = image::load(p.as_str());
        }
    }
    out
}

pub fn menu_select(cfg: &mut Config, t: &Theme) -> usize {
    // 主题指定的字号在画第一帧之前生效；失败就保持 term::init 选的字号。
    let want = if t.font_size > 0 { t.font_size } else { t.menu.font_size };
    if want > 0 && want != term::font_px() {
        let _ = term::resize(want.clamp(10, 32));
    }

    let wall = if t.desktop_image.is_empty() {
        None
    } else {
        let p = theme::asset(t.dir.as_str(), t.desktop_image.as_str());
        image::load(p.as_str())
    };
    let bd = compute_backdrop(wall.as_ref(), t);

    let mut imgs: [Option<image::Bitmap>; MAX_IMAGES] = core::array::from_fn(|_| None);
    for i in 0..MAX_IMAGES {
        let im = &t.images[i];
        if im.used && !im.file.is_empty() {
            let p = theme::asset(t.dir.as_str(), im.file.as_str());
            imgs[i] = image::load(p.as_str());
        }
    }
    let icons = load_icons(t);
    let select_img = if t.menu.select_image.is_empty() {
        None
    } else {
        let p = theme::asset(t.dir.as_str(), t.menu.select_image.as_str());
        image::load(p.as_str())
    };
    let l = compute_layout(t, cfg.entry_count);

    let mut sel = cfg.default_index;
    let mut remaining = cfg.timeout;
    let mut redraw = true;

    if cfg.entry_count <= 1 && remaining == 0 {
        return sel;
    }

    loop {
        if redraw {
            let clip = Rect::full();
            paint_bg(&bd, wall.as_ref(), t, clip);
            draw_images(t, &imgs, clip);
            draw_title(t, &l, clip);
            draw_panel(t, &l, clip);
            draw_items(cfg, t, sel, &l, &icons, select_img.as_ref(), clip);
            draw_status(cfg, t, remaining, &l, clip);
            gfx::present();
            redraw = false;
        }

        for _ in 0..100 {
            while let Some(key) = menu::poll_key() {
                remaining = 0;
                if key.scan_code == EFI_SCAN_UP {
                    sel = (sel + cfg.entry_count - 1) % cfg.entry_count;
                } else if key.scan_code == EFI_SCAN_DOWN {
                    sel = (sel + 1) % cfg.entry_count;
                } else if key.unicode_char == 0x0d || key.unicode_char == 0x0a {
                    return sel;
                } else if key.unicode_char == b'e' as u16 || key.unicode_char == b'E' as u16 {
                    if cfg.entries[sel].protocol != PB_PROTO_CHAINLOAD {
                        menu::edit_entry(&mut cfg.entries[sel]);
                    }
                } else if key.unicode_char == 0x1b {
                    sel = cfg.default_index;
                }
                redraw = true;
            }
            if redraw {
                break;
            }
            menu::stall_10ms();
        }
        if redraw {
            continue;
        }

        if remaining > 0 {
            remaining -= 1;
            if remaining == 0 {
                return sel;
            }
            let clip = l.status;
            paint_bg(&bd, wall.as_ref(), t, clip);
            draw_images(t, &imgs, clip);
            // 状态区万一和菜单面板重叠，把被擦掉的那部分补回来。
            if clip.overlaps(l.panel) {
                draw_panel(t, &l, clip);
                draw_items(cfg, t, sel, &l, &icons, select_img.as_ref(), clip);
            }
            draw_status(cfg, t, remaining, &l, clip);
            gfx::present();
        }
    }
}
