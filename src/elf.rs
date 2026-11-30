// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 PlatypuxOS contributors
use crate::memory;

pub const PB_ELF_MAX_SEGS: usize = 16;

const PT_LOAD: u32 = 1;
const PT_DYNAMIC: u32 = 2;
const ET_EXEC: u16 = 2;
const ET_DYN: u16 = 3;
const DT_NULL: i64 = 0;
const DT_RELA: i64 = 7;
const DT_RELASZ: i64 = 8;
const DT_RELAENT: i64 = 9;

#[cfg(target_arch = "x86_64")]
const ELF_MACHINE: u16 = 62;
#[cfg(target_arch = "riscv64")]
const ELF_MACHINE: u16 = 243;

#[cfg(target_arch = "x86_64")]
const RELOC_RELATIVE: u32 = 8;
#[cfg(target_arch = "riscv64")]
const RELOC_RELATIVE: u32 = 3;

#[repr(C)]
#[derive(Clone, Copy)]
struct Ehdr {
    ident: [u8; 16],
    e_type: u16,
    e_machine: u16,
    e_version: u32,
    e_entry: u64,
    e_phoff: u64,
    e_shoff: u64,
    e_flags: u32,
    e_ehsize: u16,
    e_phentsize: u16,
    e_phnum: u16,
    e_shentsize: u16,
    e_shnum: u16,
    e_shstrndx: u16,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Phdr {
    p_type: u32,
    p_flags: u32,
    p_offset: u64,
    p_vaddr: u64,
    p_paddr: u64,
    p_filesz: u64,
    p_memsz: u64,
    p_align: u64,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Dyn {
    d_tag: i64,
    d_val: u64,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Rela {
    r_offset: u64,
    r_info: u64,
    r_addend: i64,
}

#[derive(Clone, Copy, Default)]
pub struct Seg {
    pub vaddr: u64,
    pub paddr: u64,
    pub filesz: u64,
    pub memsz: u64,
    pub flags: u32,
}

impl Seg {
    pub fn page_range(&self) -> (u64, u64) {
        let start = self.vaddr & !0xFFF;
        let end = (self.vaddr.wrapping_add(self.memsz) + 0xFFF) & !0xFFF;
        (start, end)
    }
}

#[derive(Clone, Copy)]
pub struct Image {
    pub entry: u64,
    pub entry_phys: u64,
    pub phys_base: u64,
    pub vmin: u64,
    pub vmax: u64,
    pub rela_vaddr: u64,
    pub rela_size: u64,
    pub count: usize,
    pub segs: [Seg; PB_ELF_MAX_SEGS],
}

impl Default for Image {
    fn default() -> Self {
        Self::new()
    }
}

impl Image {
    pub const fn new() -> Self {
        Self {
            entry: 0,
            entry_phys: 0,
            phys_base: 0,
            vmin: 0,
            vmax: 0,
            rela_vaddr: 0,
            rela_size: 0,
            count: 0,
            segs: [Seg {
                vaddr: 0,
                paddr: 0,
                filesz: 0,
                memsz: 0,
                flags: 0,
            }; PB_ELF_MAX_SEGS],
        }
    }

    pub fn seg(&self, i: usize) -> &Seg {
        &self.segs[i]
    }
}

fn range_ok(off: u64, len: u64, total: u64) -> bool {
    off <= total && len <= total - off
}

unsafe fn read_ehdr(data: &[u8]) -> Option<Ehdr> {
    if data.len() < core::mem::size_of::<Ehdr>() {
        return None;
    }
    let eh = core::ptr::read_unaligned(data.as_ptr() as *const Ehdr);
    if eh.ident[0..4] != [0x7f, b'E', b'L', b'F'] {
        return None;
    }
    if eh.ident[4] != 2 || eh.ident[5] != 1 {
        return None;
    }
    if eh.e_machine != ELF_MACHINE {
        return None;
    }
    if eh.e_type != ET_EXEC && eh.e_type != ET_DYN {
        return None;
    }
    if eh.e_phentsize as usize != core::mem::size_of::<Phdr>() {
        return None;
    }
    let size = data.len() as u64;
    if !range_ok(
        eh.e_phoff,
        eh.e_phnum as u64 * core::mem::size_of::<Phdr>() as u64,
        size,
    ) {
        return None;
    }
    Some(eh)
}

unsafe fn phdr(data: &[u8], eh: &Ehdr, i: usize) -> Phdr {
    let off = eh.e_phoff as usize + i * core::mem::size_of::<Phdr>();
    core::ptr::read_unaligned(data.as_ptr().add(off) as *const Phdr)
}

pub fn load_low(data: &[u8]) -> Option<Image> {
    let mut img = Image::new();
    unsafe {
        let eh = read_ehdr(data)?;
        let size = data.len() as u64;

        let mut alloc_start = u64::MAX;
        let mut alloc_end = 0u64;
        let mut count = 0usize;

        for i in 0..eh.e_phnum as usize {
            let ph = phdr(data, &eh, i);
            if ph.p_type != PT_LOAD || ph.p_memsz == 0 {
                continue;
            }
            if ph.p_filesz > ph.p_memsz || !range_ok(ph.p_offset, ph.p_filesz, size) {
                return None;
            }
            if count >= PB_ELF_MAX_SEGS {
                return None;
            }

            let paddr = if ph.p_paddr != 0 {
                ph.p_paddr
            } else {
                ph.p_vaddr
            };
            paddr.checked_add(ph.p_memsz)?;
            let start = paddr & !0xFFF;
            let end = (paddr + ph.p_memsz + 0xFFF) & !0xFFF;
            alloc_start = alloc_start.min(start);
            alloc_end = alloc_end.max(end);

            img.segs[count] = Seg {
                vaddr: ph.p_vaddr,
                paddr,
                filesz: ph.p_filesz,
                memsz: ph.p_memsz,
                flags: ph.p_flags,
            };
            count += 1;
        }

        if count == 0 || alloc_end <= alloc_start {
            return None;
        }
        img.count = count;

        let pages = (alloc_end - alloc_start) / 4096;
        memory::alloc_pages_at(alloc_start, pages)?;

        for i in 0..eh.e_phnum as usize {
            let ph = phdr(data, &eh, i);
            if ph.p_type != PT_LOAD || ph.p_memsz == 0 {
                continue;
            }
            let paddr = if ph.p_paddr != 0 {
                ph.p_paddr
            } else {
                ph.p_vaddr
            };
            core::ptr::copy_nonoverlapping(
                data.as_ptr().add(ph.p_offset as usize),
                paddr as *mut u8,
                ph.p_filesz as usize,
            );
            if ph.p_memsz > ph.p_filesz {
                core::ptr::write_bytes(
                    (paddr + ph.p_filesz) as *mut u8,
                    0,
                    (ph.p_memsz - ph.p_filesz) as usize,
                );
            }
        }

        img.entry = eh.e_entry;
        let mut found = false;
        for i in 0..count {
            let s = img.segs[i];
            if img.entry >= s.vaddr && img.entry < s.vaddr + s.memsz {
                img.entry_phys = s.paddr + (img.entry - s.vaddr);
                found = true;
                break;
            }
        }
        if !found {
            return None;
        }
        Some(img)
    }
}

pub fn load_high(data: &[u8]) -> Option<Image> {
    let mut img = Image::new();
    unsafe {
        let eh = read_ehdr(data)?;
        if eh.e_type != ET_DYN {
            return None;
        }
        let size = data.len() as u64;

        let mut vmin = u64::MAX;
        let mut vmax = 0u64;
        let mut count = 0usize;

        for i in 0..eh.e_phnum as usize {
            let ph = phdr(data, &eh, i);
            if ph.p_type != PT_LOAD || ph.p_memsz == 0 {
                continue;
            }
            if ph.p_filesz > ph.p_memsz || !range_ok(ph.p_offset, ph.p_filesz, size) {
                return None;
            }
            if count >= PB_ELF_MAX_SEGS {
                return None;
            }
            if ph.p_vaddr >> 63 == 0 {
                return None;
            }
            ph.p_vaddr.checked_add(ph.p_memsz)?;

            vmin = vmin.min(ph.p_vaddr);
            vmax = vmax.max(ph.p_vaddr + ph.p_memsz);

            img.segs[count] = Seg {
                vaddr: ph.p_vaddr,
                paddr: 0,
                filesz: ph.p_filesz,
                memsz: ph.p_memsz,
                flags: ph.p_flags,
            };
            count += 1;
        }

        if count == 0 {
            return None;
        }

        vmin &= !0xFFF;
        if vmax > u64::MAX - 0xFFF {
            return None;
        }
        vmax = (vmax + 0xFFF) & !0xFFF;
        if vmax <= vmin || (vmax - vmin) > (1u64 << 30) {
            return None;
        }

        let mut rela_vaddr = 0u64;
        let mut rela_size = 0u64;
        for i in 0..eh.e_phnum as usize {
            let ph = phdr(data, &eh, i);
            if ph.p_type != PT_DYNAMIC || ph.p_filesz == 0 {
                continue;
            }
            if !range_ok(ph.p_offset, ph.p_filesz, size) {
                return None;
            }
            let n = ph.p_filesz / core::mem::size_of::<Dyn>() as u64;
            for j in 0..n {
                let d = core::ptr::read_unaligned(
                    data.as_ptr()
                        .add(ph.p_offset as usize + j as usize * core::mem::size_of::<Dyn>())
                        as *const Dyn,
                );
                if d.d_tag == DT_NULL {
                    break;
                }
                match d.d_tag {
                    DT_RELA => rela_vaddr = d.d_val,
                    DT_RELASZ => rela_size = d.d_val,
                    DT_RELAENT if d.d_val != core::mem::size_of::<Rela>() as u64 => return None,
                    _ => {}
                }
            }
        }
        if rela_size != 0 {
            if !rela_size.is_multiple_of(core::mem::size_of::<Rela>() as u64) {
                return None;
            }
            if rela_vaddr < vmin || rela_vaddr > vmax || rela_size > vmax - rela_vaddr {
                return None;
            }
        }

        let pages = (vmax - vmin) / 4096;
        let base = memory::alloc_pages(pages)?;

        for seg in img.segs.iter_mut().take(count) {
            seg.paddr = base + (seg.vaddr - vmin);
        }

        for i in 0..eh.e_phnum as usize {
            let ph = phdr(data, &eh, i);
            if ph.p_type != PT_LOAD || ph.p_memsz == 0 {
                continue;
            }
            let paddr = base + (ph.p_vaddr - vmin);
            core::ptr::copy_nonoverlapping(
                data.as_ptr().add(ph.p_offset as usize),
                paddr as *mut u8,
                ph.p_filesz as usize,
            );
            if ph.p_memsz > ph.p_filesz {
                core::ptr::write_bytes(
                    (paddr + ph.p_filesz) as *mut u8,
                    0,
                    (ph.p_memsz - ph.p_filesz) as usize,
                );
            }
        }

        img.entry = eh.e_entry;
        img.phys_base = base;
        img.count = count;
        img.vmin = vmin;
        img.vmax = vmax;
        img.rela_vaddr = rela_vaddr;
        img.rela_size = rela_size;

        let mut found = false;
        for i in 0..count {
            let s = img.segs[i];
            if img.entry >= s.vaddr && img.entry < s.vaddr + s.memsz {
                img.entry_phys = s.paddr + (img.entry - s.vaddr);
                found = true;
                break;
            }
        }
        if found {
            Some(img)
        } else {
            None
        }
    }
}

pub fn load_file_high(path: &str) -> Option<Image> {
    let data = crate::efi::fs::load_alloc(path)?;
    load_high(data.as_slice())
}

pub fn relocate_pie(img: &mut Image, bias: u64) -> bool {
    if img.rela_size != 0 {
        let n = img.rela_size / core::mem::size_of::<Rela>() as u64;
        let base = (img.phys_base + (img.rela_vaddr - img.vmin)) as *const Rela;

        for i in 0..n as usize {
            let rela = unsafe { core::ptr::read_unaligned(base.add(i)) };
            let kind = rela.r_info as u32;
            if kind == 0 {
                continue;
            }
            if kind != RELOC_RELATIVE {
                return false;
            }
            if rela.r_offset < img.vmin || rela.r_offset > img.vmax || img.vmax - rela.r_offset < 8
            {
                return false;
            }
            let slot = (img.phys_base + (rela.r_offset - img.vmin)) as *mut u64;
            unsafe {
                *slot = (rela.r_addend as u64).wrapping_add(bias);
            }
        }
    }

    for i in 0..img.count {
        img.segs[i].vaddr += bias;
    }
    img.entry += bias;
    img.vmin += bias;
    img.vmax += bias;
    true
}
