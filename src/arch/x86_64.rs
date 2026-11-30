// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 PlatypuxOS contributors
use crate::efi::{memory, RESET_COLD};
use crate::elf::Image;
use crate::fatal;
use crate::gop;
use crate::pb::PB_HHDM_BASE;
use crate::proto::is_ram_type;

const PTE_P: u64 = 0x001;
const PTE_W: u64 = 0x002;
const PTE_PS: u64 = 0x080;
/* PAT 在 2 MiB PDE 上是 bit 12，在 4 KiB PTE 上是 bit 7。bit 12 在 4 KiB
表项里属于物理地址，照搬过去会让整页 PA 偏移 4 KiB。 */
const PTE_PAT_2M: u64 = 1 << 12;
const PTE_PAT_4K: u64 = 1 << 7;
const PTE_NX: u64 = 1u64 << 63;
const PTE_ADDR_MASK: u64 = 0x000F_FFFF_FFFF_F000;
const PDE_2M_MASK: u64 = 0x000F_FFFF_FFE0_0000;

extern "C" {
    static _start: u8;
    static pe_text_rva: u8;
    static pe_text_rawsize: u8;
    static pe_rodata_rva: u8;
    static pe_rodata_rawsize: u8;
    static pe_data_rva: u8;
    static pe_data_vsize: u8;

    fn arch_x86_64_jump(entry: u64, cr3: u64, stack: u64) -> !;
    pub fn arch_enter_32bit(params: *const PmParams) -> !;
}

#[repr(C)]
#[derive(Default)]
pub struct PmParams {
    pub entry: u32,
    pub eax: u32,
    pub ebx: u32,
    pub ecx: u32,
    pub edx: u32,
    pub esi: u32,
    pub edi: u32,
    pub stack_top: u32,
}

fn loader_bias() -> u64 {
    core::ptr::addr_of!(_start) as u64 - 0x1000
}

fn sym_addr(sym: &u8) -> u64 {
    sym as *const u8 as u64
}

type Table = *mut u64;

fn alloc_table() -> Option<Table> {
    let pa = memory::alloc_pages(1)?;
    memory::zero(pa, 4096);
    Some(pa as Table)
}

fn table_next(tbl: Table, idx: usize) -> Option<Table> {
    unsafe {
        if *tbl.add(idx) & PTE_P == 0 {
            let t = alloc_table()?;
            *tbl.add(idx) = t as u64 | PTE_P | PTE_W;
        }
        Some((*tbl.add(idx) & PTE_ADDR_MASK) as Table)
    }
}

fn pd_split(pd: Table, idx: usize) -> bool {
    unsafe {
        let e = *pd.add(idx);
        if e & PTE_P == 0 || e & PTE_PS == 0 {
            return true;
        }
        let Some(pt) = alloc_table() else {
            return false;
        };
        let base = e & PDE_2M_MASK;
        // 低 12 位里除了 PS 之外都是属性（P/W/PWT/PCD/A/D/PAT），全部搬到
        // 4K 表项上；只有 PAT 要换位——2M 在 bit 12，4K 在 bit 7。
        let mut flags = (e & 0xFFF & !PTE_PS) | (e & PTE_NX);
        if e & PTE_PAT_2M != 0 {
            flags |= PTE_PAT_4K;
        }
        for i in 0..512 {
            *pt.add(i) = (base + i as u64 * 4096) | flags;
        }
        // 指向页表的这一级不能带 NX：NX 是逐级生效的，PD 项设了 NX，下面
        // 的 4K 表项写成可执行也没用。NX 已经下放到每个 PTE 上了。
        *pd.add(idx) = pt as u64 | (e & 0xFFF & !PTE_PS);
        true
    }
}

