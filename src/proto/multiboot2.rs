// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 PlatypuxOS contributors
#[cfg(target_arch = "x86_64")]
mod imp {
    use crate::config::{Entry, PB_MAX_MODULES};
    use crate::efi::{self, fs, gop, memory};
    use crate::elf::{Seg, PB_ELF_MAX_SEGS};
    use crate::proto::require_signature;
    use crate::verify::Kind;
    use crate::{fatal, kprint};
    use core::mem::size_of;

    const MB2_BOOTLOADER_MAGIC: u32 = 0x36d7_6289;

    const MB2_TAG_END: u32 = 0;
    const MB2_TAG_CMDLINE: u32 = 1;
    const MB2_TAG_BOOTLOADER: u32 = 2;
    const MB2_TAG_MODULE: u32 = 3;
    const MB2_TAG_BASIC_MEM: u32 = 4;
    const MB2_TAG_MMAP: u32 = 6;
    const MB2_TAG_FRAMEBUFFER: u32 = 8;
    const MB2_TAG_ELF_SECTIONS: u32 = 9;
    const MB2_TAG_ACPI_OLD: u32 = 14;
    const MB2_TAG_ACPI_NEW: u32 = 15;

    const MB2_MMAP_AVAILABLE: u32 = 1;
    const MB2_MMAP_RESERVED: u32 = 2;
    const MB2_MMAP_ACPI_RECL: u32 = 3;
    const MB2_MMAP_ACPI_NVS: u32 = 4;
    const MB2_MMAP_BAD: u32 = 5;

    const FOUR_GIB: u64 = 0xFFFF_FFFF;

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct Tag {
        kind: u32,
        size: u32,
    }

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct BasicMem {
        kind: u32,
        size: u32,
        mem_lower: u32,
        mem_upper: u32,
    }

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct MmapEntry {
        addr: u64,
        len: u64,
        kind: u32,
        zero: u32,
    }

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct TagMmap {
        kind: u32,
        size: u32,
        entry_size: u32,
        entry_version: u32,
    }

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct TagFb {
        kind: u32,
        size: u32,
        addr: u64,
        pitch: u32,
        width: u32,
        height: u32,
        bpp: u8,
        fb_type: u8,
        reserved: u16,
        red_pos: u8,
        red_size: u8,
        green_pos: u8,
        green_size: u8,
        blue_pos: u8,
        blue_size: u8,
    }

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct TagModule {
        kind: u32,
        size: u32,
        mod_start: u32,
        mod_end: u32,
    }

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct TagAcpi {
        kind: u32,
        size: u32,
    }

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct TagElfSections {
        kind: u32,
        size: u32,
        num: u32,
        entsize: u32,
        shndx: u32,
    }

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct SimpleEntry {
        addr: u64,
        len: u64,
        kind: u32,
    }

    #[allow(dead_code)]
    pub struct Mb2Elf {
        pub file: *const u8,
        pub size: u64,
        pub shoff: u64,
        pub shnum: u32,
        pub shentsize: u32,
        pub shstrndx: u32,
        pub entry: u64,
        pub count: usize,
        pub segs: [Seg; PB_ELF_MAX_SEGS],
    }

    fn range_ok(off: u64, len: u64, total: u64) -> bool {
        off <= total && len <= total - off
    }

    unsafe fn rd16(p: *const u8) -> u16 {
        u16::from_le_bytes([*p, *p.add(1)])
    }
    unsafe fn rd32(p: *const u8) -> u32 {
        u32::from_le_bytes([*p, *p.add(1), *p.add(2), *p.add(3)])
    }
    unsafe fn rd64(p: *const u8) -> u64 {
        let mut b = [0u8; 8];
        for (i, byte) in b.iter_mut().enumerate() {
            *byte = *p.add(i);
        }
        u64::from_le_bytes(b)
    }

    struct ElfHdr {
        is64: bool,
        etype: u32,
        machine: u16,
        entry: u64,
        phoff: u64,
        shoff: u64,
        phentsize: u16,
        phnum: u16,
        shentsize: u16,
        shnum: u16,
        shstrndx: u16,
    }

