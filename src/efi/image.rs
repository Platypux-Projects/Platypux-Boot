// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 PlatypuxOS contributors
//!
//! 把别的 `.EFI` 装进来执行：`LoadImage` + `StartImage`。
//!
//! 固件认的是设备路径，不是文件名。所以先把本卷（引导器所在的 ESP）的
//! DevicePath 取出来，切掉结尾的 End 节点，接一个 Media/FilePath 节点，
//! 再补回 End 节点。
//!
//! 两条加载路线：
//!   * 只给路径——最理想，固件自己开文件，`DeviceHandle`/`FilePath` 都由它填好；
//!   * 自己把文件读进内存再给 `LoadImage`——OVMF 上第一条路会回 `EFI_NOT_FOUND`
//!     （同样的路径 BDS 用着没事），只好退到这条。设备路径照样传进去，
//!     被加载的镜像才拿得到正确的 `DeviceHandle`（Windows 靠它找自己的 ESP）。

use super::*;
use crate::{boot_services, image_handle, memory};

pub const DEVICE_PATH_GUID: Guid = Guid::new(
    0x09576e91,
    0x6d3f,
    0x11d2,
    [0x8e, 0x39, 0x00, 0xa0, 0xc9, 0x69, 0x72, 0x3b],
);

const NODE_TYPE_END: u8 = 0x7f;
const NODE_SUBTYPE_END: u8 = 0xff;
const NODE_TYPE_MEDIA: u8 = 0x04;
const NODE_SUBTYPE_FILEPATH: u8 = 0x04;
/// End 节点的长度字段是 **4**，小端写成 `04 00`。
///
/// 写成 `04 04` 的话长度就成了 0x0404 = 1028，固件认为整条路径非法
/// （`IsDevicePathValid` 不过），`GetFileBufferByFilePath` 返回 NULL，
/// `LoadImage` 一律回 `EFI_NOT_FOUND`，而且不带任何解释。
const END_NODE: [u8; 4] = [NODE_TYPE_END, NODE_SUBTYPE_END, 0x04, 0x00];

// 我们是一个应用在加载镜像，不是 Boot Manager 在处理启动项。
const BOOT_POLICY: Boolean = 0;

/// 设备路径里 End 节点之前有多少字节。路径格式坏了就返回 None，
/// 不要拿一个算出来的长度去 copy——那是在按固件给的数据越界读。
fn base_len(dp: *const u8) -> Option<usize> {
    let mut off = 0usize;
    loop {
        if off > 4096 {
            return None;
        }
        let t = unsafe { *dp.add(off) };
        let s = unsafe { *dp.add(off + 1) };
        let len = unsafe { (*dp.add(off + 2) as usize) | ((*dp.add(off + 3) as usize) << 8) };
        if t == NODE_TYPE_END && s == NODE_SUBTYPE_END {
            return Some(off);
        }
        if len < 4 {
            return None;
        }
        off += len;
    }
}

fn to_wide(path: &str, out: &mut [u16]) -> Option<usize> {
    if path.is_empty() {
        return None;
    }
    let mut n = 0usize;
    if !path.starts_with('/') && !path.starts_with('\\') {
        *out.get_mut(n)? = b'\\' as u16;
        n += 1;
    }
    for b in path.bytes() {
        *out.get_mut(n)? = if b == b'/' { b'\\' as u16 } else { b as u16 };
        n += 1;
    }
    *out.get_mut(n)? = 0;
    Some(n)
}