fn map_4k(root: Table, top_shift: i32, va: u64, pa: u64, flags: u64) -> bool {
    let mut tbl = root;
    let mut sh = top_shift;
    while sh > 21 {
        let Some(next) = table_next(tbl, ((va >> sh) & 511) as usize) else {
            return false;
        };
        tbl = next;
        sh -= 9;
    }
    let idx = ((va >> 21) & 511) as usize;
    if !pd_split(tbl, idx) {
        return false;
    }
    let Some(pt) = table_next(tbl, idx) else {
        return false;
    };
    unsafe {
        *pt.add(((va >> 12) & 511) as usize) = (pa & PTE_ADDR_MASK) | flags;
    }
    true
}

fn map_2m(root: Table, top_shift: i32, va: u64, pa: u64, flags: u64) -> bool {
    let mut tbl = root;
    let mut sh = top_shift;
    while sh > 21 {
        let Some(next) = table_next(tbl, ((va >> sh) & 511) as usize) else {
            return false;
        };
        tbl = next;
        sh -= 9;
    }
    unsafe {
        *tbl.add(((va >> 21) & 511) as usize) = (pa & PDE_2M_MASK) | flags | PTE_PS;
    }
    true
}

fn range_map_2m(root: Table, top: i32, start: u64, end: u64, flags: u64) -> bool {
    let mut a = start & !0x1F_FFFF;
    let e = (end + 0x1F_FFFF) & !0x1F_FFFF;
    while a < e {
        if !map_2m(root, top, a, a, flags) {
            return false;
        }
        a += 0x20_0000;
    }
    true
}

fn range_map_4k(root: Table, top: i32, start: u64, end: u64, pa_delta: u64, flags: u64) -> bool {
    let mut a = start;
    while a < end {
        if !map_4k(root, top, a, a.wrapping_add(pa_delta), flags) {
            return false;
        }
        a += 4096;
    }
    true
}

fn canonical(va: u64, bits: u8) -> bool {
    let hi = va >> (bits - 1);
    let max = (1u64 << (65 - bits)) - 1;
    hi == 0 || hi == max
}

pub fn select_bits(requested: u8) -> u8 {
    let cr4: u64;
    unsafe {
        core::arch::asm!("mov {}, cr4", out(reg) cr4, options(nomem, nostack, preserves_flags));
    }
    let cur: u8 = if cr4 & (1 << 12) != 0 { 57 } else { 48 };

    if requested == 0 || requested == cur {
        return cur;
    }
    if requested == 39 {
        fatal!("x86_64 long mode has no 39-bit paging");
    }
    if requested == 57 {
        fatal!("5-level paging (LA57) is not enabled by firmware");
    }
    cur
}