    unsafe fn read_hdr(file: *const u8, size: u64) -> Option<ElfHdr> {
        if size < 64 {
            return None;
        }
        let id = file;
        if *id != 0x7f || *id.add(1) != b'E' || *id.add(2) != b'L' || *id.add(3) != b'F' {
            return None;
        }
        if *id.add(5) != 1 {
            return None;
        }
        let is64 = match *id.add(4) {
            2 => true,
            1 => false,
            _ => return None,
        };

        if is64 {
            Some(ElfHdr {
                is64,
                etype: rd16(file.add(16)) as u32,
                machine: rd16(file.add(18)),
                entry: rd64(file.add(24)),
                phoff: rd64(file.add(32)),
                shoff: rd64(file.add(40)),
                phentsize: rd16(file.add(54)),
                phnum: rd16(file.add(56)),
                shentsize: rd16(file.add(58)),
                shnum: rd16(file.add(60)),
                shstrndx: rd16(file.add(62)),
            })
        } else {
            Some(ElfHdr {
                is64,
                etype: rd16(file.add(16)) as u32,
                machine: rd16(file.add(18)),
                entry: rd32(file.add(24)) as u64,
                phoff: rd32(file.add(28)) as u64,
                shoff: rd32(file.add(32)) as u64,
                phentsize: rd16(file.add(42)),
                phnum: rd16(file.add(44)),
                shentsize: rd16(file.add(46)),
                shnum: rd16(file.add(48)),
                shstrndx: rd16(file.add(50)),
            })
        }
    }

    struct Phdr {
        kind: u32,
        flags: u32,
        offset: u64,
        vaddr: u64,
        paddr: u64,
        filesz: u64,
        memsz: u64,
    }

    unsafe fn read_phdr(file: *const u8, hdr: &ElfHdr, i: usize) -> Phdr {
        let p = file.add(hdr.phoff as usize + i * hdr.phentsize as usize);
        if hdr.is64 {
            Phdr {
                kind: rd32(p),
                flags: rd32(p.add(4)),
                offset: rd64(p.add(8)),
                vaddr: rd64(p.add(16)),
                paddr: rd64(p.add(24)),
                filesz: rd64(p.add(32)),
                memsz: rd64(p.add(40)),
            }
        } else {
            Phdr {
                kind: rd32(p),
                flags: rd32(p.add(24)),
                offset: rd32(p.add(4)) as u64,
                vaddr: rd32(p.add(8)) as u64,
                paddr: rd32(p.add(12)) as u64,
                filesz: rd32(p.add(16)) as u64,
                memsz: rd32(p.add(20)) as u64,
            }
        }
    }

