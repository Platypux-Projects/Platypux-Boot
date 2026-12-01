// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 PlatypuxOS contributors
#[allow(unused_assignments)]
#[cfg(target_arch = "x86_64")]
mod imp {
    use crate::config::Entry;
    use crate::efi::{self, fs, gop, memory};
    use crate::proto::require_signature;
    use crate::verify::Kind;
    use crate::{fatal, kprint};

    const LINUX_BOOT_FLAG: u16 = 0xAA55;
    const LINUX_HDR_MAGIC: u32 = 0x5372_6448;
    const LINUX_LOADED_HIGH: u8 = 0x01;
    const LINUX_QUIET: u8 = 0x20;
    const LINUX_CAN_USE_HEAP: u8 = 0x80;
    const LINUX_HEAP_END_OFFSET: u16 = 0x8E00;

    const BP_ACPI_RSDP: usize = 0x070;
    const BP_ALT_MEM_K: usize = 0x1E0;
    const BP_E820_ENTRIES: usize = 0x1E8;
    const BP_HDR: usize = 0x1F1;
    const BP_E820_TABLE: usize = 0x2D0;
    const BP_E820_MAX: usize = 128;

    const SI_VIDEO_TYPE: usize = 0x00F;
    const SI_LFB_WIDTH: usize = 0x012;
    const SI_LFB_HEIGHT: usize = 0x014;
    const SI_LFB_DEPTH: usize = 0x016;
    const SI_LFB_BASE: usize = 0x018;
    const SI_LFB_SIZE: usize = 0x01C;
    const SI_LFB_LINELENGTH: usize = 0x024;
    const SI_RED_SIZE: usize = 0x026;
    const SI_RED_POS: usize = 0x027;
    const SI_GREEN_SIZE: usize = 0x028;
    const SI_GREEN_POS: usize = 0x029;
    const SI_BLUE_SIZE: usize = 0x02A;
    const SI_BLUE_POS: usize = 0x02B;
    const SI_RSVD_SIZE: usize = 0x02C;
    const SI_RSVD_POS: usize = 0x02D;
    const SI_CAPABILITIES: usize = 0x036;
    const SI_EXT_LFB_BASE: usize = 0x03A;
    const VIDEO_TYPE_EFI: u8 = 0x70;
    const VIDEO_CAPABILITY_64BIT_BASE: u32 = 0x02;

    const HDR_SETUP_SECTS: usize = 0x1F1;
    const HDR_BOOT_FLAG: usize = 0x1FE;
    const HDR_VERSION: usize = 0x206;
    const HDR_TYPE_OF_LOADER: usize = 0x210;
    const HDR_LOADFLAGS: usize = 0x211;
    const HDR_CODE32_START: usize = 0x214;
    const HDR_RAMDISK_IMAGE: usize = 0x218;
    const HDR_RAMDISK_SIZE: usize = 0x21C;
    const HDR_HEAP_END_PTR: usize = 0x224;
    const HDR_CMD_LINE_PTR: usize = 0x228;
    const HDR_INITRD_MAX: usize = 0x22C;
    const HDR_KERNEL_ALIGN: usize = 0x230;
    const HDR_RELOCATABLE: usize = 0x234;
    const HDR_PREF_ADDRESS: usize = 0x258;
    const HDR_INIT_SIZE: usize = 0x260;

    const FOUR_GIB: u64 = 0xFFFF_FFFF;

