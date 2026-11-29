// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 PlatypuxOS contributors
use crate::efi::{memory, tables};
use crate::elf::Image;
use crate::gop;
use crate::pb::PB_HHDM_BASE;
use crate::{fatal, kprint};

const RV_V: u64 = 1 << 0;
const RV_R: u64 = 1 << 1;
const RV_W: u64 = 1 << 2;
const RV_X: u64 = 1 << 3;
const RV_A: u64 = 1 << 6;
const RV_D: u64 = 1 << 7;
const RV_PPN_MASK: u64 = (1 << 44) - 1;
const RV_LEAF: u64 = RV_R | RV_W | RV_X;

extern "C" {
    static _start: u8;
    static pe_text_rva: u8;
    static pe_text_rawsize: u8;
    static pe_rodata_rva: u8;
    static pe_rodata_rawsize: u8;
    static pe_data_rva: u8;
    static pe_data_vsize: u8;

    fn riscv_zkr_probe_trap();
}

#[no_mangle]
#[allow(non_upper_case_globals)]
pub static mut zkr_trap_flag: u64 = 0;

type Table = *mut u64;

fn trap_flag() -> *mut u64 {
    core::ptr::addr_of_mut!(zkr_trap_flag)
}

fn loader_bias() -> u64 {
    core::ptr::addr_of!(_start) as u64 - 0x1000
}

fn alloc_table() -> Option<Table> {
    let pa = memory::alloc_pages(1)?;
    memory::zero(pa, 4096);
    Some(pa as Table)
}

fn rv_next(tbl: Table, idx: usize) -> Option<Table> {
    unsafe {
        if *tbl.add(idx) & RV_V == 0 {
            let t = alloc_table()?;
            *tbl.add(idx) = ((t as u64 >> 12) & RV_PPN_MASK) << 10 | RV_V;
        }
        let ppn = (*tbl.add(idx) >> 10) & RV_PPN_MASK;
        Some((ppn << 12) as Table)
    }
}

fn rv_split(pd: Table, idx: usize) -> bool {
    unsafe {
        let e = *pd.add(idx);
        if e & RV_V == 0 || e & RV_LEAF == 0 {
            return true;
        }
        let pa = ((e >> 10) & RV_PPN_MASK) << 12;
        let flags = e & 0x3FF;
        let Some(pt) = alloc_table() else {
            return false;
        };
        for i in 0..512 {
            *pt.add(i) = (((pa + i as u64 * 4096) >> 12) & RV_PPN_MASK) << 10 | flags;
        }
        *pd.add(idx) = ((pt as u64 >> 12) & RV_PPN_MASK) << 10 | RV_V;
        true
    }
}

fn rv_map4k(root: Table, top: i32, va: u64, pa: u64, flags: u64) -> bool {
    let mut tbl = root;
    let mut sh = top;
    while sh > 21 {
        let Some(next) = rv_next(tbl, ((va >> sh) & 511) as usize) else {
            return false;
        };
        tbl = next;
        sh -= 9;
    }
    let idx = ((va >> 21) & 511) as usize;
    if !rv_split(tbl, idx) {
        return false;
    }
    let Some(pt) = rv_next(tbl, idx) else {
        return false;
    };
    unsafe {
        *pt.add(((va >> 12) & 511) as usize) = (((pa >> 12) & RV_PPN_MASK) << 10) | flags;
    }
    true
}

fn rv_map2m(root: Table, top: i32, va: u64, pa: u64, flags: u64) -> bool {
    let mut tbl = root;
    let mut sh = top;
    while sh > 21 {
        let Some(next) = rv_next(tbl, ((va >> sh) & 511) as usize) else {
            return false;
        };
        tbl = next;
        sh -= 9;
    }
    unsafe {
        *tbl.add(((va >> 21) & 511) as usize) = (((pa >> 12) & RV_PPN_MASK) << 10) | flags;
    }
    true
}

fn rv_canonical(va: u64, bits: u8) -> bool {
    let hi = va >> (bits - 1);
    let max = (1u64 << (65 - bits)) - 1;
    hi == 0 || hi == max
}

