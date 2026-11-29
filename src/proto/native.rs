// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 PlatypuxOS contributors
use super::{alloc_stack, build_memmap, fill_fb, load_blob, pb_strdup};
use crate::arch;
use crate::config::{Entry, PB_KASLR_OFF, PB_KASLR_ON};
use crate::efi::memory;
use crate::elf::{self, Image};
use crate::pb::*;
use crate::{efi, fatal, gop, kprint};
use core::mem::size_of;

unsafe fn read_u64(addr: u64) -> u64 {
    core::ptr::read_unaligned(addr as *const u64)
}

fn request_entry_valid(img: &Image, entry: u64) -> bool {
    for i in 0..img.count {
        let s = img.seg(i);
        if (s.flags & 1) != 0 && entry >= s.vaddr && entry < s.vaddr + s.memsz {
            return true;
        }
    }
    false
}

fn process_requests(img: &mut Image, resp: &mut NativeResponses) -> bool {
    for i in 0..img.count {
        let seg = *img.seg(i);
        let begin = (seg.paddr + 7) & !7u64;
        let end = seg.paddr + seg.memsz;

        let mut start = 0u64;
        let mut p = begin;
        while p + 8 <= end {
            if unsafe { read_u64(p) } == PB_REQUESTS_START_MAGIC {
                start = p;
                break;
            }
            p += 8;
        }
        if start == 0 {
            continue;
        }

        let mut entry_seen = false;
        let mut p = start + 8;
        loop {
            if p + 8 > end {
                return false;
            }
            if unsafe { read_u64(p) } == PB_REQUESTS_END_MAGIC {
                return true;
            }
            if p + size_of::<PbRequest>() as u64 > end {
                return false;
            }

            let req = p as *mut PbRequest;
            let (magic, kind, size, revision) = unsafe {
                ((*req).magic, (*req).kind, (*req).size, (*req).revision)
            };

            if magic != PB_REQUEST_MAGIC
                || size < size_of::<PbRequest>() as u32
                || (size & 7) != 0
                || p + size as u64 > end
            {
                return false;
            }
            if revision != 0 {
                p += size as u64;
                continue;
            }

            let response: *mut core::ffi::c_void = match kind {
                PB_REQUEST_MEMMAP => core::ptr::addr_of_mut!(resp.memmap).cast(),
                PB_REQUEST_HHDM => core::ptr::addr_of_mut!(resp.hhdm).cast(),
                PB_REQUEST_FRAMEBUFFER => core::ptr::addr_of_mut!(resp.framebuffer).cast(),
                PB_REQUEST_RSDP => core::ptr::addr_of_mut!(resp.rsdp).cast(),
                PB_REQUEST_SMBIOS => core::ptr::addr_of_mut!(resp.smbios).cast(),
                PB_REQUEST_MODULES => core::ptr::addr_of_mut!(resp.modules).cast(),
                PB_REQUEST_INITRD => core::ptr::addr_of_mut!(resp.initrd).cast(),
                PB_REQUEST_CMDLINE => core::ptr::addr_of_mut!(resp.cmdline).cast(),
                PB_REQUEST_DTB => core::ptr::addr_of_mut!(resp.dtb).cast(),
                PB_REQUEST_BOOT_HARTID => core::ptr::addr_of_mut!(resp.hartid).cast(),
                PB_REQUEST_KERNEL => core::ptr::addr_of_mut!(resp.kernel).cast(),
                PB_REQUEST_EFI => core::ptr::addr_of_mut!(resp.efi).cast(),
                PB_REQUEST_KASLR_INFO => core::ptr::addr_of_mut!(resp.kaslr).cast(),
                PB_REQUEST_ENTRY_POINT => {
                    if (size as usize) < size_of::<PbEntryPointRequest>() {
                        return false;
                    }
                    if !entry_seen {
                        let ep = unsafe { &*(p as *const PbEntryPointRequest) };
                        let selected = if ep.entry.is_null() {
                            img.entry
                        } else {
                            ep.entry as u64
                        };
                        if !request_entry_valid(img, selected) {
                            kprint!("Native: invalid requested entry {:#x}\n", selected);
                            return false;
                        }

                        let Some(er) = memory::alloc_pool(size_of::<PbEntryPointResponse>())
                            .map(|p| p as *mut PbEntryPointResponse)
                        else {
                            return false;
                        };
                        unsafe {
                            (*er).revision = 0;
                            (*er).entry = selected;
                            (*req).response = er.cast();
                        }
                        img.entry = selected;
                        entry_seen = true;
                        if !ep.entry.is_null() {
                            kprint!("Native entry override: {:#x}\n", selected);
                        }
                        p += size as u64;
                        continue;
                    }
                    p += size as u64;
                    continue;
                }
                _ => {
                    p += size as u64;
                    continue;
                }
            };

            unsafe {
                (*req).response = response;
            }
            p += size as u64;
        }
    }
    false
}