    unsafe fn rd8(p: *const u8) -> u8 {
        *p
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
    unsafe fn wr8(p: *mut u8, v: u8) {
        *p = v;
    }
    unsafe fn wr16(p: *mut u8, v: u16) {
        for (i, b) in v.to_le_bytes().iter().enumerate() {
            *p.add(i) = *b;
        }
    }
    unsafe fn wr32(p: *mut u8, v: u32) {
        for (i, b) in v.to_le_bytes().iter().enumerate() {
            *p.add(i) = *b;
        }
    }
    unsafe fn wr64(p: *mut u8, v: u64) {
        for (i, b) in v.to_le_bytes().iter().enumerate() {
            *p.add(i) = *b;
        }
    }

    fn e820_type(efi_type: u32) -> u32 {
        match efi_type {
            efi::EFI_CONVENTIONAL_MEMORY
            | efi::EFI_BOOT_SERVICES_CODE
            | efi::EFI_BOOT_SERVICES_DATA => 1,
            efi::EFI_ACPI_RECLAIM_MEMORY => 3,
            efi::EFI_ACPI_MEMORY_NVS => 4,
            efi::EFI_UNUSABLE_MEMORY => 5,
            _ => 2,
        }
    }

    fn build_e820(bp: *mut u8) {
        let Some(mm) = memory::map_get() else {
            fatal!("cannot get memory map for e820");
        };

        let mut count = 0usize;
        for d in mm.iter() {
            if count >= BP_E820_MAX {
                break;
            }
            if d.number_of_pages == 0 {
                continue;
            }
            unsafe {
                let e = bp.add(BP_E820_TABLE + count * 24);
                wr64(e, d.physical_start);
                wr64(e.add(8), d.number_of_pages * 4096);
                wr32(e.add(16), e820_type(d.kind));
            }
            count += 1;
        }
        unsafe {
            wr8(bp.add(BP_E820_ENTRIES), count as u8);
        }
        let mut mm = mm;
        memory::map_free(&mut mm);
    }

    fn fill_efi_framebuffer(bp: *mut u8) {
        let fb = gop::fb();
        if !fb.valid {
            return;
        }

        unsafe {
            wr8(bp.add(SI_VIDEO_TYPE), VIDEO_TYPE_EFI);
            wr16(bp.add(SI_LFB_WIDTH), fb.width as u16);
            wr16(bp.add(SI_LFB_HEIGHT), fb.height as u16);
            wr16(bp.add(SI_LFB_DEPTH), fb.bpp);
            wr32(bp.add(SI_LFB_BASE), fb.address as u32);
            wr32(bp.add(SI_LFB_SIZE), fb.size as u32);
            if fb.address >> 32 != 0 {
                wr32(bp.add(SI_EXT_LFB_BASE), (fb.address >> 32) as u32);
                wr32(bp.add(SI_CAPABILITIES), VIDEO_CAPABILITY_64BIT_BASE);
            }
            wr16(bp.add(SI_LFB_LINELENGTH), fb.pitch as u16);
            wr8(bp.add(SI_RED_SIZE), fb.red_size);
            wr8(bp.add(SI_RED_POS), fb.red_shift);
            wr8(bp.add(SI_GREEN_SIZE), fb.green_size);
            wr8(bp.add(SI_GREEN_POS), fb.green_shift);
            wr8(bp.add(SI_BLUE_SIZE), fb.blue_size);
            wr8(bp.add(SI_BLUE_POS), fb.blue_shift);
            if fb.model == 0 || fb.model == 1 {
                wr8(bp.add(SI_RSVD_SIZE), 8);
                wr8(bp.add(SI_RSVD_POS), 24);
            }
        }
    }

    fn load_initrd(entry: &Entry, bp: *mut u8) {
        require_signature(entry.initrd.as_str(), Kind::Image);
        let Some(size) = fs::size(entry.initrd.as_str()) else {
            fatal!("cannot stat initrd: {}", entry.initrd.as_str());
        };

        let version = unsafe { rd16(bp.add(HDR_VERSION)) };
        let mut max = FOUR_GIB;
        if version >= 0x202 {
            let m = unsafe { rd32(bp.add(HDR_INITRD_MAX)) };
            if m != 0 {
                max = m as u64;
            }
        }

        let pages = size.div_ceil(4096).max(1);
        let Some(addr) = memory::alloc_pages_below(max, pages) else {
            fatal!("cannot allocate initrd below {:#x}", max);
        };
        if size != 0 {
            let Some(got) = fs::load(
                entry.initrd.as_str(),
                addr as *mut u8,
                (pages * 4096) as usize,
            ) else {
                fatal!("cannot load initrd: {}", entry.initrd.as_str());
            };
            if got != size {
                fatal!("cannot load initrd: {}", entry.initrd.as_str());
            }
        }
        unsafe {
            wr32(bp.add(HDR_RAMDISK_IMAGE), addr as u32);
            wr32(bp.add(HDR_RAMDISK_SIZE), size as u32);
        }
        kprint!("Initrd: {:#x} ({} bytes)\n", addr, size);
    }

    pub fn boot(entry: &Entry) -> ! {
        if entry.kernel.is_empty() {
            fatal!("linux entry has no kernel path");
        }

        require_signature(entry.kernel.as_str(), Kind::Image);
        kprint!("Loading Linux kernel: {}\n", entry.kernel.as_str());

        let Some(blob) = fs::load_alloc(entry.kernel.as_str()) else {
            fatal!("cannot read kernel: {}", entry.kernel.as_str());
        };
        let f = blob.ptr as *const u8;
        let fsize = blob.len;

        unsafe {
            if fsize < 0x206 || rd32(f.add(0x202)) != LINUX_HDR_MAGIC {
                fatal!("not a bzImage: {}", entry.kernel.as_str());
            }

            let mut setup_sects = rd8(f.add(HDR_SETUP_SECTS));
            if setup_sects == 0 {
                setup_sects = 4;
            }
            let rm_size = (setup_sects as u64 + 1) * 512;
            if rm_size >= fsize {
                fatal!("bzImage is too small");
            }

            let version = rd16(f.add(HDR_VERSION));
            if version < 0x202 {
                fatal!("Linux boot protocol {:#x} is too old", version);
            }
            if rd8(f.add(HDR_LOADFLAGS)) & LINUX_LOADED_HIGH == 0 {
                fatal!("bzImage is not a loaded-high kernel");
            }
            if rd16(f.add(HDR_BOOT_FLAG)) != LINUX_BOOT_FLAG {
                fatal!("bzImage boot flag is invalid");
            }

            let mut bp_addr = 0x90000u64;
            let bp_addr = match memory::alloc_pages_at(bp_addr, 1) {
                Some(a) => a,
                None => {
                    bp_addr = 0;
                    match memory::alloc_pages_below(0x9F000, 1) {
                        Some(a) => a,
                        None => fatal!("cannot allocate boot_params"),
                    }
                }
            };
            memory::zero(bp_addr, 4096);
            let bp = bp_addr as *mut u8;

            let mut hdr_end = 0x202usize + rd8(f.add(0x201)) as usize;
            if hdr_end > 0x290 {
                hdr_end = 0x290;
            }
            if hdr_end <= BP_HDR {
                fatal!("invalid setup header length");
            }
            core::ptr::copy_nonoverlapping(f.add(BP_HDR), bp.add(BP_HDR), hdr_end - BP_HDR);

            let data_size = (fsize - rm_size) as u32;
            let init_size = if version >= 0x20A {
                rd32(f.add(HDR_INIT_SIZE))
            } else {
                0
            };
            let alloc_size = (data_size as u64).max(init_size as u64);

            let relocatable = version >= 0x205 && rd8(f.add(HDR_RELOCATABLE)) != 0;
            let mut align = 0x1000u64;
            if relocatable {
                let ka = rd32(f.add(HDR_KERNEL_ALIGN));
                if ka != 0 {
                    align = ka as u64;
                }
            }
            align = align.max(0x1000);

            let mut pref = 0x10_0000u64;
            if version >= 0x20A && relocatable {
                let pa = rd64(f.add(HDR_PREF_ADDRESS));
                if pa >= 0x10_0000 {
                    pref = pa;
                }
            }

            let mut addr = (pref + align - 1) & !(align - 1);
            let pages = alloc_size.div_ceil(4096);
            loop {
                if addr + alloc_size > 0x1_0000_0000 {
                    fatal!("kernel does not fit below 4GiB");
                }
                if memory::alloc_pages_at(addr, pages).is_some() {
                    break;
                }
                if !relocatable {
                    fatal!("cannot load kernel at {:#x}", addr);
                }
                addr += align;
            }
            core::ptr::copy_nonoverlapping(
                f.add(rm_size as usize),
                addr as *mut u8,
                data_size as usize,
            );
            kprint!(
                "Kernel: {:#x} (init_size {:#x}), protocol {:#x}\n",
                addr,
                alloc_size,
                version
            );

            wr32(bp.add(HDR_CODE32_START), addr as u32);
            wr8(bp.add(HDR_TYPE_OF_LOADER), 0xFF);
            let mut nlf = rd8(bp.add(HDR_LOADFLAGS));
            nlf |= LINUX_CAN_USE_HEAP;
            nlf &= !LINUX_QUIET;
            wr8(bp.add(HDR_LOADFLAGS), nlf);
            wr16(bp.add(HDR_HEAP_END_PTR), LINUX_HEAP_END_OFFSET);
            wr16(bp.add(HDR_BOOT_FLAG), 0);
            wr16(bp.add(0x1FA), 0xFFFF);
            wr32(bp.add(BP_ALT_MEM_K), 32 * 1024);

            if !entry.cmdline.is_empty() {
                let text = entry.cmdline.as_str();
                let len = text.len() + 1;
                let cpages = (len as u64).div_ceil(4096);
                let Some(cl) = memory::alloc_pages_below(FOUR_GIB, cpages) else {
                    fatal!("cannot allocate kernel command line");
                };
                core::ptr::copy_nonoverlapping(text.as_ptr(), cl as *mut u8, len);
                wr32(bp.add(HDR_CMD_LINE_PTR), cl as u32);
                kprint!("Cmdline: {}\n", text);
            }

            if !entry.initrd.is_empty() {
                load_initrd(entry, bp);
            }

            let rsdp = efi::tables::rsdp();
            if rsdp != 0 {
                wr64(bp.add(BP_ACPI_RSDP), rsdp);
            }

            fill_efi_framebuffer(bp);

            drop(blob);

            let Some(stack) = memory::alloc_pages_below(FOUR_GIB, 16) else {
                fatal!("cannot allocate 32-bit stack below 4GiB");
            };

            // e820 要等交接栈也分配完再写：这张表是内核判断"哪些页能拿"的依据，
            // 早一步取快照，栈就会被标成 available，内核一初始化就能把它覆盖掉。
            build_e820(bp);

            kprint!("Exiting boot services...\n");
            memory::exit_boot_services();

            let params = crate::arch::x86_64::PmParams {
                entry: addr as u32,
                esi: bp_addr as u32,
                stack_top: (stack + 16 * 4096) as u32,
                ..Default::default()
            };
            crate::arch::x86_64::arch_enter_32bit(&params)
        }
    }
}

#[cfg(target_arch = "riscv64")]
mod imp {
    use crate::config::Entry;
    use crate::efi::{fs, memory};
    use crate::gop;
    use crate::proto::require_signature;
    use crate::verify::Kind;
    use crate::{fatal, kprint};
    use core::ffi::CStr;

