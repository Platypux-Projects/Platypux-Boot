// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 PlatypuxOS contributors
//!
//! 把 ESP 上的图片变成一张 RGBA8888 位图，供 `gfx` 往帧缓冲里贴。
//!
//! 引导器没有堆，所以位图内存在 UEFI 池里，`Bitmap` 自己负责释放。
//! 三种格式按魔数分派：JPEG（壁纸）、PNG（图标/装饰）、BMP（未压缩兜底）。
//! 解码器都是纯 `core` 实现，不依赖任何 crate，也不碰浮点（RISC-V
//! `imac` 没有硬件浮点，IDCT 用定点整数做）。
//!
//! 已知限制：JPEG 只支持 baseline（SOF0）。渐进式 JPEG（很多相机/图库
//! 默认导出的格式）要先转成 baseline，`tools/mktheme.sh` 会做这一步。

pub mod bmp;
pub mod jpeg;
pub mod png;

use crate::efi::{fs, memory};

/// 解码后的位图：左上角原点，行优先，每像素 4 字节 R,G,B,A。
pub struct Bitmap {
    pub width: u32,
    pub height: u32,
    ptr: *mut u8,
    len: usize,
}

impl Bitmap {
    pub fn new(width: u32, height: u32) -> Option<Bitmap> {
        let w = width as usize;
        let h = height as usize;
        // 8K 已经远超引导器会遇到的任何屏幕；挡住畸形头把内存吃光。
        if w == 0 || h == 0 || w > 8192 || h > 8192 {
            return None;
        }
        let len = w.checked_mul(h)?.checked_mul(4)?;
        let ptr = memory::alloc_pool(len)?;
        unsafe { core::ptr::write_bytes(ptr, 0, len) };
        Some(Bitmap {
            width,
            height,
            ptr,
            len,
        })
    }

    pub fn pixels(&self) -> &[u8] {
        if self.ptr.is_null() {
            &[]
        } else {
            unsafe { core::slice::from_raw_parts(self.ptr, self.len) }
        }
    }

    pub fn pixels_mut(&mut self) -> &mut [u8] {
        if self.ptr.is_null() {
            &mut []
        } else {
            unsafe { core::slice::from_raw_parts_mut(self.ptr, self.len) }
        }
    }

    #[inline]
    pub fn set(&mut self, x: u32, y: u32, r: u8, g: u8, b: u8, a: u8) {
        if x >= self.width || y >= self.height {
            return;
        }
        let o = ((y as usize * self.width as usize) + x as usize) * 4;
        let p = self.pixels_mut();
        p[o] = r;
        p[o + 1] = g;
        p[o + 2] = b;
        p[o + 3] = a;
    }
}

impl Drop for Bitmap {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            memory::free_pool(self.ptr);
            self.ptr = core::ptr::null_mut();
        }
    }
}

/// 按文件内容判断格式并解码。
pub fn decode(data: &[u8]) -> Option<Bitmap> {
    if data.len() < 8 {
        return None;
    }
    if data[0] == 0xff && data[1] == 0xd8 {
        jpeg::decode(data)
    } else if &data[0..8] == b"\x89PNG\r\n\x1a\n" {
        png::decode(data)
    } else if &data[0..2] == b"BM" {
        bmp::decode(data)
    } else {
        None
    }
}

/// 从 ESP 读一整个文件再解码。压缩数据用完即释放，只留位图。
pub fn load(path: &str) -> Option<Bitmap> {
    let blob = fs::load_alloc(path)?;
    decode(blob.as_slice())
}

#[inline]
pub fn clamp8(v: i32) -> u8 {
    v.clamp(0, 255) as u8
}
