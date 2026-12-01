// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 PlatypuxOS contributors
pub mod chainload;
pub mod linux;
pub mod multiboot2;
pub mod native;

use crate::config::{self, protocol_name, PB_PROTO_CHAINLOAD, PB_PROTO_LINUX, PB_PROTO_MULTIBOOT2};
use crate::efi::{
    console, fs, memory, EfiMemoryDescriptor, EfiStatus, EFI_ACPI_MEMORY_NVS,
    EFI_ACPI_RECLAIM_MEMORY, EFI_BOOT_SERVICES_CODE, EFI_BOOT_SERVICES_DATA,
    EFI_CONVENTIONAL_MEMORY, EFI_LOADER_CODE, EFI_LOADER_DATA, EFI_UNUSABLE_MEMORY,
};
use crate::gop;
use crate::kprint;
use crate::pb::*;

/// 配置里的显示相关项：三份字体、字号、要不要退回固件控制台。
/// 都在菜单画出来之前生效，菜单本身不用知道这些。
///
/// 三种角色的优先级：配置里写了路径就用它，没写就保留 `term::init` 按
/// `DEFAULT_FONTS` 挑好的那份。某一角色加载失败只影响那个角色的字形，
/// 中文/emoji 变成豆腐块，西文照常显示——比整屏退回去友好。
fn apply_display(cfg: &config::Config) {
    let size = if cfg.font_size > 0 {
        cfg.font_size
    } else {
        crate::term::DEFAULT_PX
    };

    // (角色, 配置里的路径, 配置里的 face, 名字)；顺序无关，各自独立。
    let want: [(usize, &config::CString<64>, i32, &str); 3] = [
        (crate::term::ROLE_LATIN, &cfg.font, cfg.font_face, "latin"),
        (
            crate::term::ROLE_CJK,
            &cfg.font_cjk,
            cfg.font_cjk_face,
            "cjk",
        ),
        (
            crate::term::ROLE_EMOJI,
            &cfg.font_emoji,
            cfg.font_emoji_face,
            "emoji",
        ),
    ];
    for (role, path, face, label) in want {
        if path.is_empty() {
            continue;
        }
        if crate::term::load(role, path.as_str(), face.max(0) as usize) {
            console::set_backend(console::BACKEND_FB);
        } else {
            kprint!("term: cannot load {} font {}\n", label, path.as_str());
        }
    }

    // 字号必须在字体装好之后改：`load` 按当前 px 重建布局，改完再 resize
    // 一次让三份字体都落到同一个格子上。
    if cfg.font_size > 0 && cfg.font_size != crate::term::DEFAULT_PX {
        let _ = crate::term::resize(size);
    }

    if cfg.console == config::PB_CONSOLE_EFI {
        console::set_backend(console::BACKEND_EFI);
        console::clear();
    }

    // 最终生效的显示状态一行说完：真机上排障就靠这句。它打印在**切换之后**
    // 的后端上，串口/屏幕都能看到；`fb=` 报的是帧缓冲的实际缓存属性，
    // 跟走哪个后端无关——即使退回 ConOut 也想知道 WC 到底设上了没有。
    let (cols, rows, cw, ch, _, glyphs, face, faces) = crate::term::info();
    let cjk = crate::term::font_path_of(crate::term::ROLE_CJK);
    let emoji = crate::term::font_path_of(crate::term::ROLE_EMOJI);
    kprint!(
        "Display: {} [{}/{}] {}x{} cells of {}x{} px, {} glyphs, backend={}, fb={}\n",
        crate::term::font_path(),
        face,
        faces.saturating_sub(1),
        cols,
        rows,
        cw,
        ch,
        glyphs,
        if cfg.console == config::PB_CONSOLE_EFI {
            "conout"
        } else {
            "framebuffer"
        },
        if crate::efi::wc::enabled() {
            "wc"
        } else if crate::gop::fb().host_memory {
            // virtio-gpu 的"显存"就是普通内存，本来就是 WB，
            // 既不是 UC 也不该报 WC。
            "wb"
        } else {
            "uc"
        }
    );
    kprint!(
        "  fallback: cjk={} emoji={}\n",
        if cjk.is_empty() { "-" } else { cjk },
        if emoji.is_empty() { "-" } else { emoji }
    );
}