    const RV_IMAGE_MAGIC: u64 = 0x0056_4353_4952;

    const FDT_MAGIC: u32 = 0xD00D_FEED;
    const FDT_BEGIN_NODE: u32 = 1;
    const FDT_END_NODE: u32 = 2;
    const FDT_PROP: u32 = 3;
    const FDT_NOP: u32 = 4;
    const FDT_END: u32 = 9;

    unsafe fn be32(p: *const u8) -> u32 {
        u32::from_be_bytes([*p, *p.add(1), *p.add(2), *p.add(3)])
    }
    unsafe fn be64(p: *const u8) -> u64 {
        ((be32(p) as u64) << 32) | be32(p.add(4)) as u64
    }
    unsafe fn le32(p: *const u8) -> u32 {
        u32::from_le_bytes([*p, *p.add(1), *p.add(2), *p.add(3)])
    }
    unsafe fn le64(p: *const u8) -> u64 {
        let mut b = [0u8; 8];
        for (i, byte) in b.iter_mut().enumerate() {
            *byte = *p.add(i);
        }
        u64::from_le_bytes(b)
    }
    unsafe fn put_be32(p: *mut u8, v: u32) {
        for (i, b) in v.to_be_bytes().iter().enumerate() {
            *p.add(i) = *b;
        }
    }

