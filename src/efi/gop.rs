// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 PlatypuxOS contributors
use super::*;
use crate::sync::SyncCell;
use crate::{boot_services, kprint};

#[derive(Clone, Copy)]
pub struct Fb {
    pub valid: bool,
    pub address: u64,
    pub width: u32,
    pub height: u32,
    pub pitch: u32,
    pub bpp: u16,
    pub model: u8,
    pub red_size: u8,
    pub red_shift: u8,
    pub green_size: u8,
    pub green_shift: u8,
    pub blue_size: u8,
    pub blue_shift: u8,
    pub size: u64,
    /// 帧缓冲是普通内存（virtio-gpu 的背板）而不是 MMIO 显存。
    /// 这种不能设 WC：RAM 本来就是 WB，改成 UC/WC 只会更慢。
    pub host_memory: bool,
}

impl Default for Fb {
    fn default() -> Self {
        Self::new()
    }
}

impl Fb {
    pub const fn new() -> Self {
        Self {
            valid: false,
            address: 0,
            width: 0,
            height: 0,
            pitch: 0,
            bpp: 0,
            model: 0,
            red_size: 0,
            red_shift: 0,
            green_size: 0,
            green_shift: 0,
            blue_size: 0,
            blue_shift: 0,
            size: 0,
            host_memory: false,
        }
    }
}

static FB: SyncCell<Fb> = SyncCell::new(Fb::new());

pub fn fb() -> Fb {
    FB.load()
}

/// 把别处（virtio-gpu）准备好的帧缓冲登记成"当前显示"。
pub fn adopt(fb: Fb) {
    FB.store(fb);
}

fn mask_shift(mut mask: u32) -> u8 {
    if mask == 0 {
        return 0;
    }
    let mut s = 0;
    while mask & 1 == 0 {
        mask >>= 1;
        s += 1;
    }
    s
}

fn mask_size(mut mask: u32) -> u8 {
    let mut n = 0;
    while mask != 0 {
        n += (mask & 1) as u8;
        mask >>= 1;
    }
    n
}

pub fn init() -> bool {
    FB.store(Fb::new());

    let Some(bs) = boot_services() else {
        return false;
    };
    let mut guid = GRAPHICS_OUTPUT_GUID;
    let mut gop: *mut EfiGraphicsOutputProtocol = core::ptr::null_mut();
    let status = unsafe {
        (bs.locate_protocol)(
            &mut guid,
            core::ptr::null_mut(),
            &mut gop as *mut _ as *mut *mut core::ffi::c_void,
        )
    };
    if failed(status) || gop.is_null() {
        return false;
    }

    let (mode, info) = unsafe {
        let mode = (*gop).mode;
        if mode.is_null() || (*mode).info.is_null() {
            return false;
        }
        (mode, (*mode).info)
    };

    let mut out = Fb::new();
    let pixel_format = unsafe { (*info).pixel_format };
    if pixel_format == PIXEL_BLT_ONLY {
        return false;
    }

    unsafe {
        out.valid = true;
        out.address = (*mode).frame_buffer_base;
        out.size = (*mode).frame_buffer_size as u64;
        out.width = (*info).horizontal_resolution;
        out.height = (*info).vertical_resolution;
        out.pitch = (*info).pixels_per_scan_line * 4;
        out.bpp = 32;
    }

    match pixel_format {
        PIXEL_RED_GREEN_BLUE_RESERVED_8BIT => {
            out.model = 0;
            out.red_size = 8;
            out.red_shift = 0;
            out.green_size = 8;
            out.green_shift = 8;
            out.blue_size = 8;
            out.blue_shift = 16;
        }
        PIXEL_BLUE_GREEN_RED_RESERVED_8BIT => {
            out.model = 1;
            out.blue_size = 8;
            out.blue_shift = 0;
            out.green_size = 8;
            out.green_shift = 8;
            out.red_size = 8;
            out.red_shift = 16;
        }
        PIXEL_BIT_MASK => {
            out.model = 2;
            let mask = unsafe { (*info).pixel_information };
            out.red_size = mask_size(mask.red_mask);
            out.red_shift = mask_shift(mask.red_mask);
            out.green_size = mask_size(mask.green_mask);
            out.green_shift = mask_shift(mask.green_mask);
            out.blue_size = mask_size(mask.blue_mask);
            out.blue_shift = mask_shift(mask.blue_mask);
        }
        _ => {
            kprint!("GOP pixel format {} unsupported\n", pixel_format);
            return false;
        }
    }

    FB.store(out);
    true
}