fn rv_map_loader(root: Table, top: i32) -> bool {
    let bias = loader_bias();
    let text = bias + core::ptr::addr_of!(pe_text_rva) as u64;
    let text_sz = core::ptr::addr_of!(pe_text_rawsize) as u64;
    let ro = bias + core::ptr::addr_of!(pe_rodata_rva) as u64;
    let ro_sz = core::ptr::addr_of!(pe_rodata_rawsize) as u64;
    let data = bias + core::ptr::addr_of!(pe_data_rva) as u64;
    let data_sz = core::ptr::addr_of!(pe_data_vsize) as u64;

    let mut a = text;
    while a < text + text_sz {
        if !rv_map4k(root, top, a, a, RV_V | RV_R | RV_X | RV_A | RV_D) {
            return false;
        }
        a += 4096;
    }
    let mut a = ro;
    while a < ro + ro_sz {
        if !rv_map4k(root, top, a, a, RV_V | RV_R | RV_A | RV_D) {
            return false;
        }
        a += 4096;
    }
    let mut a = data;
    while a < data + data_sz {
        if !rv_map4k(root, top, a, a, RV_V | RV_W | RV_A | RV_D) {
            return false;
        }
        a += 4096;
    }
    true
}

fn rv_build_identity(bits: u8) -> Option<u64> {
    let top = bits as i32 - 9;
    let root_pa = memory::alloc_pages(1)?;
    memory::zero(root_pa, 4096);
    let root = root_pa as Table;

    let mm = memory::map_get()?;
    let mut max_end = 0u64;
    for d in mm.iter() {
        if d.number_of_pages == 0 {
            continue;
        }
        max_end = max_end.max(d.physical_start + d.number_of_pages * 4096);
    }
    let mut mm = mm;
    memory::map_free(&mut mm);

    let fb = gop::fb();
    if fb.valid && fb.size != 0 {
        max_end = max_end.max(fb.address + fb.size);
    }

    let limit = 1u64 << (bits - 1);
    max_end = max_end.min(limit);

    let mut a = 0u64;
    while a < max_end {
        if !rv_map2m(root, top, a, a, RV_V | RV_R | RV_W | RV_A | RV_D) {
            return None;
        }
        a += 0x20_0000;
    }

    if PB_HHDM_BASE != 0 && max_end != 0 {
        if !rv_canonical(PB_HHDM_BASE, bits) || !rv_canonical(PB_HHDM_BASE + max_end - 1, bits) {
            return None;
        }
        let mut a = 0u64;
        while a < max_end {
            if !rv_map2m(root, top, PB_HHDM_BASE + a, a, RV_V | RV_R | RV_W | RV_A | RV_D) {
                return None;
            }
            a += 0x20_0000;
        }
    }

    if !rv_map_loader(root, top) {
        return None;
    }
    Some(root_pa)
}

fn rv_read_satp() -> u64 {
    let v: u64;
    unsafe {
        core::arch::asm!("csrr {}, satp", out(reg) v, options(nomem, nostack));
    }
    v
}

fn rv_write_satp(v: u64) {
    unsafe {
        core::arch::asm!("csrw satp, {}", "sfence.vma zero, zero", in(reg) v, options(nomem, nostack));
    }
}

fn rv_supported(bits: u8) -> bool {
    let mode: u64 = match bits {
        39 => 8,
        48 => 9,
        _ => 10,
    };
    let Some(root) = rv_build_identity(bits) else {
        return false;
    };

    let old = rv_read_satp();
    let val = (mode << 60) | (root >> 12);
    rv_write_satp(val);
    let got = rv_read_satp();
    rv_write_satp(old);
    (got >> 60) == mode
}

fn rv_fits(img: &Image, bits: u8) -> bool {
    for i in 0..img.count {
        let s = img.seg(i);
        if !rv_canonical(s.vaddr, bits) || !rv_canonical(s.vaddr + s.memsz - 1, bits) {
            return false;
        }
    }
    rv_canonical(img.entry, bits)
}

pub fn select_bits(requested: u8, img: &Image) -> u8 {
    if requested != 0 {
        if !rv_supported(requested) {
            fatal!("Sv{} paging is not supported", requested);
        }
        if !rv_fits(img, requested) {
            fatal!("kernel cannot be mapped with Sv{} paging", requested);
        }
        kprint!("Paging: Sv{}\n", requested);
        return requested;
    }

    for bits in [57u8, 48, 39] {
        if !rv_fits(img, bits) {
            continue;
        }
        if !rv_supported(bits) {
            continue;
        }
        kprint!("Paging: Sv{} (auto)\n", bits);
        return bits;
    }
    fatal!("no supported paging mode can map the kernel")
}