pub fn build_page_tables(img: &Image, bits: u8) -> u64 {
    let top: i32 = if bits == 57 { 48 } else { 39 };

    let Some(root_pa) = memory::alloc_pages(1) else {
        fatal!("cannot allocate top-level page table");
    };
    memory::zero(root_pa, 4096);
    let root = root_pa as Table;

    let Some(mm) = memory::map_get() else {
        fatal!("cannot get memory map for page tables");
    };
    let mut max_end = 0u64;
    for d in mm.iter() {
        if !is_ram_type(d.kind) || d.number_of_pages == 0 {
            continue;
        }
        let start = d.physical_start;
        let end = start + d.number_of_pages * 4096;
        max_end = max_end.max(end);
        if !range_map_2m(root, top, start, end, PTE_P | PTE_W | PTE_NX) {
            fatal!("out of memory building identity map");
        }
    }
    let mut mm = mm;
    memory::map_free(&mut mm);

    let fb = gop::fb();
    if fb.valid && fb.size != 0 {
        let end = fb.address + fb.size;
        max_end = max_end.max(end);
        if !range_map_2m(
            root,
            top,
            fb.address,
            fb.address + fb.size,
            PTE_P | PTE_W | PTE_NX,
        ) {
            fatal!("cannot map framebuffer");
        }
    }

    if PB_HHDM_BASE != 0 && max_end != 0 {
        let hhdm_end = PB_HHDM_BASE + max_end;
        if !canonical(PB_HHDM_BASE, bits) || !canonical(hhdm_end - 1, bits) {
            fatal!("physical memory end {:#x} does not fit HHDM", max_end);
        }
        let mut a = 0u64;
        while a < max_end {
            if !map_2m(root, top, PB_HHDM_BASE + a, a, PTE_P | PTE_W | PTE_NX) {
                fatal!("out of memory building HHDM");
            }
            a += 0x20_0000;
        }
    }

    let bias = loader_bias();
    let text = bias + sym_addr(unsafe { &pe_text_rva });
    let text_sz = sym_addr(unsafe { &pe_text_rawsize });
    let ro = bias + sym_addr(unsafe { &pe_rodata_rva });
    let ro_sz = sym_addr(unsafe { &pe_rodata_rawsize });
    let data = bias + sym_addr(unsafe { &pe_data_rva });
    let data_sz = sym_addr(unsafe { &pe_data_vsize });

    if !range_map_4k(root, top, text, text + text_sz, 0, PTE_P) {
        fatal!("cannot map loader text");
    }
    if !range_map_4k(root, top, ro, ro + ro_sz, 0, PTE_P | PTE_NX) {
        fatal!("cannot map loader rodata");
    }
    if !range_map_4k(root, top, data, data + data_sz, 0, PTE_P | PTE_W | PTE_NX) {
        fatal!("cannot map loader data");
    }

    for i in 0..img.count {
        let s = img.seg(i);
        if !canonical(s.vaddr, bits) || !canonical(s.vaddr + s.memsz - 1, bits) {
            fatal!(
                "kernel address {:#x} does not fit {}-bit paging",
                s.vaddr,
                bits
            );
        }
    }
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

            let mut flags = PTE_P;
            if w {
                flags |= PTE_W;
            }
            if !x {
                flags |= PTE_NX;
            }
            if !map_4k(root, top, va, va.wrapping_add(delta), flags) {
                fatal!("cannot map kernel page {:#x}", va);
            }
            va += 4096;
        }
    }

    root_pa
}

pub fn map_identity_4k(root_pa: u64, bits: u8, va: u64, flags: u64) -> bool {
    let top: i32 = if bits == 57 { 48 } else { 39 };
    map_4k(root_pa as Table, top, va, va, flags)
}

static HAS_RDRAND: crate::sync::SyncCell<bool> = crate::sync::SyncCell::new(false);

pub fn rng_init() {
    let r = core::arch::x86_64::__cpuid(1);
    HAS_RDRAND.store((r.ecx >> 30) & 1 == 1);
}

pub fn rng_available() -> bool {
    HAS_RDRAND.load()
}

pub fn random_u64(out: &mut u64) -> i32 {
    if !HAS_RDRAND.load() {
        return -1;
    }
    for _ in 0..10 {
        let v: u64;
        let ok: u8;
        unsafe {
            core::arch::asm!(
                "rdrand {v}",
                "setc {ok}",
                v = out(reg) v,
                ok = out(reg_byte) ok,
                options(nostack)
            );
        }
        if ok != 0 {
            *out = v;
            return 0;
        }
    }
    -1
}

pub fn high_half_base(bits: u8) -> u64 {
    if bits == 57 {
        0xFF00_0000_0000_0000
    } else {
        0xFFFF_8000_0000_0000
    }
}

pub fn halt() -> ! {
    loop {
        unsafe {
            core::arch::asm!("cli; hlt", options(nomem, nostack));
        }
    }
}

pub fn reboot() -> ! {
    if let Some(rt) = unsafe { crate::rt().as_ref() } {
        let null = core::ptr::null_mut();
        unsafe {
            (rt.reset_system)(RESET_COLD, 0, 0, null);
        }
    }
    halt()
}

pub fn boot_hartid() -> u64 {
    0
}

pub unsafe fn jump(entry: u64, cr3: u64, stack: u64) -> ! {
    arch_x86_64_jump(entry, cr3, stack)
}