    unsafe fn elf_load(data: *const u8, size: u64) -> Option<Mb2Elf> {
        let hdr = read_hdr(data, size)?;
        if hdr.etype != 2 && hdr.etype != 3 {
            return None;
        }
        if hdr.machine != 3 && hdr.machine != 62 {
            return None;
        }
        let want_ph = if hdr.is64 { 56 } else { 32 };
        if hdr.phentsize as usize != want_ph {
            return None;
        }
        if !range_ok(hdr.phoff, hdr.phnum as u64 * hdr.phentsize as u64, size) {
            return None;
        }

        let mut out = Mb2Elf {
            file: data,
            size,
            shoff: hdr.shoff,
            shnum: 0,
            shentsize: 0,
            shstrndx: 0,
            entry: 0,
            count: 0,
            segs: [Seg::default(); PB_ELF_MAX_SEGS],
        };

        let mut min_pa = u64::MAX;
        let mut max_pa = 0u64;
        let mut count = 0usize;

        for i in 0..hdr.phnum as usize {
            let ph = read_phdr(data, &hdr, i);
            if ph.kind != 1 || ph.memsz == 0 {
                continue;
            }
            if ph.filesz > ph.memsz || !range_ok(ph.offset, ph.filesz, size) {
                return None;
            }
            if count >= PB_ELF_MAX_SEGS {
                return None;
            }
            let paddr = if ph.paddr != 0 { ph.paddr } else { ph.vaddr };
            if paddr.checked_add(ph.memsz).is_none() || paddr + ph.memsz > FOUR_GIB {
                return None;
            }

            let start = paddr & !0xFFF;
            let end = (paddr + ph.memsz + 0xFFF) & !0xFFF;
            min_pa = min_pa.min(start);
            max_pa = max_pa.max(end);

            out.segs[count] = Seg {
                vaddr: paddr,
                paddr,
                filesz: ph.filesz,
                memsz: ph.memsz,
                flags: ph.flags,
            };
            count += 1;
        }

        if count == 0 || max_pa <= min_pa || hdr.entry >= FOUR_GIB {
            return None;
        }
        if hdr.entry < min_pa || hdr.entry >= max_pa {
            return None;
        }

        let pages = (max_pa - min_pa) / 4096;
        memory::alloc_pages_at(min_pa, pages)?;

        for i in 0..hdr.phnum as usize {
            let ph = read_phdr(data, &hdr, i);
            if ph.kind != 1 || ph.memsz == 0 {
                continue;
            }
            let paddr = if ph.paddr != 0 { ph.paddr } else { ph.vaddr };
            core::ptr::copy_nonoverlapping(
                data.add(ph.offset as usize),
                paddr as *mut u8,
                ph.filesz as usize,
            );
            if ph.memsz > ph.filesz {
                core::ptr::write_bytes(
                    (paddr + ph.filesz) as *mut u8,
                    0,
                    (ph.memsz - ph.filesz) as usize,
                );
            }
        }

        out.entry = hdr.entry;
        out.count = count;
        out.shoff = hdr.shoff;
        out.shnum = hdr.shnum as u32;
        out.shentsize = hdr.shentsize as u32;
        out.shstrndx = hdr.shstrndx as u32;
        if out.shnum != 0
            && (out.shentsize == 0
                || !range_ok(hdr.shoff, out.shnum as u64 * out.shentsize as u64, size))
        {
            out.shnum = 0;
        }
        Some(out)
    }

    struct Buf {
        base: *mut u8,
        cap: u64,
        off: u64,
        overflow: bool,
    }

    impl Buf {
        fn count_only() -> Self {
            Self {
                base: core::ptr::null_mut(),
                cap: u64::MAX,
                off: 0,
                overflow: false,
            }
        }

        fn alloc(&mut self, size: u64) -> u64 {
            let aligned = (size + 7) & !7u64;
            if self.off + aligned > self.cap {
                self.overflow = true;
                return 0;
            }
            let off = self.off;
            self.off += aligned;
            off
        }

        fn ptr(&self, off: u64) -> *mut u8 {
            if self.base.is_null() {
                core::ptr::null_mut()
            } else {
                unsafe { self.base.add(off as usize) }
            }
        }

        fn alloc_string(&mut self, kind: u32, s: &str) -> u64 {
            let len = s.len() as u64 + 1;
            let off = self.alloc(8 + len);
            if self.base.is_null() || self.overflow {
                return off;
            }
            unsafe {
                let t = self.ptr(off) as *mut Tag;
                (*t).kind = kind;
                (*t).size = ((8 + len + 7) & !7u64) as u32;
                core::ptr::copy_nonoverlapping(s.as_ptr(), (t as *mut u8).add(8), s.len());
                *(t as *mut u8).add(8 + s.len()) = 0;
            }
            off
        }
    }

    fn mb2_mem_type(efi_type: u32) -> u32 {
        match efi_type {
            efi::EFI_CONVENTIONAL_MEMORY
            | efi::EFI_BOOT_SERVICES_CODE
            | efi::EFI_BOOT_SERVICES_DATA => MB2_MMAP_AVAILABLE,
            efi::EFI_ACPI_RECLAIM_MEMORY => MB2_MMAP_ACPI_RECL,
            efi::EFI_ACPI_MEMORY_NVS => MB2_MMAP_ACPI_NVS,
            efi::EFI_UNUSABLE_MEMORY => MB2_MMAP_BAD,
            _ => MB2_MMAP_RESERVED,
        }
    }

    fn collect_mmap(mm: &memory::MemMap, out: &mut [SimpleEntry]) -> usize {
        let mut count = 0usize;
        for d in mm.iter() {
            if count >= out.len() {
                break;
            }
            if d.number_of_pages == 0 {
                continue;
            }
            out[count] = SimpleEntry {
                addr: d.physical_start,
                len: d.number_of_pages * 4096,
                kind: mb2_mem_type(d.kind),
            };
            count += 1;
        }
        count
    }