    fn cstr_len(p: *const u8) -> usize {
        let mut n = 0;
        unsafe {
            while *p.add(n) != 0 {
                n += 1;
            }
        }
        n
    }

    fn cstr_eq(a: *const u8, b: &str) -> bool {
        let bb = b.as_bytes();
        unsafe {
            for (i, v) in bb.iter().enumerate() {
                if *a.add(i) != *v {
                    return false;
                }
            }
            *a.add(bb.len()) == 0
        }
    }

    struct Builder {
        st: *mut u8,
        st_len: u32,
        st_cap: u32,
        strtab: *mut u8,
        str_len: u32,
        str_cap: u32,
        depth: i32,
        chosen_depth: i32,
        seen_chosen: bool,
        cmdline: *const u8,
        fb: Option<gop::Fb>,
        have_initrd: bool,
        initrd_start: u64,
        initrd_end: u64,
    }

    impl Builder {
        fn emit(&mut self, data: *const u8, len: u32) {
            if len == 0 || self.st_len + len > self.st_cap {
                return;
            }
            unsafe {
                core::ptr::copy_nonoverlapping(
                    data,
                    self.st.add(self.st_len as usize),
                    len as usize,
                );
            }
            self.st_len += len;
        }

        fn tok(&mut self, t: u32) {
            let mut buf = [0u8; 4];
            for (i, b) in t.to_be_bytes().iter().enumerate() {
                buf[i] = *b;
            }
            self.emit(buf.as_ptr(), 4);
        }