pub fn build_page_tables(img: &Image, bits: u8) -> u64 {
    let top = bits as i32 - 9;
    let Some(root_pa) = rv_build_identity(bits) else {
        fatal!("cannot build identity map");
    };
    let root = root_pa as Table;

    for i in 0..img.count {
        let s = img.seg(i);
        let (start, end) = s.page_range();
        let delta = s.paddr.wrapping_sub(s.vaddr);

        let mut va = start;
        while va < end {
            let mut w = false;
            let mut x = false;
            for j in 0..img.count {
                let o = img.seg(j);
                let (os, oe) = o.page_range();
                if va >= os && va < oe {
                    w |= (o.flags & 2) != 0;
                    x |= (o.flags & 1) != 0;
                }
            }
            if w && x {
                fatal!("kernel page {:#x} is both writable and executable", va);
            }

            let mut flags = RV_V | RV_R | RV_A | RV_D;
            if w {
                flags |= RV_W;
            }
            if x {
                flags |= RV_X;
            }
            if !rv_map4k(root, top, va, va.wrapping_add(delta), flags) {
                fatal!("cannot map kernel page {:#x}", va);
            }
            va += 4096;
        }
    }
    root_pa
}

pub unsafe fn jump(entry: u64, hartid: u64, stack: u64, satp: u64) -> ! {
    core::arch::asm!(
        "csrci sstatus, 2",
        "csrw  sie, zero",
        "csrw  satp, {satp}",
        "sfence.vma zero, zero",
        "mv    sp, {stack}",
        "jr    a0",
        satp = in(reg) satp,
        stack = in(reg) stack,
        in("a0") entry,
        in("a1") hartid,
        options(noreturn)
    );
}

pub unsafe fn jump_linux(entry: u64, hartid: u64, dtb: u64, stack: u64) -> ! {
    core::arch::asm!(
        "csrci sstatus, 2",
        "csrw  sie, zero",
        "csrw  satp, zero",
        "sfence.vma zero, zero",
        "mv    sp, {stack}",
        "jr    t0",
        stack = in(reg) stack,
        in("t0") entry,
        in("a0") hartid,
        in("a1") dtb,
        options(noreturn)
    );
}

const FDT_MAGIC: u32 = 0xD00D_FEED;
const FDT_BEGIN_NODE: u32 = 1;
const FDT_END_NODE: u32 = 2;
const FDT_PROP: u32 = 3;
const FDT_NOP: u32 = 4;

const RHCT_NODE_ISA_STRING: u16 = 0x0000;

unsafe fn fdt_be32(p: *const u8) -> u32 {
    u32::from_be_bytes([*p, *p.add(1), *p.add(2), *p.add(3)])
}

unsafe fn acpi_le16(p: *const u8) -> u16 {
    u16::from_le_bytes([*p, *p.add(1)])
}

unsafe fn acpi_le32(p: *const u8) -> u32 {
    u32::from_le_bytes([*p, *p.add(1), *p.add(2), *p.add(3)])
}

unsafe fn acpi_le64(p: *const u8) -> u64 {
    u64::from_le_bytes([
        *p,
        *p.add(1),
        *p.add(2),
        *p.add(3),
        *p.add(4),
        *p.add(5),
        *p.add(6),
        *p.add(7),
    ])
}

unsafe fn bytes_eq(a: *const u8, b: &[u8]) -> bool {
    for (i, v) in b.iter().enumerate() {
        if *a.add(i) != *v {
            return false;
        }
    }
    true
}

unsafe fn isa_string_has_ext(isa: *const u8, len: u32, ext: &str) -> bool {
    let ebytes = ext.as_bytes();
    let mut i = 0u32;
    while i < len {
        let mut j = i;
        while j < len && *isa.add(j as usize) != b'_' {
            j += 1;
        }
        if (j - i) as usize == ebytes.len() && bytes_eq(isa.add(i as usize), ebytes) {
            return true;
        }
        i = if j < len { j + 1 } else { j };
    }
    false
}

