// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 PlatypuxOS contributors
//!
//! 帧缓冲上的 2D 绘制原语。主题渲染不走字符网格，而是直接按像素画：
//! 半透明面板、圆角、位图缩放、渐变、抗锯齿文字（文字在 `term` 里）。
//!
//! 全部按 `gop::fb()` 的通道掩码打包颜色，所以 RGB/BGR/自定义掩码的
//! 帧缓冲都能正确出图。每次改动都按实际画过的矩形标脏（`mark_dirty_rect`），
//! virtio-gpu 的 `present()` 就只提交那几块，局部重画不用整屏传一遍。

use crate::efi::{display, gop};
use crate::image::Bitmap;

#[inline]
fn fb() -> gop::Fb {
    gop::fb()
}

pub fn available() -> bool {
    let f = fb();
    f.valid && f.bpp == 32 && f.address != 0 && f.pitch >= 4
}

pub fn size() -> (i32, i32) {
    let f = fb();
    (f.width as i32, f.height as i32)
}

#[inline]
fn to_bits(v: u8, size: u8) -> u32 {
    if size == 0 {
        0
    } else if size >= 8 {
        (v as u32) << (size - 8)
    } else {
        (v as u32) >> (8 - size)
    }
}

#[inline]
fn from_bits(v: u32, size: u8) -> u8 {
    if size == 0 {
        return 0;
    }
    let mask = if size >= 32 { u32::MAX } else { (1u32 << size) - 1 };
    let x = v & mask;
    if size >= 8 {
        (x >> (size - 8)) as u8
    } else {
        ((x * 255) / mask) as u8
    }
}

#[inline]
fn pack_fb(f: &gop::Fb, r: u8, g: u8, b: u8) -> u32 {
    (to_bits(r, f.red_size) << f.red_shift)
        | (to_bits(g, f.green_size) << f.green_shift)
        | (to_bits(b, f.blue_size) << f.blue_shift)
}

pub fn pack(r: u8, g: u8, b: u8) -> u32 {
    pack_fb(&fb(), r, g, b)
}

pub fn unpack(c: u32) -> (u8, u8, u8) {
    let f = fb();
    (
        from_bits(c >> f.red_shift, f.red_size),
        from_bits(c >> f.green_shift, f.green_size),
        from_bits(c >> f.blue_shift, f.blue_size),
    )
}

#[inline]
fn stride(f: &gop::Fb) -> i32 {
    (f.pitch / 4) as i32
}

#[inline]
fn in_bounds(f: &gop::Fb, x: i32, y: i32) -> bool {
    x >= 0 && y >= 0 && x < f.width as i32 && y < f.height as i32
}

#[inline]
fn put(f: &gop::Fb, x: i32, y: i32, c: u32) {
    if !in_bounds(f, x, y) {
        return;
    }
    let off = (y * stride(f) + x) as usize;
    unsafe { (f.address as *mut u32).add(off).write_volatile(c) }
}

#[inline]
fn get(f: &gop::Fb, x: i32, y: i32) -> Option<u32> {
    if !in_bounds(f, x, y) {
        return None;
    }
    let off = (y * stride(f) + x) as usize;
    Some(unsafe { (f.address as *const u32).add(off).read_volatile() })
}

pub fn write_pixel(x: i32, y: i32, c: u32) {
    put(&fb(), x, y, c);
    display::mark_dirty_rect(x, y, 1, 1);
}

/// 实心矩形。
pub fn fill_rect(x: i32, y: i32, w: i32, h: i32, c: u32) {
    let f = fb();
    let (x0, y0) = (x.max(0), y.max(0));
    let (x1, y1) = ((x + w).min(f.width as i32), (y + h).min(f.height as i32));
    if x1 <= x0 || y1 <= y0 {
        return;
    }
    let s = stride(&f);
    let base = f.address as *mut u32;
    let n = (x1 - x0) as usize;
    for row in y0..y1 {
        let p = unsafe { base.add((row * s + x0) as usize) };
        for i in 0..n {
            unsafe { p.add(i).write_volatile(c) };
        }
    }
    display::mark_dirty_rect(x0, y0, x1 - x0, y1 - y0);
}

/// 单个像素的 alpha 混合（0..255）。读回帧缓冲上已有的颜色再叠。
#[inline]
pub fn blend_at(x: i32, y: i32, r: u8, g: u8, b: u8, a: u8) {
    if a == 0 || x < 0 || y < 0 {
        return;
    }
    let f = fb();
    let Some(old) = get(&f, x, y) else {
        return;
    };
    let (br, bg, bb) = (
        from_bits(old >> f.red_shift, f.red_size),
        from_bits(old >> f.green_shift, f.green_size),
        from_bits(old >> f.blue_shift, f.blue_size),
    );
    if a == 255 {
        put(&f, x, y, pack_fb(&f, r, g, b));
        return;
    }
    let a = a as u32;
    let inv = 255 - a;
    let nr = ((r as u32 * a + br as u32 * inv) / 255) as u8;
    let ng = ((g as u32 * a + bg as u32 * inv) / 255) as u8;
    let nb = ((b as u32 * a + bb as u32 * inv) / 255) as u8;
    put(&f, x, y, pack_fb(&f, nr, ng, nb));
    display::mark_dirty_rect(x, y, 1, 1);
}