        fn begin(&mut self, name: &CStr) {
            self.tok(FDT_BEGIN_NODE);
            let bytes = name.to_bytes_with_nul();
            let n = bytes.len() as u32;
            self.emit(bytes.as_ptr(), n);
            let pad = (4 - (n & 3)) & 3;
            let zeros = [0u8; 4];
            self.emit(zeros.as_ptr(), pad);
        }

        fn store_string(&mut self, name: &CStr) -> u32 {
            let bytes = name.to_bytes_with_nul();
            let n = bytes.len() as u32;
            if self.str_len + n > self.str_cap {
                return u32::MAX;
            }
            let off = self.str_len;
            unsafe {
                core::ptr::copy_nonoverlapping(
                    bytes.as_ptr(),
                    self.strtab.add(self.str_len as usize),
                    bytes.len(),
                );
            }
            self.str_len += n;
            off
        }

        fn prop(&mut self, name: &CStr, data: *const u8, len: u32) {
            let noff = self.store_string(name);
            if noff == u32::MAX {
                return;
            }
            let mut h = [0u8; 12];
            for (i, b) in FDT_PROP.to_be_bytes().iter().enumerate() {
                h[i] = *b;
            }
            for (i, b) in len.to_be_bytes().iter().enumerate() {
                h[4 + i] = *b;
            }
            for (i, b) in noff.to_be_bytes().iter().enumerate() {
                h[8 + i] = *b;
            }
            self.emit(h.as_ptr(), 12);
            self.emit(data, len);
            let zeros = [0u8; 4];
            self.emit(zeros.as_ptr(), (4 - (len & 3)) & 3);
        }

        fn prop_str(&mut self, name: &CStr, value: &str) {
            let mut buf = [0u8; 32];
            let n = value.len().min(buf.len() - 1);
            buf[..n].copy_from_slice(&value.as_bytes()[..n]);
            self.prop(name, buf.as_ptr(), n as u32 + 1);
        }

        fn prop_be32(&mut self, name: &CStr, v: u32) {
            let mut buf = [0u8; 4];
            for (i, b) in v.to_be_bytes().iter().enumerate() {
                buf[i] = *b;
            }
            self.prop(name, buf.as_ptr(), 4);
        }

        fn prop_be64x2(&mut self, name: &CStr, a: u64, b: u64) {
            let mut buf = [0u8; 16];
            for (i, x) in a.to_be_bytes().iter().enumerate() {
                buf[i] = *x;
            }
            for (i, x) in b.to_be_bytes().iter().enumerate() {
                buf[8 + i] = *x;
            }
            self.prop(name, buf.as_ptr(), 16);
        }

        fn chosen_props(&mut self) {
            if !self.cmdline.is_null() && unsafe { *self.cmdline } != 0 {
                let len = cstr_len(self.cmdline) as u32 + 1;
                self.prop(c"bootargs", self.cmdline, len);
            }
            if self.have_initrd {
                let mut v = [0u8; 8];
                for (i, b) in self.initrd_start.to_be_bytes().iter().enumerate() {
                    v[i] = *b;
                }
                self.prop(c"linux,initrd-start", v.as_ptr(), 8);
                let mut v = [0u8; 8];
                for (i, b) in self.initrd_end.to_be_bytes().iter().enumerate() {
                    v[i] = *b;
                }
                self.prop(c"linux,initrd-end", v.as_ptr(), 8);
            }

            let Some(fb) = self.fb else {
                return;
            };

            let mut name = [0u8; 40];
            let n = fmt_hex(&mut name, "framebuffer@", fb.address);

            self.prop_be32(c"#address-cells", 2);
            self.prop_be32(c"#size-cells", 2);
            self.prop(c"ranges", core::ptr::null(), 0);

            unsafe {
                *name.get_unchecked_mut(n) = 0;
            }
            self.begin(unsafe { CStr::from_ptr(name.as_ptr().cast()) });
            self.prop_str(c"compatible", "simple-framebuffer");
            self.prop_be64x2(c"reg", fb.address, fb.size);
            self.prop_be32(c"width", fb.width);
            self.prop_be32(c"height", fb.height);
            self.prop_be32(c"stride", fb.pitch);
            let format = fb_format(&fb);
            self.prop_str(c"format", format);
            self.tok(FDT_END_NODE);
        }
    }