unsafe fn fdt_isa_has_zkr(fdt: u64) -> bool {
    if fdt == 0 {
        return false;
    }
    let base = fdt as *const u8;
    if fdt_be32(base) != FDT_MAGIC {
        return false;
    }

    let off_struct = fdt_be32(base.add(8)) as usize;
    let off_strings = fdt_be32(base.add(12)) as usize;
    let size_struct = fdt_be32(base.add(36)) as usize;

    let st = base.add(off_struct);
    let strtab = base.add(off_strings);
    let mut pos = 0usize;

    while pos + 4 <= size_struct {
        let tok = fdt_be32(st.add(pos));
        pos += 4;
        match tok {
            FDT_BEGIN_NODE => {
                let mut n = 0usize;
                while pos + n < size_struct && *st.add(pos + n) != 0 {
                    n += 1;
                }
                pos += (n + 1 + 3) & !3usize;
            }
            FDT_PROP => {
                if pos + 8 > size_struct {
                    break;
                }
                let len = fdt_be32(st.add(pos));
                let noff = fdt_be32(st.add(pos + 4)) as usize;
                pos += 8;
                let padded = ((len as usize) + 3) & !3usize;
                if pos + padded > size_struct {
                    break;
                }
                let pn = strtab.add(noff);
                if bytes_eq(pn, b"riscv,isa\0") {
                    if isa_string_has_ext(st.add(pos), len, "zkr") {
                        return true;
                    }
                }
                pos += padded;
            }
            FDT_END_NODE | FDT_NOP => {}
            _ => break,
        }
    }
    false
}

unsafe fn acpi_find_table(rsdp_pa: u64, sig: &[u8; 4]) -> u64 {
    if rsdp_pa == 0 {
        return 0;
    }
    let rsdp = rsdp_pa as *const u8;
    if !bytes_eq(rsdp, b"RSD PTR ") {
        return 0;
    }

    let rev = *rsdp.add(15);
    let mut sdt_pa = 0u64;
    let mut use_xsdt = false;
    if rev >= 2 {
        sdt_pa = acpi_le64(rsdp.add(24));
        use_xsdt = true;
    }
    if sdt_pa == 0 {
        sdt_pa = acpi_le32(rsdp.add(16)) as u64;
        use_xsdt = false;
    }
    if sdt_pa == 0 {
        return 0;
    }

    let sdt = sdt_pa as *const u8;
    let sdt_len = acpi_le32(sdt.add(4));
    if sdt_len < 36 {
        return 0;
    }

    let entry_size = if use_xsdt { 8 } else { 4 };
    let n = (sdt_len - 36) / entry_size;
    for i in 0..n {
        let off = 36 + (i * entry_size) as usize;
        let tbl_pa = if use_xsdt {
            acpi_le64(sdt.add(off))
        } else {
            acpi_le32(sdt.add(off)) as u64
        };
        if tbl_pa == 0 {
            continue;
        }
        if bytes_eq(tbl_pa as *const u8, sig) {
            return tbl_pa;
        }
    }
    0
}

unsafe fn rhct_isa_has_zkr(rsdp_pa: u64) -> i32 {
    let rhct_pa = acpi_find_table(rsdp_pa, b"RHCT");
    if rhct_pa == 0 {
        return -1;
    }

    let rhct = rhct_pa as *const u8;
    let nodes_off = acpi_le32(rhct.add(52)) as usize;
    let node_count = acpi_le32(rhct.add(48));
    let tbl_len = acpi_le32(rhct.add(4)) as usize;

    let end = rhct.add(tbl_len);
    let mut p = rhct.add(nodes_off);

    for _ in 0..node_count {
        if p.add(6) > end {
            break;
        }
        let kind = acpi_le16(p);
        let length = acpi_le16(p.add(2)) as usize;
        if length < 6 || p.add(length) > end {
            break;
        }
        if kind == RHCT_NODE_ISA_STRING && length >= 8 {
            let isa_len = acpi_le16(p.add(6));
            let isa = p.add(8);
            let isa_len = (isa_len as usize).min(length - 8);
            if isa_string_has_ext(isa, isa_len as u32, "zkr") {
                return 1;
            }
        }
        p = p.add(length);
    }
    0
}

fn read_seed() -> u32 {
    let v: u32;
    unsafe {
        core::arch::asm!("csrrw {}, 0x015, zero", out(reg) v, options(nomem, nostack));
    }
    v
}