/// 返回 `None` 表示压根没有可启动的条目；`Some(status)` 是链式加载
/// 那个程序自己的退出状态——控制权该还给固件了。
///
/// `cfg` 由 `efi_main` 传进来：显示初始化也要用它（`gpu=`），
/// 所以在第一行字之前就已经读过一次了，没必要再读盘。
pub fn boot_main(cfg: Option<&'static mut config::Config>) -> Option<EfiStatus> {
    let Some(cfg) = cfg else {
        kprint!("No valid /boot/boot.cfg found.\n");
        return None;
    };

    apply_display(cfg);

    kprint!(
        "Entries: {}, default: {}, timeout: {} s\n",
        cfg.entry_count,
        cfg.default_index,
        cfg.timeout
    );

    crate::secureboot::init(cfg.verify);

    let idx = crate::menu::menu_select(cfg);
    {
        let entry = &cfg.entries[idx];
        console::clear();
        kprint!(
            "Booting \"{}\" (protocol: {})\n",
            entry.title.as_str(),
            protocol_name(entry.protocol)
        );
        if entry.protocol == PB_PROTO_CHAINLOAD {
            kprint!("Image: {}\n", entry.kernel.as_str());
        } else {
            kprint!("Kernel: {}\n", entry.kernel.as_str());
        }

        Some(match entry.protocol {
            PB_PROTO_MULTIBOOT2 => multiboot2::boot(entry),
            PB_PROTO_LINUX => linux::boot(entry),
            PB_PROTO_CHAINLOAD => chainload::boot(entry),
            _ => native::boot(entry),
        })
    }
}

/// 加载前的签名闸门：策略不允许就停在这里，不往下执行任何被签名的字节。
pub fn require_signature(path: &str, kind: crate::verify::Kind) {
    if !crate::verify::check_file(path, kind) {
        crate::fatal!("signature check failed: {}", path);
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
    let pages = size.div_ceil(4096);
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
    let ent = core::mem::size_of::<PbMemmapEntry>();
    // 多要几项：reserve_self 可能把一条覆盖到数组的条目拆成三条。
    let cap = n + 8;
    let entries = memory::alloc_pool(cap * ent)? as *mut PbMemmapEntry;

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

    // 这个数组本身是快照之后才分配的，在快照里还挂在 Conventional 上。
    // 原样交给内核，内核会把自己的内存图当空闲页收走——所以在这里把
    // 覆盖到它的那段降级成 bootloader。
    let mut count = n;
    let head = entries as u64 & !0xFFF;
    let tail = (entries as u64 + (cap * ent) as u64 + 0xFFF) & !0xFFF;
    unsafe {
        reserve_range(entries, &mut count, cap, head, tail);
    }

    let mut mm = mm;
    memory::map_free(&mut mm);
    Some((entries, count as u64))
}

unsafe fn insert_entry(e: *mut PbMemmapEntry, count: &mut usize, idx: usize, val: PbMemmapEntry) {
    let n = *count;
    core::ptr::copy(e.add(idx), e.add(idx + 1), n - idx);
    *e.add(idx) = val;
    *count = n + 1;
}

/// 把 [start, end) 从可用内存里摘出来。容量不够时整条降级，宁可少报
/// 一点可用内存，也不能漏报——漏报的代价是内核把正在用的页发出去。
unsafe fn reserve_range(
    e: *mut PbMemmapEntry,
    count: &mut usize,
    cap: usize,
    start: u64,
    end: u64,
) {
    let mut i = 0usize;
    while i < *count {
        let d = *e.add(i);
        let a = d.base;
        let b = d.base.saturating_add(d.length);
        if b <= start || a >= end || d.kind == PB_MEM_BOOTLOADER {
            i += 1;
            continue;
        }
        let lo = a.max(start);
        let hi = b.min(end);
        let head = a < start;
        let tail = b > end;
        let need = head as usize + tail as usize;
        if *count + need > cap {
            *e.add(i) = PbMemmapEntry {
                base: a,
                length: b - a,
                kind: PB_MEM_BOOTLOADER,
                reserved: 0,
            };
            i += 1;
            continue;
        }

        let boot = PbMemmapEntry {
            base: lo,
            length: hi - lo,
            kind: PB_MEM_BOOTLOADER,
            reserved: 0,
        };
        let mut parts = [boot; 3];
        let mut nparts = 0usize;
        if head {
            parts[nparts] = PbMemmapEntry {
                base: a,
                length: lo - a,
                kind: d.kind,
                reserved: 0,
            };
            nparts += 1;
        }
        parts[nparts] = boot;
        nparts += 1;
        if tail {
            parts[nparts] = PbMemmapEntry {
                base: hi,
                length: b - hi,
                kind: d.kind,
                reserved: 0,
            };
            nparts += 1;
        }

        *e.add(i) = parts[0];
        for (k, part) in parts.iter().enumerate().take(nparts).skip(1) {
            insert_entry(e, count, i + k, *part);
        }
        i += nparts;
    }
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
    let pages = bytes.div_ceil(4096);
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