/// 拼"本卷 + 文件路径"的设备路径。调用方负责 free_pool。
fn build_path(path: &str) -> Result<*mut u8, EfiStatus> {
    let Some(bs) = boot_services() else {
        return Err(EFI_NOT_FOUND);
    };
    let dev = super::fs::device_handle();
    if dev.is_null() {
        return Err(EFI_NOT_FOUND);
    }

    let mut guid = DEVICE_PATH_GUID;
    let mut dp: *mut c_void = core::ptr::null_mut();
    let st = unsafe { (bs.handle_protocol)(dev, &mut guid, &mut dp) };
    if failed(st) {
        return Err(st);
    }
    if dp.is_null() {
        return Err(EFI_NOT_FOUND);
    }

    let base = base_len(dp as *const u8).ok_or(EFI_DEVICE_ERROR)?;
    let mut wide = [0u16; 256];
    let n = to_wide(path, &mut wide).ok_or(EFI_INVALID_PARAMETER)?;

    let node_len = 4 + (n + 1) * 2;
    let total = base + node_len + END_NODE.len();
    let buf = memory::alloc_pool(total).ok_or(EFI_OUT_OF_RESOURCES)?;

    unsafe {
        core::ptr::copy_nonoverlapping(dp as *const u8, buf, base);
        let p = buf.add(base);
        *p = NODE_TYPE_MEDIA;
        *p.add(1) = NODE_SUBTYPE_FILEPATH;
        *p.add(2) = (node_len & 0xff) as u8;
        *p.add(3) = ((node_len >> 8) & 0xff) as u8;
        for (i, c) in wide.iter().take(n + 1).enumerate() {
            *p.add(4 + i * 2) = (c & 0xff) as u8;
            *p.add(5 + i * 2) = (c >> 8) as u8;
        }
        core::ptr::copy_nonoverlapping(END_NODE.as_ptr(), p.add(node_len), END_NODE.len());
    }
    Ok(buf)
}

/// 让固件自己去打开并加载 `path`。
fn load_by_path(path: &str) -> Result<EfiHandle, EfiStatus> {
    let Some(bs) = boot_services() else {
        return Err(EFI_NOT_FOUND);
    };
    let dp = build_path(path)?;
    let mut handle: EfiHandle = core::ptr::null_mut();
    let st = unsafe {
        (bs.load_image)(
            BOOT_POLICY,
            image_handle(),
            dp as *mut c_void,
            core::ptr::null_mut(),
            0,
            &mut handle,
        )
    };
    memory::free_pool(dp);
    if failed(st) {
        return Err(st);
    }
    if handle.is_null() {
        return Err(EFI_LOAD_ERROR);
    }
    Ok(handle)
}

/// 自己把文件读进内存，连设备路径一起交给固件。
fn load_from_memory(path: &str) -> Result<EfiHandle, EfiStatus> {
    let Some(bs) = boot_services() else {
        return Err(EFI_NOT_FOUND);
    };

    let size = super::fs::size(path).ok_or(EFI_NOT_FOUND)? as usize;
    if size == 0 {
        return Err(EFI_LOAD_ERROR);
    }
    let image = memory::alloc_pool(size).ok_or(EFI_OUT_OF_RESOURCES)?;
    if super::fs::load(path, image, size) != Some(size as u64) {
        memory::free_pool(image);
        return Err(EFI_LOAD_ERROR);
    }

    let dp = match build_path(path) {
        Ok(v) => v,
        Err(st) => {
            memory::free_pool(image);
            return Err(st);
        }
    };

    let mut handle: EfiHandle = core::ptr::null_mut();
    let st = unsafe {
        (bs.load_image)(
            BOOT_POLICY,
            image_handle(),
            dp as *mut c_void,
            image as *mut c_void,
            size,
            &mut handle,
        )
    };
    memory::free_pool(dp);
    memory::free_pool(image);

    if failed(st) {
        return Err(st);
    }
    if handle.is_null() {
        return Err(EFI_LOAD_ERROR);
    }
    Ok(handle)
}

pub fn load(path: &str) -> Result<EfiHandle, EfiStatus> {
    match load_by_path(path) {
        Ok(h) => Ok(h),
        Err(by_path) => {
            crate::kprint!(
                "LoadImage({}) by path failed: {:#x}, reading it into memory instead\n",
                path,
                by_path
            );
            load_from_memory(path)
        }
    }
}

/// 起一个已经 LoadImage 进来的镜像。返回的是它自己的退出状态：
/// EFI_SUCCESS 表示它正常退出并回到了我们这里。
pub fn start(handle: EfiHandle) -> EfiStatus {
    let Some(bs) = boot_services() else {
        return EFI_NOT_FOUND;
    };
    let mut size = 0usize;
    let mut data: *mut Char16 = core::ptr::null_mut();
    unsafe { (bs.start_image)(handle, &mut size, &mut data) }
}