fn probe_seed_csr() -> bool {
    let trap = riscv_zkr_probe_trap as *const () as u64;

    let old_sstatus: u64;
    let old_stvec: u64;
    unsafe {
        core::arch::asm!("csrrc {}, sstatus, {}", out(reg) old_sstatus, in(reg) 2u64, options(nomem, nostack));
        core::arch::asm!("csrr {}, stvec", out(reg) old_stvec, options(nomem, nostack));
        core::arch::asm!("csrw stvec, {}", in(reg) trap, options(nomem, nostack));
    }

    let new_stvec: u64;
    unsafe {
        core::arch::asm!("csrr {}, stvec", out(reg) new_stvec, options(nomem, nostack));
    }
    if new_stvec != trap {
        unsafe {
            core::arch::asm!("csrw stvec, {}", in(reg) old_stvec, options(nomem, nostack));
            core::arch::asm!("csrw sstatus, {}", in(reg) old_sstatus, options(nomem, nostack));
        }
        return false;
    }

    unsafe {
        *trap_flag() = 0;
    }
    let _ = read_seed();

    unsafe {
        core::arch::asm!("csrw stvec, {}", in(reg) old_stvec, options(nomem, nostack));
        core::arch::asm!("csrw sstatus, {}", in(reg) old_sstatus, options(nomem, nostack));
    }

    unsafe { *trap_flag() == 0 }
}

pub fn rng_init() {
    let mut isa_has_zkr = false;
    let mut isa_known = false;

    let dtb = tables::dtb();
    if dtb != 0 {
        isa_known = true;
        if unsafe { fdt_isa_has_zkr(dtb) } {
            isa_has_zkr = true;
            kprint!("RNG: Zkr present in device-tree ISA string\n");
        }
    }

    let rsdp = tables::rsdp();
    if !isa_has_zkr && rsdp != 0 {
        let r = unsafe { rhct_isa_has_zkr(rsdp) };
        if r >= 0 {
            isa_known = true;
            if r == 1 {
                isa_has_zkr = true;
                kprint!("RNG: Zkr present in ACPI RHCT ISA string\n");
            }
        }
    }

    if isa_has_zkr {
        if probe_seed_csr() {
            ZKR.store(true);
            kprint!("RNG: Zkr seed CSR accessible, KASLR available\n");
        } else {
            kprint!("RNG: Zkr in ISA but seed CSR inaccessible, disabled\n");
        }
        return;
    }

    if isa_known {
        kprint!("RNG: Zkr not present in firmware ISA string\n");
        return;
    }

    if probe_seed_csr() {
        ZKR.store(true);
        kprint!("RNG: Zkr detected via seed CSR probe\n");
    } else {
        kprint!("RNG: Zkr not present (CSR probe trapped)\n");
    }
}

static ZKR: crate::sync::SyncCell<bool> = crate::sync::SyncCell::new(false);

pub fn rng_available() -> bool {
    ZKR.load()
}

pub fn random_u64(out: &mut u64) -> i32 {
    if !ZKR.load() {
        return -1;
    }

    let mut acc = 0u64;
    for _ in 0..4 {
        let mut v = 0u32;
        let mut tries = 0;
        while tries < 16 {
            v = read_seed();
            let opst = v >> 30;
            if opst == 2 {
                break;
            }
            if opst == 3 {
                return -1;
            }
            tries += 1;
        }
        if tries == 16 {
            return -1;
        }
        acc = (acc << 16) | (v & 0xFFFF) as u64;
    }
    *out = acc;
    0
}

pub fn high_half_base(bits: u8) -> u64 {
    match bits {
        39 => 0xFFFF_FFC0_0000_0000,
        48 => 0xFFFF_8000_0000_0000,
        _ => 0xFF00_0000_0000_0000,
    }
}

pub fn halt() -> ! {
    unsafe {
        core::arch::asm!("csrci sstatus, 2", options(nomem, nostack));
    }
    loop {
        unsafe {
            core::arch::asm!("wfi", options(nomem, nostack));
        }
    }
}

pub fn reboot() -> ! {
    if let Some(rt) = unsafe { crate::rt().as_ref() } {
        unsafe {
            (rt.reset_system)(crate::efi::RESET_COLD, 0, 0, core::ptr::null_mut());
        }
    }
    halt()
}

pub fn boot_hartid() -> u64 {
    let Some(bs) = crate::boot_services() else {
        return 0;
    };
    let mut guid = crate::efi::RISCV_BOOT_GUID;
    let mut proto: *mut crate::efi::RiscvEfiBootProtocol = core::ptr::null_mut();
    let status = unsafe {
        (bs.locate_protocol)(
            &mut guid,
            core::ptr::null_mut(),
            &mut proto as *mut _ as *mut *mut core::ffi::c_void,
        )
    };
    if failed_status(status) || proto.is_null() {
        return 0;
    }
    let mut id = 0u64;
    let status = unsafe { ((*proto).get_boot_hart_id)(proto, &mut id) };
    if failed_status(status) {
        0
    } else {
        id
    }
}

fn failed_status(s: crate::efi::EfiStatus) -> bool {
    (s as isize) < 0
}
