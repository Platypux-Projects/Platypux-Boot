// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 PlatypuxOS contributors
#![no_std]
#![allow(clippy::missing_safety_doc)]
#![allow(clippy::not_unsafe_ptr_arg_deref)]

pub mod acpi;
pub mod arch;
pub mod config;
pub mod efi;
pub mod elf;
pub mod menu;
pub mod pb;
pub mod proto;
pub mod sync;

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
    gop::init();

    tables::init();

    arch::init();

    if let Some(bs_ref) = boot_services() {
        unsafe {
            (bs_ref.set_watchdog_timer)(0, 0, 0, core::ptr::null_mut());
        }
    }

    console::clear();
    kprint!("Platypux-Boot-RS v0.1  ({})\n", arch::NAME);

    let fb = gop::fb();
    if fb.valid {
        kprint!(
            "Framebuffer: {}x{}, {} bpp, {} bytes/line\n",
            fb.width,
            fb.height,
            fb.bpp,
            fb.pitch
        );
    }

    fs::init();

    proto::boot_main();

    kprint!("No bootable entry found.\n");
    arch::halt()
}