    struct Modules {
        start: [u32; PB_MAX_MODULES + 1],
        end: [u32; PB_MAX_MODULES + 1],
        path: [&'static str; PB_MAX_MODULES + 1],
        count: usize,
    }

    fn load_modules(entry: &Entry) -> Modules {
        let mut m = Modules {
            start: [0; PB_MAX_MODULES + 1],
            end: [0; PB_MAX_MODULES + 1],
            path: [""; PB_MAX_MODULES + 1],
            count: 0,
        };

        let load_one = |path: &str, kind: Kind, m: &mut Modules| {
            require_signature(path, kind);
            let Some((addr, size)) = load_blob_below(path) else {
                fatal!("cannot load module below 4GiB: {}", path);
            };
            m.start[m.count] = addr as u32;
            m.end[m.count] = (addr + size) as u32;
            m.path[m.count] = leak_str(path);
            m.count += 1;
        };

        for path in entry.modules.iter().take(entry.module_count) {
            if m.count > PB_MAX_MODULES {
                break;
            }
            load_one(path.as_str(), Kind::Module, &mut m);
        }
        if !entry.initrd.is_empty() && m.count < PB_MAX_MODULES + 1 {
            load_one(entry.initrd.as_str(), Kind::Image, &mut m);
        }
        m
    }

    fn leak_str(s: &str) -> &'static str {
        let p = super::super::pb_strdup(s);
        if p.is_null() {
            return "";
        }
        unsafe {
            let mut n = 0usize;
            while *p.add(n) != 0 {
                n += 1;
            }
            core::str::from_utf8_unchecked(core::slice::from_raw_parts(p, n))
        }
    }

    fn load_blob_below(path: &str) -> Option<(u64, u64)> {
        let size = fs::size(path)?;
        let pages = size.div_ceil(4096).max(1);
        let addr = memory::alloc_pages_below(FOUR_GIB, pages)?;
        if size != 0 {
            let got = fs::load(path, addr as *mut u8, (pages * 4096) as usize)?;
            if got != size {
                return None;
            }
        }
        Some((addr, size))
    }