    fn fmt_hex(buf: &mut [u8; 40], prefix: &str, value: u64) -> usize {
        let mut n = 0;
        for b in prefix.bytes() {
            buf[n] = b;
            n += 1;
        }
        let mut started = false;
        for i in (0..16).rev() {
            let d = ((value >> (i * 4)) & 0xF) as u8;
            if d != 0 {
                started = true;
            }
            if started || i == 0 {
                buf[n] = if d < 10 { b'0' + d } else { b'a' + d - 10 };
                n += 1;
            }
        }
        n
    }

    fn fb_format(fb: &gop::Fb) -> &'static str {
        if fb.bpp != 32 {
            return "a8r8g8b8";
        }
        if fb.red_size == 8 && fb.green_size == 8 && fb.blue_size == 8 && fb.green_shift == 8 {
            if fb.red_shift == 16 && fb.blue_shift == 0 {
                return "x8r8g8b8";
            }
            if fb.red_shift == 0 && fb.blue_shift == 16 {
                return "x8b8g8r8";
            }
        }
        if fb.red_size == 10
            && fb.green_size == 10
            && fb.blue_size == 10
            && fb.red_shift == 20
            && fb.green_shift == 10
            && fb.blue_shift == 0
        {
            return "x2r10g10b10";
        }
        "a8r8g8b8"
    }

    fn fdt_walk(b: &mut Builder, st: *const u8, st_size: u32, strtab: *const u8) -> bool {
        let mut pos = 0u32;
        while pos + 4 <= st_size {
            let tok = unsafe { be32(st.add(pos as usize)) };
            pos += 4;

            match tok {
                FDT_BEGIN_NODE => {
                    let name = unsafe { st.add(pos as usize) };
                    let n = cstr_len(name) as u32;
                    if pos + n + 1 > st_size {
                        return false;
                    }
                    b.depth += 1;
                    if b.depth == 1 && cstr_eq(name, "chosen") {
                        b.chosen_depth = b.depth;
                        b.seen_chosen = true;
                    }
                    b.begin(unsafe { CStr::from_ptr(name.cast()) });
                    pos += (n + 1 + 3) & !3u32;
                }
                FDT_PROP => {
                    if pos + 8 > st_size {
                        return false;
                    }
                    let len = unsafe { be32(st.add(pos as usize)) };
                    let noff = unsafe { be32(st.add(pos as usize + 4)) };
                    pos += 8;
                    let padded = (len + 3) & !3u32;
                    if pos + padded > st_size {
                        return false;
                    }
                    let pn = unsafe { strtab.add(noff as usize) };
                    let in_chosen = b.chosen_depth != 0 && b.depth == b.chosen_depth;
                    let skip = in_chosen
                        && (cstr_eq(pn, "bootargs")
                            || cstr_eq(pn, "linux,initrd-start")
                            || cstr_eq(pn, "linux,initrd-end")
                            || (b.fb.is_some()
                                && (cstr_eq(pn, "#address-cells")
                                    || cstr_eq(pn, "#size-cells")
                                    || cstr_eq(pn, "ranges"))));
                    if !skip {
                        b.prop(
                            unsafe { CStr::from_ptr(pn.cast()) },
                            unsafe { st.add(pos as usize) },
                            len,
                        );
                    }
                    pos += padded;
                }
                FDT_END_NODE => {
                    if b.chosen_depth != 0 && b.depth == b.chosen_depth {
                        b.chosen_props();
                        b.chosen_depth = 0;
                    } else if b.depth == 1 && !b.seen_chosen {
                        b.begin(c"chosen");
                        b.chosen_props();
                        b.tok(FDT_END_NODE);
                        b.seen_chosen = true;
                    }
                    b.tok(FDT_END_NODE);
                    b.depth -= 1;
                }
                FDT_NOP => {}
                FDT_END => {
                    b.tok(FDT_END);
                    return true;
                }
                _ => return false,
            }
        }
        false
    }