pub fn boot(entry: &Entry) -> ! {
    if entry.kernel.is_empty() {
        fatal!("native entry has no kernel path");
    }

    kprint!("Loading kernel: {}\n", entry.kernel.as_str());
    let Some(mut img) = elf::load_file_high(entry.kernel.as_str()) else {
        fatal!(
            "cannot load high-half ELF kernel: {}",
            entry.kernel.as_str()
        );
    };
    kprint!(
        "Kernel entry: {:#x}, phys base: {:#x}, {} segments\n",
        img.entry,
        img.phys_base,
        img.count
    );
    kprint!(
        "PIE relocations: {:#x} + {:#x}\n",
        img.rela_vaddr,
        img.rela_size
    );

    let mut initrd_addr = 0u64;
    let mut initrd_size = 0u64;
    if !entry.initrd.is_empty() {
        kprint!("Loading initrd: {}\n", entry.initrd.as_str());
        match load_blob(entry.initrd.as_str()) {
            Some((a, s)) => {
                initrd_addr = a;
                initrd_size = s;
            }
            None => fatal!("cannot load initrd: {}", entry.initrd.as_str()),
        }
    }

    let nmod = entry.module_count;
    let mut modules: *mut PbModule = core::ptr::null_mut();
    if nmod > 0 {
        let Some(buf) = memory::alloc_pool(nmod * size_of::<PbModule>()) else {
            fatal!("cannot allocate module table");
        };
        modules = buf as *mut PbModule;
        unsafe {
            core::ptr::write_bytes(modules as *mut u8, 0, nmod * size_of::<PbModule>());
        }
        for i in 0..nmod {
            let path = entry.modules[i].as_str();
            kprint!("Loading module: {}\n", path);
            let Some((a, s)) = load_blob(path) else {
                fatal!("cannot load module: {}", path);
            };
            unsafe {
                (*modules.add(i)).address = a;
                (*modules.add(i)).size = s;
                (*modules.add(i)).path = pb_strdup(path);
                (*modules.add(i)).cmdline = core::ptr::null();
            }
        }
    }

    let Some(resp_ptr) = memory::alloc_pool(size_of::<NativeResponses>()) else {
        fatal!("cannot allocate boot responses");
    };
    let resp = resp_ptr as *mut NativeResponses;
    unsafe {
        core::ptr::write(resp, NativeResponses::default());
    }

    let stack_top = alloc_stack(64 * 1024);

    let resp = unsafe { &mut *resp };
    resp.hhdm.offset = PB_HHDM_BASE;
    resp.kernel.kernel_phys = img.phys_base;
    resp.kernel.kernel_entry = img.entry;
    resp.hartid.hartid = arch::boot_hartid();
    resp.efi.system_table = crate::st() as u64;

    if !entry.cmdline.is_empty() {
        resp.cmdline.cmdline = pb_strdup(entry.cmdline.as_str());
    }
    if initrd_size != 0 {
        resp.initrd.phys = initrd_addr;
        resp.initrd.size = initrd_size;
    }
    if nmod > 0 {
        resp.modules.modules = modules;
        resp.modules.count = nmod as u64;
    }
    if gop::fb().valid {
        fill_fb(&mut resp.framebuffer.fb);
    }
    resp.rsdp.rsdp = efi::tables::rsdp();
    resp.smbios.smbios = efi::tables::smbios();

    #[cfg(target_arch = "riscv64")]
    if entry.fdt_count > 0 {
        let Some(buf) = memory::alloc_pool(entry.fdt_count * size_of::<u64>()) else {
            fatal!("cannot allocate device tree list");
        };
        let dtbs = buf as *mut u64;
        for i in 0..entry.fdt_count {
            let path = entry.fdt[i].as_str();
            kprint!("Loading device tree: {}\n", path);
            let Some((a, _)) = load_blob(path) else {
                fatal!("cannot load device tree: {}", path);
            };
            unsafe {
                *dtbs.add(i) = a;
            }
        }
        resp.dtb.dtbs = dtbs;
        resp.dtb.count = entry.fdt_count as u64;
    }

    match build_memmap() {
        Some((entries, count)) => {
            resp.memmap.entries = entries;
            resp.memmap.count = count;
        }
        None => fatal!("cannot build memory map"),
    }
    resp.memmap.entry_size = size_of::<PbMemmapEntry>() as u64;

    kprint!("Exiting boot services...\n");

    #[cfg(target_arch = "x86_64")]
    let bits = arch::x86_64::select_bits(entry.paging);
    #[cfg(target_arch = "riscv64")]
    let bits = arch::riscv64::select_bits(entry.paging, &img);

    let link_base = img.vmin;
    let image_size = img.vmax - img.vmin;
    let mut range_start = 0u64;
    let mut range_end = 0u64;
    let mut bias = 0u64;
    let mut kaslr_applied = false;

    let mut want_kaslr = entry.kaslr != PB_KASLR_OFF
        && (entry.kaslr == PB_KASLR_ON || arch::rng_available());
    if want_kaslr && !arch::rng_available() {
        kprint!("KASLR: no hardware random source, disabled\n");
        want_kaslr = false;
    }
    if want_kaslr {
        let hb = arch::high_half_base(bits);
        let span = image_size;
        let slots = (u64::MAX - hb + 1 - span) / 4096;
        if slots != 0 {
            range_start = hb;
            range_end = hb + (slots - 1) * 4096;
        }
        let mut r = 0u64;
        if slots != 0 && arch::random_u64(&mut r) == 0 {
            let base = hb + (r % slots) * 4096;
            bias = base - img.vmin;
            kaslr_applied = true;
            kprint!("KASLR: base {:#x}, bias {:#x}\n", base, bias);
        } else {
            kprint!("KASLR: no usable random range, disabled\n");
        }
    }

    if !elf::relocate_pie(&mut img, bias) {
        fatal!("cannot apply PIE relocations");
    }
    resp.kernel.kernel_entry = img.entry;

    resp.kaslr.offset = bias;
    resp.kaslr.kernel_base = img.vmin;
    resp.kaslr.link_base = link_base;
    resp.kaslr.kernel_phys = img.phys_base;
    resp.kaslr.size = image_size;
    resp.kaslr.range_start = range_start;
    resp.kaslr.range_end = range_end;
    resp.kaslr.enabled = kaslr_applied as u64;

    if !process_requests(&mut img, resp) {
        fatal!("invalid native request area");
    }

    #[cfg(target_arch = "x86_64")]
    {
        kprint!("Paging: {}-bit\n", bits);
        let cr3 = arch::x86_64::build_page_tables(&img, bits);
        memory::exit_boot_services();
        unsafe { arch::x86_64::jump(img.entry, cr3, stack_top) }
    }

    #[cfg(target_arch = "riscv64")]
    {
        let root = arch::riscv64::build_page_tables(&img, bits);
        let mode: u64 = match bits {
            39 => 8,
            48 => 9,
            _ => 10,
        };
        let satp = (mode << 60) | (root >> 12);
        memory::exit_boot_services();
        unsafe { arch::riscv64::jump(img.entry, resp.hartid.hartid, stack_top, satp) }
    }
}
