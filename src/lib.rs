// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 PlatypuxOS contributors
#![no_std]
#![allow(clippy::missing_safety_doc)]
#![allow(clippy::not_unsafe_ptr_arg_deref)]

pub mod acpi;
pub mod arch;
pub mod config;
pub mod crypto;
pub mod der;
pub mod efi;
pub mod elf;
pub mod font;
pub mod gfx;
pub mod gfxmenu;
pub mod image;
pub mod keys;
pub mod menu;
pub mod module_sig;
pub mod pb;
pub mod pkcs7;
pub mod proto;
pub mod secureboot;
pub mod sync;
pub mod term;
pub mod theme;
pub mod verify;

use core::panic::PanicInfo;
use efi::*;
use sync::SyncCell;

static IMAGE_HANDLE: SyncCell<EfiHandle> = SyncCell::new(core::ptr::null_mut());
static ST: SyncCell<*mut EfiSystemTable> = SyncCell::new(core::ptr::null_mut());
static BS: SyncCell<*mut EfiBootServices> = SyncCell::new(core::ptr::null_mut());
static RT: SyncCell<*mut EfiRuntimeServices> = SyncCell::new(core::ptr::null_mut());

#[inline]
pub fn image_handle() -> EfiHandle {
    IMAGE_HANDLE.load()
}

#[inline]
pub fn st() -> *mut EfiSystemTable {
    ST.load()
}

#[inline]
pub fn bs() -> *mut EfiBootServices {
    BS.load()
}

#[inline]
pub fn rt() -> *mut EfiRuntimeServices {
    RT.load()
}

#[inline]
pub fn boot_services() -> Option<&'static EfiBootServices> {
    unsafe { bs().as_ref() }
}

#[macro_export]
macro_rules! kprint {
    ($($arg:tt)*) => {{
        let mut w = $crate::efi::console::Writer;
        let _ = core::fmt::Write::write_fmt(&mut w, format_args!($($arg)*));
    }};
}

#[macro_export]
macro_rules! fatal {
    ($($arg:tt)*) => {{
        $crate::kprint!("\n*** PANIC: ");
        $crate::kprint!($($arg)*);
        $crate::kprint!("\nSystem halted.\n");
        $crate::arch::halt()
    }};
}

#[panic_handler]
fn panic_handler(info: &PanicInfo) -> ! {
    kprint!("\n*** PANIC: {}\nSystem halted.\n", info);
    arch::halt()
}

#[no_mangle]
pub extern "C" fn efi_main(image: EfiHandle, system_table: *mut EfiSystemTable) -> EfiStatus {
    IMAGE_HANDLE.store(image);
    ST.store(system_table);

    let Some(st_ref) = (unsafe { system_table.as_ref() }) else {
        return EFI_INVALID_PARAMETER;
    };
    BS.store(st_ref.boot_services);
    RT.store(st_ref.runtime_services);

    console::init(system_table);

    tables::init();

    arch::init();

    if let Some(bs_ref) = boot_services() {
        unsafe {
            (bs_ref.set_watchdog_timer)(0, 0, 0, core::ptr::null_mut());
        }
    }

    fs::init();

    // 配置要早读：`gpu` 决定用哪种显示输出，而显示必须在第一行字之前
    // 就准备好。这里读一次，后面 boot_main 直接用。
    let cfg = config::load();

    // 显示：先问固件要 GOP，没有（virtio-gpu 就是这种）就自己驱动它。
    display::init(cfg.as_deref().map(|c| c.gpu).unwrap_or(config::PB_GPU_AUTO));

    // 显存默认是 UC：写一个像素一次总线事务，一屏文字几十万次。换成 WC
    // 让 CPU 合并写，画起来快一个数量级。virtio-gpu 的"显存"其实是普通
    // 内存，本来就是 WB，改成 WC 只会更慢，跳过。
    let mut wc = false;
    let fb = gop::fb();
    if fb.valid && !fb.host_memory && fb.size != 0 {
        wc = wc::set_write_combining(fb.address, fb.size).is_ok();
    }

    // 有字体就自己画，没有就继续用固件的 ConOut。
    let font = term::init(term::DEFAULT_PX);
    if font.is_some() {
        console::set_backend(console::BACKEND_FB);
    }

    console::clear();
    kprint!("Platypux-Boot-RS v0.1  ({})\n", arch::NAME);

    if fb.valid {
        kprint!(
            "Framebuffer: {}x{}, {} bpp, {} bytes/line, {}, {}\n",
            fb.width,
            fb.height,
            fb.bpp,
            fb.pitch,
            display::name(),
            if fb.host_memory {
                "system memory"
            } else if wc {
                "write-combining"
            } else {
                "uncached"
            }
        );
    } else {
        kprint!("Framebuffer: none\n");
    }

    match font {
        Some(path) => {
            let (cols, rows, cw, ch, upem, glyphs, face, faces) = term::info();
            kprint!(
                "Console: {} [{}/{}] ({} glyphs, {} units/em), {}x{} cells of {}x{} px\n",
                path,
                face,
                faces.saturating_sub(1),
                glyphs,
                upem,
                cols,
                rows,
                cw,
                ch
            );
            kprint!(
                "  cjk: {} ({} glyphs), emoji: {} ({} glyphs)\n",
                if term::font_path_of(term::ROLE_CJK).is_empty() {
                    "-"
                } else {
                    term::font_path_of(term::ROLE_CJK)
                },
                term::glyphs_of(term::ROLE_CJK),
                if term::font_path_of(term::ROLE_EMOJI).is_empty() {
                    "-"
                } else {
                    term::font_path_of(term::ROLE_EMOJI)
                },
                term::glyphs_of(term::ROLE_EMOJI)
            );
        }
        None => kprint!("Console: firmware ConOut (no usable font on the ESP)\n"),
    }

    if let Some(status) = proto::boot_main(cfg) {
        // 走到这里说明链式加载的那个程序自己退出了（Windows 之类正常不会），
        // 把控制权还回固件，让它按 BootOrder 继续下一个。
        kprint!("Returning to firmware (status {:#x}).\n", status);
        return status;
    }

    kprint!("No bootable entry found.\n");
    arch::halt()
}