    fn fdt_rebuild(
        orig_addr: u64,
        cmdline: *const u8,
        have_initrd: bool,
        initrd_start: u64,
        initrd_end: u64,
    ) -> u64 {
        let orig = orig_addr as *const u8;
        if orig_addr == 0 {
            fatal!("invalid device tree blob");
        }
        unsafe {
            if be32(orig) != FDT_MAGIC {
                fatal!("invalid device tree blob");
            }

            let totalsize = be32(orig.add(4));
            let off_struct = be32(orig.add(8)) as usize;
            let off_strings = be32(orig.add(12)) as usize;
            let off_rsv = be32(orig.add(16)) as usize;
            let ver = be32(orig.add(20));
            let boot_cpu = be32(orig.add(28));
            let size_strings = be32(orig.add(32));
            let size_struct = be32(orig.add(36));

            if totalsize < 40
                || off_struct >= totalsize as usize
                || off_strings >= totalsize as usize
                || off_rsv >= totalsize as usize
                || size_struct as usize > totalsize as usize - off_struct
                || size_strings as usize > totalsize as usize - off_strings
            {
                fatal!("device tree header is corrupt");
            }

            let st_cap = size_struct as u64 + 4096;
            let str_cap = size_strings as u64 + 4096;
            let Some(st_buf) = memory::alloc_pool(st_cap as usize) else {
                fatal!("cannot allocate device tree buffers");
            };
            let Some(str_buf) = memory::alloc_pool(str_cap as usize) else {
                fatal!("cannot allocate device tree buffers");
            };

            let mut b = Builder {
                st: st_buf,
                st_len: 0,
                st_cap: st_cap as u32,
                strtab: str_buf,
                str_len: 0,
                str_cap: str_cap as u32,
                depth: 0,
                chosen_depth: 0,
                seen_chosen: false,
                cmdline,
                fb: None,
                have_initrd,
                initrd_start,
                initrd_end,
            };

            let gfb = gop::fb();
            if gfb.valid {
                b.fb = Some(gfb);
            }

            if !fdt_walk(
                &mut b,
                orig.add(off_struct),
                size_struct,
                orig.add(off_strings),
            ) {
                fatal!("cannot rebuild device tree");
            }

            let mut rsv_size = 0usize;
            let mut p = off_rsv;
            while p + 16 <= totalsize as usize {
                let a = be64(orig.add(p));
                let s = be64(orig.add(p + 8));
                rsv_size += 16;
                if a == 0 && s == 0 {
                    break;
                }
                p += 16;
            }
            if rsv_size == 0 {
                rsv_size = 16;
            }

            let out_rsv = (40 + 7) & !7usize;
            let out_struct = (out_rsv + rsv_size + 7) & !7usize;
            let out_strings = (out_struct + b.st_len as usize + 7) & !7usize;
            let total = out_strings + b.str_len as usize;

            let pages = (total as u64).div_ceil(4096);
            let Some(out_addr) = memory::alloc_pages(pages) else {
                fatal!("cannot allocate device tree blob");
            };
            memory::zero(out_addr, pages * 4096);
            let out = out_addr as *mut u8;

            put_be32(out, FDT_MAGIC);
            put_be32(out.add(4), total as u32);
            put_be32(out.add(8), out_struct as u32);
            put_be32(out.add(12), out_strings as u32);
            put_be32(out.add(16), out_rsv as u32);
            put_be32(out.add(20), ver);
            put_be32(out.add(24), 16);
            put_be32(out.add(28), boot_cpu);
            put_be32(out.add(32), b.str_len);
            put_be32(out.add(36), b.st_len);

            core::ptr::copy_nonoverlapping(orig.add(off_rsv), out.add(out_rsv), rsv_size);
            core::ptr::copy_nonoverlapping(b.st, out.add(out_struct), b.st_len as usize);
            core::ptr::copy_nonoverlapping(b.strtab, out.add(out_strings), b.str_len as usize);

            memory::free_pool(st_buf);
            memory::free_pool(str_buf);
            out_addr
        }
    }