    pub fn boot(entry: &Entry) -> ! {
        if entry.kernel.is_empty() {
            fatal!("multiboot2 entry has no kernel path");
        }

        require_signature(entry.kernel.as_str(), Kind::Image);
        kprint!("Loading multiboot2 kernel: {}\n", entry.kernel.as_str());

        let blob = match fs::load_alloc(entry.kernel.as_str()) {
            Some(b) => b,
            None => fatal!("cannot read kernel: {}", entry.kernel.as_str()),
        };

        let img = unsafe { elf_load(blob.ptr as *const u8, blob.len) };
        let Some(img) = img else {
            fatal!(
                "not a valid multiboot2 ELF kernel: {}",
                entry.kernel.as_str()
            );
        };
        kprint!(
            "Multiboot2 entry: {:#x}, {} segments\n",
            img.entry,
            img.count
        );

        let mods = load_modules(entry);

        // 这里只量一下有多长，真正要交给内核的那份 map 要等信息结构和交接栈都
        // 分配完再取。中间每分配一次都可能把一个 descriptor 拆成两三条，所以按
        // 当前条数再留一点余量，最后按实际条数填。
        let Some(mm) = memory::map_get() else {
            fatal!("cannot get memory map for multiboot2");
        };
        let map_max = mm.count() + 8;
        let mut mm = mm;
        memory::map_free(&mut mm);

        let Some(map_buf) = memory::alloc_pool(map_max * size_of::<SimpleEntry>()) else {
            fatal!("cannot allocate multiboot2 memory map");
        };
        let map = map_buf as *mut SimpleEntry;

        let fb = gop::fb();
        let rsdp = efi::tables::rsdp();
        let revision = unsafe { crate::st().as_ref().map(|s| s.hdr.revision).unwrap_or(0) };
        let rsdp_size: u32 = if revision >= 0x0002_0000 { 36 } else { 20 };

        let mut need = Buf::count_only();
        need.alloc(size_of::<Tag>() as u64);
        if !entry.cmdline.is_empty() {
            need.alloc_string(MB2_TAG_CMDLINE, entry.cmdline.as_str());
        }
        need.alloc_string(MB2_TAG_BOOTLOADER, "Platypux-Boot-RS");
        need.alloc(size_of::<BasicMem>() as u64);
        need.alloc(size_of::<TagMmap>() as u64 + map_max as u64 * size_of::<MmapEntry>() as u64);
        if fb.valid {
            need.alloc(size_of::<TagFb>() as u64);
        }
        for path in mods.path.iter().take(mods.count) {
            need.alloc_string(MB2_TAG_MODULE, path);
        }
        if rsdp != 0 {
            need.alloc(size_of::<TagAcpi>() as u64 + rsdp_size as u64);
        }
        if img.shnum != 0 {
            need.alloc(
                size_of::<TagElfSections>() as u64 + img.shnum as u64 * img.shentsize as u64,
            );
        }
        need.alloc(size_of::<Tag>() as u64);
        if need.overflow {
            fatal!("multiboot2 info structure is too large");
        }

        let info_size = need.off;
        let info_pages = info_size.div_ceil(4096);
        let Some(info_addr) = memory::alloc_pages_below(FOUR_GIB, info_pages) else {
            fatal!("cannot allocate multiboot2 info below 4GiB");
        };
        memory::zero(info_addr, info_pages * 4096);

        let Some(stack) = memory::alloc_pages_below(FOUR_GIB, 16) else {
            fatal!("cannot allocate 32-bit stack below 4GiB");
        };

        // 信息结构、交接栈、模块、map 缓冲都已经分配完了，现在取的这张图才是
        // 内核真正该照着用的：上面这些页在里面是 reserved，不会被当成空闲内存。
        let Some(mm) = memory::map_get() else {
            fatal!("cannot get memory map for multiboot2");
        };
        let map_slice = unsafe { core::slice::from_raw_parts_mut(map, map_max) };
        let map_count = collect_mmap(&mm, map_slice);
        let mut mm = mm;
        memory::map_free(&mut mm);

        let mut out = Buf {
            base: info_addr as *mut u8,
            cap: info_size,
            off: 0,
            overflow: false,
        };

        let hdr_off = out.alloc(size_of::<Tag>() as u64);
        if !entry.cmdline.is_empty() {
            out.alloc_string(MB2_TAG_CMDLINE, entry.cmdline.as_str());
        }
        out.alloc_string(MB2_TAG_BOOTLOADER, "Platypux-Boot-RS");

        let off = out.alloc(size_of::<BasicMem>() as u64);
        unsafe {
            let mem = out.ptr(off) as *mut BasicMem;
            (*mem).kind = MB2_TAG_BASIC_MEM;
            (*mem).size = size_of::<BasicMem>() as u32;
            (*mem).mem_lower = 640;

            let mut upper = 0u64;
            for i in 0..map_count {
                let e = *map.add(i);
                if e.kind != MB2_MMAP_AVAILABLE {
                    continue;
                }
                let start = e.addr.max(0x10_0000);
                let end = (e.addr + e.len).min(0x1_0000_0000);
                if end > start {
                    upper += end - start;
                }
            }
            (*mem).mem_upper = (upper / 1024) as u32;
        }

        let off = out
            .alloc(size_of::<TagMmap>() as u64 + map_count as u64 * size_of::<MmapEntry>() as u64);
        unsafe {
            let tag = out.ptr(off) as *mut TagMmap;
            (*tag).kind = MB2_TAG_MMAP;
            (*tag).size = (size_of::<TagMmap>() + map_count * size_of::<MmapEntry>()) as u32;
            (*tag).entry_size = size_of::<MmapEntry>() as u32;
            (*tag).entry_version = 0;
            let entries = (tag as *mut u8).add(size_of::<TagMmap>()) as *mut MmapEntry;
            for i in 0..map_count {
                let e = *map.add(i);
                *entries.add(i) = MmapEntry {
                    addr: e.addr,
                    len: e.len,
                    kind: e.kind,
                    zero: 0,
                };
            }
        }

        if fb.valid {
            let off = out.alloc(size_of::<TagFb>() as u64);
            unsafe {
                let t = out.ptr(off) as *mut TagFb;
                core::ptr::write_bytes(t as *mut u8, 0, size_of::<TagFb>());
                (*t).kind = MB2_TAG_FRAMEBUFFER;
                (*t).size = size_of::<TagFb>() as u32;
                (*t).addr = fb.address;
                (*t).pitch = fb.pitch;
                (*t).width = fb.width;
                (*t).height = fb.height;
                (*t).bpp = fb.bpp as u8;
                (*t).fb_type = 1;
                (*t).red_pos = fb.red_shift;
                (*t).red_size = fb.red_size;
                (*t).green_pos = fb.green_shift;
                (*t).green_size = fb.green_size;
                (*t).blue_pos = fb.blue_shift;
                (*t).blue_size = fb.blue_size;
            }
        }

        for i in 0..mods.count {
            let path = mods.path[i];
            let len = path.len() as u64 + 1;
            let off = out.alloc(16 + len);
            unsafe {
                let t = out.ptr(off) as *mut TagModule;
                (*t).kind = MB2_TAG_MODULE;
                (*t).size = ((16 + len + 7) & !7u64) as u32;
                (*t).mod_start = mods.start[i];
                (*t).mod_end = mods.end[i];
                core::ptr::copy_nonoverlapping(path.as_ptr(), (t as *mut u8).add(16), path.len());
                *(t as *mut u8).add(16 + path.len()) = 0;
            }
        }

        if rsdp != 0 {
            let off = out.alloc(size_of::<TagAcpi>() as u64 + rsdp_size as u64);
            unsafe {
                let t = out.ptr(off) as *mut TagAcpi;
                (*t).kind = if rsdp_size > 20 {
                    MB2_TAG_ACPI_NEW
                } else {
                    MB2_TAG_ACPI_OLD
                };
                (*t).size = (size_of::<TagAcpi>() as u64 + rsdp_size as u64) as u32;
                core::ptr::copy_nonoverlapping(
                    rsdp as *const u8,
                    (t as *mut u8).add(size_of::<TagAcpi>()),
                    rsdp_size as usize,
                );
            }
        }

        if img.shnum != 0 {
            let sh_bytes = img.shnum as u64 * img.shentsize as u64;
            let off = out.alloc(size_of::<TagElfSections>() as u64 + sh_bytes);
            unsafe {
                let t = out.ptr(off) as *mut TagElfSections;
                (*t).kind = MB2_TAG_ELF_SECTIONS;
                (*t).size = (size_of::<TagElfSections>() as u64 + sh_bytes) as u32;
                (*t).num = img.shnum;
                (*t).entsize = img.shentsize;
                (*t).shndx = img.shstrndx;
                core::ptr::copy_nonoverlapping(
                    img.file.add(img.shoff as usize),
                    (t as *mut u8).add(size_of::<TagElfSections>()),
                    sh_bytes as usize,
                );
            }
        }

        let off = out.alloc(size_of::<Tag>() as u64);
        unsafe {
            let t = out.ptr(off) as *mut Tag;
            (*t).kind = MB2_TAG_END;
            (*t).size = size_of::<Tag>() as u32;
        }

        unsafe {
            let hdr = out.ptr(hdr_off) as *mut u32;
            *hdr = out.off as u32;
            *hdr.add(1) = 0;
        }

        memory::free_pool(map_buf);
        drop(blob);

        kprint!(
            "Multiboot2 info @ {:#x} ({} bytes), {} modules\n",
            info_addr,
            out.off,
            mods.count
        );
        kprint!("Exiting boot services...\n");

        memory::exit_boot_services();

        let params = crate::arch::x86_64::PmParams {
            entry: img.entry as u32,
            eax: MB2_BOOTLOADER_MAGIC,
            ebx: info_addr as u32,
            stack_top: (stack + 16 * 4096) as u32,
            ..Default::default()
        };
        unsafe { crate::arch::x86_64::arch_enter_32bit(&params) }
    }
}

#[cfg(target_arch = "x86_64")]
pub use imp::boot;

#[cfg(not(target_arch = "x86_64"))]
pub fn boot(_entry: &crate::config::Entry) -> ! {
    crate::fatal!("multiboot2 is only supported on x86_64")
}
