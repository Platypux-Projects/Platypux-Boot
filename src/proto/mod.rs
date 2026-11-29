// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 PlatypuxOS contributors
pub mod linux;
pub mod multiboot2;
pub mod native;

use crate::config::{self, protocol_name, PB_PROTO_LINUX, PB_PROTO_MULTIBOOT2};
use crate::efi::{
    console, fs, memory, EfiMemoryDescriptor, EFI_ACPI_MEMORY_NVS, EFI_ACPI_RECLAIM_MEMORY,
    EFI_BOOT_SERVICES_CODE, EFI_BOOT_SERVICES_DATA, EFI_CONVENTIONAL_MEMORY, EFI_LOADER_CODE,
    EFI_LOADER_DATA, EFI_UNUSABLE_MEMORY,
};
use crate::gop;
use crate::pb::*;
use crate::kprint;

pub fn boot_main() {
    let Some(cfg) = config::load() else {
        kprint!("No valid /boot/boot.cfg found.\n");
        return;
    };

    kprint!(
        "Entries: {}, default: {}, timeout: {} s\n",
        cfg.entry_count,
        cfg.default_index,
        cfg.timeout
    );

    let idx = crate::menu::menu_select(cfg);
    {
        let entry = &cfg.entries[idx];
        console::clear();
        kprint!(
            "Booting \"{}\" (protocol: {})\n",
            entry.title.as_str(),
            protocol_name(entry.protocol)
        );
        kprint!("Kernel: {}\n", entry.kernel.as_str());

        match entry.protocol {
            PB_PROTO_MULTIBOOT2 => multiboot2::boot(entry),
            PB_PROTO_LINUX => linux::boot(entry),
            _ => native::boot(entry),
        }
    }
}

pub fn pb_strdup(s: &str) -> *const u8 {
    let n = s.len() + 1;
    let Some(p) = memory::alloc_pool(n) else {
        return core::ptr::null();
    };
    unsafe {
        core::ptr::copy_nonoverlapping(s.as_ptr(), p, s.len());
        *p.add(s.len()) = 0;
    }
    p
}

pub fn load_blob(path: &str) -> Option<(u64, u64)> {
    let size = fs::size(path)?;
    if size == 0 {
        return Some((0, 0));
    }
    let pages = (size + 4095) / 4096;
    let addr = memory::alloc_pages(pages)?;
    let got = fs::load(path, addr as *mut u8, (pages * 4096) as usize)?;
    if got != size {
        return None;
    }
    Some((addr, size))
}

fn pb_mem_type(kind: u32) -> u32 {
    match kind {
        EFI_CONVENTIONAL_MEMORY => PB_MEM_USABLE,
        EFI_LOADER_CODE | EFI_LOADER_DATA => PB_MEM_BOOTLOADER,
        EFI_BOOT_SERVICES_CODE | EFI_BOOT_SERVICES_DATA => PB_MEM_USABLE,
        EFI_ACPI_RECLAIM_MEMORY => PB_MEM_ACPI_RECLAIMABLE,
        EFI_ACPI_MEMORY_NVS => PB_MEM_ACPI_NVS,
        EFI_UNUSABLE_MEMORY => PB_MEM_BAD,
        _ => PB_MEM_RESERVED,
    }
}

pub fn build_memmap() -> Option<(*mut PbMemmapEntry, u64)> {
    let mm = memory::map_get()?;
    let n = mm.count();
    let bytes = n * core::mem::size_of::<PbMemmapEntry>();
    let entries = memory::alloc_pool(bytes)? as *mut PbMemmapEntry;

    for (i, d) in mm.iter().enumerate() {
        unsafe {
            *entries.add(i) = PbMemmapEntry {
                base: d.physical_start,
                length: d.number_of_pages * 4096,
                kind: pb_mem_type(d.kind),
                reserved: 0,
            };
        }
    }

    let mut mm = mm;
    memory::map_free(&mut mm);
    Some((entries, n as u64))
}

pub fn fill_fb(fb: &mut PbFramebuffer) {
    *fb = PbFramebuffer::default();
    let g = gop::fb();
    if !g.valid {
        return;
    }
    fb.address = g.address;
    fb.width = g.width;
    fb.height = g.height;
    fb.pitch = g.pitch;
    fb.bpp = g.bpp;
    fb.memory_model = g.model;
    fb.red_mask_size = g.red_size;
    fb.red_mask_shift = g.red_shift;
    fb.green_mask_size = g.green_size;
    fb.green_mask_shift = g.green_shift;
    fb.blue_mask_size = g.blue_size;
    fb.blue_mask_shift = g.blue_shift;
}

pub fn alloc_stack(bytes: u64) -> u64 {
    let pages = (bytes + 4095) / 4096;
    match memory::alloc_pages(pages) {
        Some(addr) => addr + pages * 4096,
        None => crate::fatal!("cannot allocate kernel stack"),
    }
}

pub fn is_ram_type(kind: u32) -> bool {
    matches!(
        kind,
        EFI_LOADER_CODE
            | EFI_LOADER_DATA
            | EFI_BOOT_SERVICES_CODE
            | EFI_BOOT_SERVICES_DATA
            | crate::efi::EFI_RUNTIME_SERVICES_CODE
            | crate::efi::EFI_RUNTIME_SERVICES_DATA
            | EFI_CONVENTIONAL_MEMORY
            | EFI_ACPI_RECLAIM_MEMORY
            | EFI_ACPI_MEMORY_NVS
            | crate::efi::EFI_PERSISTENT_MEMORY
    )
}

pub fn for_each_descriptor(mut f: impl FnMut(&EfiMemoryDescriptor)) {
    if let Some(mm) = memory::map_get() {
        for d in mm.iter() {
            if d.number_of_pages != 0 {
                f(&d);
            }
        }
        let mut mm = mm;
        memory::map_free(&mut mm);
    }
}