    pub fn boot(entry: &Entry) -> ! {
        if entry.kernel.is_empty() {
            fatal!("linux entry has no kernel path");
        }

        require_signature(entry.kernel.as_str(), Kind::Image);
        kprint!("Loading Linux Image: {}\n", entry.kernel.as_str());

        let Some(blob) = fs::load_alloc(entry.kernel.as_str()) else {
            fatal!("cannot read kernel: {}", entry.kernel.as_str());
        };
        let f = blob.ptr as *const u8;
        let fsize = blob.len;

        unsafe {
            if fsize < 64 || le64(f.add(0x30)) != RV_IMAGE_MAGIC {
                fatal!("not a RISC-V Linux Image: {}", entry.kernel.as_str());
            }

            let mut image_size = le64(f.add(0x10));
            if image_size == 0 || image_size > fsize {
                image_size = fsize;
            }

            let pages = (image_size + 0x1F_FFFF).div_ceil(4096);
            let Some(base) = memory::alloc_pages(pages) else {
                fatal!("cannot allocate memory for kernel");
            };
            let load = (base + 0x1F_FFFF) & !0x1F_FFFFu64;
            core::ptr::copy_nonoverlapping(f, load as *mut u8, image_size as usize);
            kprint!(
                "Image: {:#x} ({} bytes), version {}\n",
                load,
                image_size,
                le32(f.add(0x20))
            );
            drop(blob);

            let mut dtb = crate::efi::tables::dtb();
            if dtb != 0 {
                kprint!("Device tree: UEFI DTB @ {:#x}\n", dtb);
            } else if entry.fdt_count > 0 {
                let path = entry.fdt[0].as_str();
                require_signature(path, Kind::Image);
                let Some(fbuf) = fs::load_alloc(path) else {
                    fatal!("cannot read device tree: {}", path);
                };
                let dpages = fbuf.len.div_ceil(4096);
                let Some(daddr) = memory::alloc_pages(dpages) else {
                    fatal!("cannot allocate device tree");
                };
                core::ptr::copy_nonoverlapping(fbuf.ptr, daddr as *mut u8, fbuf.len as usize);
                drop(fbuf);
                dtb = daddr;
                kprint!("Device tree: {}\n", path);
            }
            if dtb == 0 {
                fatal!("no device tree available for Linux");
            }

            let mut initrd_start = 0u64;
            let mut initrd_size = 0u64;
            if !entry.initrd.is_empty() {
                require_signature(entry.initrd.as_str(), Kind::Image);
                let Some(size) = fs::size(entry.initrd.as_str()) else {
                    fatal!("cannot stat initrd: {}", entry.initrd.as_str());
                };
                initrd_size = size;
                let ipages = size.div_ceil(4096).max(1);
                let Some(start) = memory::alloc_pages(ipages) else {
                    fatal!("cannot allocate initrd");
                };
                if size != 0 {
                    let Some(got) = fs::load(
                        entry.initrd.as_str(),
                        start as *mut u8,
                        (ipages * 4096) as usize,
                    ) else {
                        fatal!("cannot load initrd: {}", entry.initrd.as_str());
                    };
                    if got != size {
                        fatal!("cannot load initrd: {}", entry.initrd.as_str());
                    }
                }
                initrd_start = start;
                kprint!("Initrd: {:#x} ({} bytes)\n", initrd_start, initrd_size);
            }

            let new_dtb = fdt_rebuild(
                dtb,
                entry.cmdline.as_ptr(),
                initrd_size != 0,
                initrd_start,
                initrd_start + initrd_size,
            );
            kprint!("Device tree @ {:#x}\n", new_dtb);

            let Some(stack) = memory::alloc_pages(16) else {
                fatal!("cannot allocate kernel stack");
            };
            let hartid = crate::arch::boot_hartid();

            kprint!("Exiting boot services...\n");
            memory::exit_boot_services();

            crate::arch::riscv64::jump_linux(load, hartid, new_dtb, stack + 16 * 4096)
        }
    }
}

pub use imp::boot;
