// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 PlatypuxOS contributors
use super::*;
use crate::{boot_services, fatal, image_handle};

#[derive(Clone, Copy)]
pub struct MemMap {
    pub map: *mut u8,
    pub size: usize,
    pub desc_size: usize,
    pub key: usize,
    pub version: u32,
}

impl MemMap {
    pub const fn empty() -> Self {
        Self {
            map: core::ptr::null_mut(),
            size: 0,
            desc_size: 0,
            key: 0,
            version: 0,
        }
    }

    pub fn count(&self) -> usize {
        if self.desc_size == 0 {
            return 0;
        }
        self.size / self.desc_size
    }

    pub fn descriptor(&self, index: usize) -> Option<EfiMemoryDescriptor> {
        if index >= self.count() {
            return None;
        }
        let ptr = unsafe { self.map.add(index * self.desc_size) } as *const EfiMemoryDescriptor;
        Some(unsafe { core::ptr::read_unaligned(ptr) })
    }

    pub fn iter(&self) -> MemMapIter<'_> {
        MemMapIter { mm: self, index: 0 }
    }
}

pub struct MemMapIter<'a> {
    mm: &'a MemMap,
    index: usize,
}

impl Iterator for MemMapIter<'_> {
    type Item = EfiMemoryDescriptor;

    fn next(&mut self) -> Option<Self::Item> {
        let d = self.mm.descriptor(self.index)?;
        self.index += 1;
        Some(d)
    }
}

pub fn alloc_pool(size: usize) -> Option<*mut u8> {
    let bs = boot_services()?;
    let mut out: *mut core::ffi::c_void = core::ptr::null_mut();
    let status = unsafe { (bs.allocate_pool)(EFI_LOADER_DATA, size, &mut out) };
    if failed(status) {
        None
    } else {
        Some(out as *mut u8)
    }
}

pub fn free_pool(p: *mut u8) {
    if p.is_null() {
        return;
    }
    if let Some(bs) = boot_services() {
        unsafe {
            let _ = (bs.free_pool)(p as *mut core::ffi::c_void);
        }
    }
}

pub fn map_free(mm: &mut MemMap) {
    if !mm.map.is_null() {
        free_pool(mm.map);
    }
    *mm = MemMap::empty();
}

pub fn map_get() -> Option<MemMap> {
    let bs = boot_services()?;

    for _ in 0..8 {
        let mut size: usize = 0;
        let mut key: usize = 0;
        let mut desc: usize = 0;
        let mut ver: u32 = 0;

        let status = unsafe {
            (bs.get_memory_map)(
                &mut size,
                core::ptr::null_mut(),
                &mut key,
                &mut desc,
                &mut ver,
            )
        };
        if status != EFI_BUFFER_TOO_SMALL {
            return None;
        }

        size += desc * 8;
        let buf = alloc_pool(size)?;

        let mut got = size;
        let status = unsafe {
            (bs.get_memory_map)(
                &mut got,
                buf as *mut EfiMemoryDescriptor,
                &mut key,
                &mut desc,
                &mut ver,
            )
        };
        if !failed(status) {
            return Some(MemMap {
                map: buf,
                size: got,
                desc_size: desc,
                key,
                version: ver,
            });
        }
        free_pool(buf);
        if status != EFI_BUFFER_TOO_SMALL {
            return None;
        }
    }
    None
}

pub fn alloc_pages(pages: u64) -> Option<u64> {
    let bs = boot_services()?;
    let mut addr: u64 = 0;
    let status = unsafe {
        (bs.allocate_pages)(
            ALLOCATE_ANY_PAGES,
            EFI_LOADER_DATA,
            pages as usize,
            &mut addr,
        )
    };
    if failed(status) {
        None
    } else {
        Some(addr)
    }
}

pub fn alloc_pages_at(addr: u64, pages: u64) -> Option<u64> {
    let bs = boot_services()?;
    let mut a = addr;
    let status =
        unsafe { (bs.allocate_pages)(ALLOCATE_ADDRESS, EFI_LOADER_DATA, pages as usize, &mut a) };
    if failed(status) {
        None
    } else {
        Some(a)
    }
}

pub fn alloc_pages_below(max_addr: u64, pages: u64) -> Option<u64> {
    let bs = boot_services()?;
    let mut a = max_addr;
    let status = unsafe {
        (bs.allocate_pages)(
            ALLOCATE_MAX_ADDRESS,
            EFI_LOADER_DATA,
            pages as usize,
            &mut a,
        )
    };
    if failed(status) {
        None
    } else {
        Some(a)
    }
}

pub fn zero(addr: u64, bytes: u64) {
    if addr == 0 || bytes == 0 {
        return;
    }
    unsafe {
        core::ptr::write_bytes(addr as *mut u8, 0, bytes as usize);
    }
}

pub fn exit_boot_services() {
    let Some(bs) = boot_services() else {
        fatal!("boot services unavailable");
    };

    for _ in 0..32 {
        let mut mm = match map_get() {
            Some(mm) => mm,
            None => fatal!("cannot get memory map before ExitBootServices"),
        };

        // 这一返回固件的 IDT 和中断处理程序就全作废了，可固件只保证关掉
        // 8254，LAPIC 定时器之类还 armed 的中断源会跳进一个不存在的处理
        // 程序。进固件之前先把中断关掉；调用失败再恢复原状重试。
        let was_on = crate::arch::interrupts_off();
        let status = unsafe { (bs.exit_boot_services)(image_handle(), mm.key) };
        if !failed(status) {
            return;
        }
        if was_on {
            crate::arch::interrupts_on();
        }
        map_free(&mut mm);
    }
    fatal!("ExitBootServices failed repeatedly")
}
