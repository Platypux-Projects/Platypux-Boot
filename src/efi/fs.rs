// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 PlatypuxOS contributors
use super::*;
use crate::sync::SyncCell;
use crate::{boot_services, image_handle, memory};

static ROOT: SyncCell<*mut EfiFileProtocol> = SyncCell::new(core::ptr::null_mut());
static DEVICE: SyncCell<EfiHandle> = SyncCell::new(core::ptr::null_mut());

const WPATH_MAX: usize = 512;

#[inline]
fn root() -> *mut EfiFileProtocol {
    ROOT.load()
}

/// 引导器自己所在的那个设备（ESP）。链式加载要用它的设备路径。
#[inline]
pub fn device_handle() -> EfiHandle {
    DEVICE.load()
}

fn path_to_wide(path: &str, out: &mut [u16; WPATH_MAX]) -> bool {
    if path.is_empty() {
        return false;
    }
    let mut n = 0usize;

    if !path.starts_with('/') && !path.starts_with('\\') {
        out[n] = b'\\' as u16;
        n += 1;
    }
    for b in path.bytes() {
        if n + 1 >= WPATH_MAX {
            return false;
        }
        out[n] = if b == b'/' { b'\\' as u16 } else { b as u16 };
        n += 1;
    }
    out[n] = 0;
    true
}

pub fn init() -> bool {
    let Some(bs) = boot_services() else {
        return false;
    };

    let mut guid = LOADED_IMAGE_GUID;
    let mut li: *mut EfiLoadedImageProtocol = core::ptr::null_mut();
    let status = unsafe {
        (bs.handle_protocol)(
            image_handle(),
            &mut guid,
            &mut li as *mut _ as *mut *mut core::ffi::c_void,
        )
    };
    if failed(status) || li.is_null() {
        return false;
    }

    let device = unsafe { (*li).device_handle };
    let mut guid = SIMPLE_FILE_SYSTEM_GUID;
    let mut sfs: *mut EfiSimpleFileSystemProtocol = core::ptr::null_mut();
    let status = unsafe {
        (bs.handle_protocol)(
            device,
            &mut guid,
            &mut sfs as *mut _ as *mut *mut core::ffi::c_void,
        )
    };
    if failed(status) || sfs.is_null() {
        return false;
    }

    let mut volume: *mut EfiFileProtocol = core::ptr::null_mut();
    let status = unsafe { ((*sfs).open_volume)(sfs, &mut volume) };
    if failed(status) || volume.is_null() {
        return false;
    }
    ROOT.store(volume);
    DEVICE.store(device);
    true
}

fn open(path: &str) -> Option<*mut EfiFileProtocol> {
    let r = root();
    if r.is_null() {
        return None;
    }
    let mut wide = [0u16; WPATH_MAX];
    if !path_to_wide(path, &mut wide) {
        return None;
    }
    let mut file: *mut EfiFileProtocol = core::ptr::null_mut();
    let status = unsafe { ((*r).open)(r, &mut file, wide.as_ptr(), EFI_FILE_MODE_READ, 0) };
    if failed(status) || file.is_null() {
        None
    } else {
        Some(file)
    }
}

fn close(file: *mut EfiFileProtocol) {
    if !file.is_null() {
        unsafe {
            let _ = ((*file).close)(file);
        }
    }
}

fn file_size(file: *mut EfiFileProtocol) -> Option<u64> {
    let mut guid = FILE_INFO_GUID;
    let mut needed: usize = 0;
    let status = unsafe { ((*file).get_info)(file, &mut guid, &mut needed, core::ptr::null_mut()) };
    if status != EFI_BUFFER_TOO_SMALL {
        return None;
    }

    let buf = memory::alloc_pool(needed)?;
    let mut got = needed;
    let status = unsafe { ((*file).get_info)(file, &mut guid, &mut got, buf as *mut _) };
    let result = if failed(status) {
        None
    } else {
        Some(unsafe { (*(buf as *const EfiFileInfo)).file_size })
    };
    memory::free_pool(buf);
    result
}

pub fn size(path: &str) -> Option<u64> {
    let file = open(path)?;
    let result = file_size(file);
    close(file);
    result
}

/// 带随机读的文件句柄。字体要用：字形散落在 `glyf` 表各处，
/// 每次开文件再关掉太慢，而把整个 TTC 读进内存又不现实（动辄 20 MB）。
pub struct Reader {
    file: *mut EfiFileProtocol,
    size: u64,
}

impl Reader {
    pub fn open(path: &str) -> Option<Reader> {
        let file = open(path)?;
        let size = match file_size(file) {
            Some(s) => s,
            None => {
                close(file);
                return None;
            }
        };
        Some(Reader { file, size })
    }

    pub fn size(&self) -> u64 {
        self.size
    }

    pub fn read_at(&self, off: u64, buf: &mut [u8]) -> usize {
        if off >= self.size || buf.is_empty() {
            return 0;
        }
        let want = (buf.len() as u64).min(self.size - off) as usize;
        unsafe {
            if failed(((*self.file).set_position)(self.file, off)) {
                return 0;
            }
            let mut got = want;
            if failed(((*self.file).read)(
                self.file,
                &mut got,
                buf.as_mut_ptr() as *mut core::ffi::c_void,
            )) {
                return 0;
            }
            got.min(want)
        }
    }
}

impl crate::font::Source for Reader {
    fn read_at(&self, off: u64, buf: &mut [u8]) -> usize {
        Reader::read_at(self, off, buf)
    }
}

impl Drop for Reader {
    fn drop(&mut self) {
        close(self.file);
    }
}

pub fn load(path: &str, dst: *mut u8, max: usize) -> Option<u64> {
    let file = open(path)?;
    let mut total = 0usize;

    loop {
        let remain = max - total;
        if remain == 0 {
            let mut probe = [0u8; 1];
            let mut n: usize = 1;
            let status = unsafe {
                ((*file).read)(file, &mut n, probe.as_mut_ptr() as *mut core::ffi::c_void)
            };
            if !failed(status) && n != 0 {
                close(file);
                return None;
            }
            break;
        }

        let mut n = remain;
        let status =
            unsafe { ((*file).read)(file, &mut n, dst.add(total) as *mut core::ffi::c_void) };
        if failed(status) {
            close(file);
            return None;
        }
        if n == 0 {
            break;
        }
        total += n;
    }

    close(file);
    Some(total as u64)
}

pub struct Blob {
    pub ptr: *mut u8,
    pub len: u64,
}

impl Blob {
    pub fn as_slice(&self) -> &[u8] {
        if self.ptr.is_null() || self.len == 0 {
            &[]
        } else {
            unsafe { core::slice::from_raw_parts(self.ptr, self.len as usize) }
        }
    }
}

impl Drop for Blob {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            memory::free_pool(self.ptr);
        }
    }
}

pub fn load_alloc(path: &str) -> Option<Blob> {
    let size = size(path)?;
    if size == u64::MAX {
        return None;
    }
    let buf = memory::alloc_pool(size as usize + 1)?;
    if let Some(got) = load(path, buf, size as usize) {
        if got != size {
            memory::free_pool(buf);
            return None;
        }
    } else {
        memory::free_pool(buf);
        return None;
    }
    unsafe {
        *buf.add(size as usize) = 0;
    }
    Some(Blob {
        ptr: buf,
        len: size,
    })
}