/// 半透明矩形。`a` 是 0..255。
#[allow(clippy::too_many_arguments)] // 矩形 + RGBA 是绘制图元的自然参数
pub fn blend_rect(x: i32, y: i32, w: i32, h: i32, r: u8, g: u8, b: u8, a: u8) {
    if a == 0 {
        return;
    }
    let f = fb();
    let (x0, y0) = (x.max(0), y.max(0));
    let (x1, y1) = ((x + w).min(f.width as i32), (y + h).min(f.height as i32));
    if x1 <= x0 || y1 <= y0 {
        return;
    }
    let alpha = a as u32;
    let inv = 255 - alpha;
    let base = f.address as *mut u32;
    let s = stride(&f);
    for py in y0..y1 {
        for px in x0..x1 {
            let old = unsafe { base.add((py * s + px) as usize).read_volatile() };
            let br = from_bits(old >> f.red_shift, f.red_size) as u32;
            let bg = from_bits(old >> f.green_shift, f.green_size) as u32;
            let bb = from_bits(old >> f.blue_shift, f.blue_size) as u32;
            let nr = ((r as u32 * alpha + br * inv) / 255) as u8;
            let ng = ((g as u32 * alpha + bg * inv) / 255) as u8;
            let nb = ((b as u32 * alpha + bb * inv) / 255) as u8;
            unsafe { base.add((py * s + px) as usize).write_volatile(pack_fb(&f, nr, ng, nb)) };
        }
    }
    display::mark_dirty_rect(x0, y0, x1 - x0, y1 - y0);
}

/// 圆角半透明面板。四个角按半径裁掉，边仍是直角矩形。
#[allow(clippy::too_many_arguments)] // 矩形 + 半径 + RGBA
pub fn round_rect(
    x: i32, y: i32, w: i32, h: i32, radius: i32, r: u8, g: u8, b: u8, a: u8,
) {
    if a == 0 || w <= 0 || h <= 0 {
        return;
    }
    let rad = radius.clamp(0, w.min(h) / 2);
    let f = fb();
    let (x0, y0) = (x.max(0), y.max(0));
    let (x1, y1) = ((x + w).min(f.width as i32), (y + h).min(f.height as i32));
    let base = f.address as *mut u32;
    let s = stride(&f);
    let alpha = a as u32;
    let inv = 255 - alpha;
    let r2 = (rad as i64) * (rad as i64);
    for py in y0..y1 {
        let dy = if py - y < rad {
            rad - (py - y)
        } else if py - y >= h - rad {
            (py - y) - (h - rad - 1)
        } else {
            0
        };
        for px in x0..x1 {
            let dx = if px - x < rad {
                rad - (px - x)
            } else if px - x >= w - rad {
                (px - x) - (w - rad - 1)
            } else {
                0
            };
            if dx > 0 && dy > 0 && ((dx as i64) * dx as i64 + (dy as i64) * dy as i64) > r2 {
                continue;
            }
            let old = unsafe { base.add((py * s + px) as usize).read_volatile() };
            let br = from_bits(old >> f.red_shift, f.red_size) as u32;
            let bg = from_bits(old >> f.green_shift, f.green_size) as u32;
            let bb = from_bits(old >> f.blue_shift, f.blue_size) as u32;
            let nr = ((r as u32 * alpha + br * inv) / 255) as u8;
            let ng = ((g as u32 * alpha + bg * inv) / 255) as u8;
            let nb = ((b as u32 * alpha + bb * inv) / 255) as u8;
            unsafe { base.add((py * s + px) as usize).write_volatile(pack_fb(&f, nr, ng, nb)) };
        }
    }
    display::mark_dirty_rect(x0, y0, x1 - x0, y1 - y0);
}

/// 1 像素描边（矩形框）。
pub fn outline(x: i32, y: i32, w: i32, h: i32, c: u32, thick: i32) {
    let t = thick.max(1);
    fill_rect(x, y, w, t, c);
    fill_rect(x, y + h - t, w, t, c);
    fill_rect(x, y, t, h, c);
    fill_rect(x + w - t, y, t, h, c);
}

/// 竖向渐变（上 -> 下），逐行混合到已有画面上。
pub fn gradient_v(x: i32, y: i32, w: i32, h: i32, top: (u8, u8, u8), bottom: (u8, u8, u8), a: u8) {
    if h <= 0 || a == 0 {
        return;
    }
    for i in 0..h {
        let t = (i * 255 / (h - 1).max(1)) as u32;
        let inv = 255 - t;
        let r = ((top.0 as u32 * inv + bottom.0 as u32 * t) / 255) as u8;
        let g = ((top.1 as u32 * inv + bottom.1 as u32 * t) / 255) as u8;
        let b = ((top.2 as u32 * inv + bottom.2 as u32 * t) / 255) as u8;
        blend_rect(x, y + i, w, 1, r, g, b, a);
    }
}

