// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 PlatypuxOS contributors
use core::ffi::c_void;

#[cfg(target_arch = "x86_64")]
pub const PB_HHDM_BASE: u64 = 0xFFFF_8000_0000_0000;
#[cfg(target_arch = "riscv64")]
pub const PB_HHDM_BASE: u64 = 0xFFFF_FFE0_0000_0000;

pub const PB_BOOT_ABI_VERSION: u32 = 4;

pub const PB_REQUESTS_START_MAGIC: u64 = 0x9d6f_4a2c_17b8_5e30;
pub const PB_REQUESTS_END_MAGIC: u64 = 0x35c8_f01a_96d2_4be7;
pub const PB_REQUEST_MAGIC: u64 = 0xc4e9_a135_7b20_df68;

pub const PB_REQUEST_ENTRY_POINT: u32 = 2;
pub const PB_REQUEST_MEMMAP: u32 = 3;
pub const PB_REQUEST_HHDM: u32 = 4;
pub const PB_REQUEST_FRAMEBUFFER: u32 = 5;
pub const PB_REQUEST_RSDP: u32 = 6;
pub const PB_REQUEST_SMBIOS: u32 = 7;
pub const PB_REQUEST_MODULES: u32 = 8;
pub const PB_REQUEST_INITRD: u32 = 9;
pub const PB_REQUEST_CMDLINE: u32 = 10;
pub const PB_REQUEST_DTB: u32 = 11;
pub const PB_REQUEST_BOOT_HARTID: u32 = 12;
pub const PB_REQUEST_KERNEL: u32 = 13;
pub const PB_REQUEST_EFI: u32 = 14;
pub const PB_REQUEST_KASLR_INFO: u32 = 15;
pub const PB_REQUEST_AP_START: u32 = 16;

pub const PB_FLAG_MEMMAP: u64 = 1 << 0;
pub const PB_FLAG_FRAMEBUFFER: u64 = 1 << 1;
pub const PB_FLAG_RSDP: u64 = 1 << 2;
pub const PB_FLAG_SMBIOS: u64 = 1 << 3;
pub const PB_FLAG_INITRD: u64 = 1 << 4;
pub const PB_FLAG_MODULES: u64 = 1 << 5;
pub const PB_FLAG_DTB: u64 = 1 << 6;
pub const PB_FLAG_EFI: u64 = 1 << 7;

pub const PB_MEM_USABLE: u32 = 1;
pub const PB_MEM_RESERVED: u32 = 2;
pub const PB_MEM_ACPI_RECLAIMABLE: u32 = 3;
pub const PB_MEM_ACPI_NVS: u32 = 4;
pub const PB_MEM_BAD: u32 = 5;
pub const PB_MEM_BOOTLOADER: u32 = 6;
pub const PB_MEM_KERNEL_AND_MODULES: u32 = 7;
pub const PB_MEM_FRAMEBUFFER: u32 = 8;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct PbRequest {
    pub magic: u64,
    pub kind: u32,
    pub size: u32,
    pub revision: u64,
    pub response: *mut c_void,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct PbEntryPointRequest {
    pub request: PbRequest,
    pub entry: *mut c_void,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct PbEntryPointResponse {
    pub revision: u64,
    pub entry: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct PbMemmapEntry {
    pub base: u64,
    pub length: u64,
    pub kind: u32,
    pub reserved: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct PbFramebuffer {
    pub address: u64,
    pub width: u32,
    pub height: u32,
    pub pitch: u32,
    pub bpp: u16,
    pub memory_model: u8,
    pub red_mask_size: u8,
    pub red_mask_shift: u8,
    pub green_mask_size: u8,
    pub green_mask_shift: u8,
    pub blue_mask_size: u8,
    pub blue_mask_shift: u8,
    pub reserved: u8,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct PbModule {
    pub address: u64,
    pub size: u64,
    pub path: *const u8,
    pub cmdline: *const u8,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct PbMemmapResponse {
    pub count: u64,
    pub entry_size: u64,
    pub entries: *mut PbMemmapEntry,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct PbHhdmResponse {
    pub offset: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct PbFramebufferResponse {
    pub fb: PbFramebuffer,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct PbRsdpResponse {
    pub rsdp: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct PbSmbiosResponse {
    pub smbios: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct PbModulesResponse {
    pub count: u64,
    pub modules: *mut PbModule,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct PbInitrdResponse {
    pub phys: u64,
    pub size: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct PbCmdlineResponse {
    pub cmdline: *const u8,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct PbDtbResponse {
    pub count: u64,
    pub dtbs: *const u64,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct PbBootHartidResponse {
    pub hartid: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct PbKernelResponse {
    pub kernel_phys: u64,
    pub kernel_entry: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct PbEfiResponse {
    pub system_table: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct PbKaslrInfoResponse {
    pub offset: u64,
    pub kernel_base: u64,
    pub link_base: u64,
    pub kernel_phys: u64,
    pub size: u64,
    pub range_start: u64,
    pub range_end: u64,
    pub enabled: u64,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct PbApStartRequest {
    pub request: PbRequest,
    pub entry: u64,
    pub arg: u64,
    pub stack_size: u64,
    pub flags: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct PbApStartResponse {
    pub cpus: u64,
    pub started: u64,
    pub failed: u64,
    pub bsp_cpu_index: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct NativeResponses {
    pub memmap: PbMemmapResponse,
    pub hhdm: PbHhdmResponse,
    pub framebuffer: PbFramebufferResponse,
    pub rsdp: PbRsdpResponse,
    pub smbios: PbSmbiosResponse,
    pub modules: PbModulesResponse,
    pub initrd: PbInitrdResponse,
    pub cmdline: PbCmdlineResponse,
    pub dtb: PbDtbResponse,
    pub hartid: PbBootHartidResponse,
    pub kernel: PbKernelResponse,
    pub efi: PbEfiResponse,
    pub kaslr: PbKaslrInfoResponse,
    pub ap_start: PbApStartResponse,
}