/// 最近邻缩放贴图，带 alpha 混合，自动裁剪到屏幕。
pub fn blit_scaled(bmp: &Bitmap, dx: i32, dy: i32, dw: i32, dh: i32) {
    let (vw, vh) = size();
    blit_scaled_clipped(bmp, dx, dy, dw, dh, 0, 0, vw, vh);
}

/// 同上，但只画 `(cx,cy,cw,ch)` 这块目标区域。倒计时每秒只改状态行，
/// 用它把那一小条恢复成壁纸即可，不必整帧重画。
#[allow(clippy::too_many_arguments)] // 目标矩形 + 裁剪矩形
pub fn blit_scaled_clipped(
    bmp: &Bitmap, dx: i32, dy: i32, dw: i32, dh: i32,
    cx: i32, cy: i32, cw: i32, ch: i32,
) {
    let (sw, sh) = (bmp.width as i32, bmp.height as i32);
    if sw <= 0 || sh <= 0 || dw <= 0 || dh <= 0 {
        return;
    }
    let f = fb();
    let (vw, vh) = (f.width as i32, f.height as i32);
    let (x0, y0) = (dx.max(0).max(cx), dy.max(0).max(cy));
    let (x1, y1) = (
        (dx + dw).min(vw).min(cx + cw),
        (dy + dh).min(vh).min(cy + ch),
    );
    if x1 <= x0 || y1 <= y0 {
        return;
    }
    let px = bmp.pixels();
    let s = stride(&f);
    let base = f.address as *mut u32;
    let alpha_f = 255u32;
    for py in y0..y1 {
        let sy = (((py - dy) as i64 * sh as i64) / dh as i64) as usize;
        for pxx in x0..x1 {
            let sx = (((pxx - dx) as i64 * sw as i64) / dw as i64) as usize;
            let o = (sy * sw as usize + sx) * 4;
            if o + 3 >= px.len() {
                continue;
            }
            let a = px[o + 3] as u32;
            if a == 0 {
                continue;
            }
            let p = unsafe { base.add((py * s + pxx) as usize) };
            if a >= alpha_f {
                unsafe { p.write_volatile(pack_fb(&f, px[o], px[o + 1], px[o + 2])) };
            } else {
                let old = unsafe { p.read_volatile() };
                let br = from_bits(old >> f.red_shift, f.red_size) as u32;
                let bg = from_bits(old >> f.green_shift, f.green_size) as u32;
                let bb = from_bits(old >> f.blue_shift, f.blue_size) as u32;
                let inv = 255 - a;
                let nr = ((px[o] as u32 * a + br * inv) / 255) as u8;
                let ng = ((px[o + 1] as u32 * a + bg * inv) / 255) as u8;
                let nb = ((px[o + 2] as u32 * a + bb * inv) / 255) as u8;
                unsafe { p.write_volatile(pack_fb(&f, nr, ng, nb)) };
            }
        }
    }
    display::mark_dirty_rect(x0, y0, x1 - x0, y1 - y0);
}

/// 等比铺满整屏（cover），多出来的部分居中裁掉。
pub fn blit_cover(bmp: &Bitmap) {
    let (vw, vh) = size();
    let (sw, sh) = (bmp.width as i64, bmp.height as i64);
    if sw <= 0 || sh <= 0 {
        return;
    }
    if sw * (vh as i64) > sh * (vw as i64) {
        let dw = (sw * vh as i64 / sh) as i32;
        blit_scaled(bmp, (vw - dw) / 2, 0, dw, vh);
    } else {
        let dh = (sh * vw as i64 / sw) as i32;
        blit_scaled(bmp, 0, (vh - dh) / 2, vw, dh);
    }
}

/// 等比完整显示（contain），四周露出底色。
pub fn blit_contain(bmp: &Bitmap) {
    let (vw, vh) = size();
    let (sw, sh) = (bmp.width as i64, bmp.height as i64);
    if sw <= 0 || sh <= 0 {
        return;
    }
    if sw * (vh as i64) > sh * (vw as i64) {
        let dh = (sh * vw as i64 / sw) as i32;
        blit_scaled(bmp, 0, (vh - dh) / 2, vw, dh);
    } else {
        let dw = (sw * vh as i64 / sh) as i32;
        blit_scaled(bmp, (vw - dw) / 2, 0, dw, vh);
    }
}

/// 原尺寸居中。
pub fn blit_center(bmp: &Bitmap) {
    let (vw, vh) = size();
    blit_scaled(
        bmp,
        (vw - bmp.width as i32) / 2,
        (vh - bmp.height as i32) / 2,
        bmp.width as i32,
        bmp.height as i32,
    );
}

pub fn present() {
    display::present();
}

pub fn mark_dirty() {
    display::mark_dirty();
}
