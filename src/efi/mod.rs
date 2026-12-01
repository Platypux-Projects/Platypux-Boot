// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 PlatypuxOS contributors
pub mod console;
pub mod display;
pub mod fs;
pub mod gop;
pub mod image;
pub mod memory;
pub mod pci;
pub mod tables;
pub mod virtio;
pub mod wc;

use core::ffi::c_void;

pub type Boolean = u8;
pub type Char16 = u16;
pub type EfiHandle = *mut c_void;
pub type EfiEvent = *mut c_void;
pub type EfiStatus = usize;
pub type EfiPhysicalAddress = u64;

pub const EFI_PAGE_SIZE: u64 = 4096;

/// `LocateHandle`/`LocateHandleBuffer` 的查找方式：按协议找。
pub const EFI_LOCATE_BY_PROTOCOL: u32 = 2;

pub const EFI_SUCCESS: EfiStatus = 0;
pub const EFI_LOAD_ERROR: EfiStatus = encode_error(1);
pub const EFI_INVALID_PARAMETER: EfiStatus = encode_error(2);
pub const EFI_UNSUPPORTED: EfiStatus = encode_error(3);
pub const EFI_BAD_BUFFER_SIZE: EfiStatus = encode_error(4);
pub const EFI_BUFFER_TOO_SMALL: EfiStatus = encode_error(5);
pub const EFI_NOT_READY: EfiStatus = encode_error(6);
pub const EFI_DEVICE_ERROR: EfiStatus = encode_error(7);
pub const EFI_OUT_OF_RESOURCES: EfiStatus = encode_error(9);
pub const EFI_NOT_FOUND: EfiStatus = encode_error(14);

const fn encode_error(code: usize) -> EfiStatus {
    (1usize << (usize::BITS - 1)) | code
}

#[inline]
pub fn failed(status: EfiStatus) -> bool {
    (status as isize) < 0
}

#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Guid {
    pub data1: u32,
    pub data2: u16,
    pub data3: u16,
    pub data4: [u8; 8],
}

impl Guid {
    pub const fn new(d1: u32, d2: u16, d3: u16, d4: [u8; 8]) -> Self {
        Self {
            data1: d1,
            data2: d2,
            data3: d3,
            data4: d4,
        }
    }
}

pub const LOADED_IMAGE_GUID: Guid = Guid::new(
    0x5b1b31a1,
    0x9562,
    0x11d2,
    [0x8e, 0x3f, 0x00, 0xa0, 0xc9, 0x69, 0x72, 0x3b],
);

pub const SIMPLE_FILE_SYSTEM_GUID: Guid = Guid::new(
    0x964e5b22,
    0x6459,
    0x11d2,
    [0x8e, 0x39, 0x00, 0xa0, 0xc9, 0x69, 0x72, 0x3b],
);

pub const FILE_INFO_GUID: Guid = Guid::new(
    0x09576e92,
    0x6d3f,
    0x11d2,
    [0x8e, 0x39, 0x00, 0xa0, 0xc9, 0x69, 0x72, 0x3b],
);

pub const GRAPHICS_OUTPUT_GUID: Guid = Guid::new(
    0x9042a9de,
    0x23dc,
    0x4a38,
    [0x96, 0xfb, 0x7a, 0xde, 0xd0, 0x80, 0x51, 0x6a],
);

pub const ACPI2_TABLE_GUID: Guid = Guid::new(
    0x8868e871,
    0xe4f1,
    0x11d3,
    [0xbc, 0x22, 0x00, 0x80, 0xc7, 0x3c, 0x88, 0x81],
);

pub const ACPI1_TABLE_GUID: Guid = Guid::new(
    0xeb9d2d30,
    0x2d88,
    0x11d3,
    [0x9a, 0x16, 0x00, 0x90, 0x27, 0x3f, 0xc1, 0x4d],
);

pub const SMBIOS_TABLE_GUID: Guid = Guid::new(
    0xeb9d2d31,
    0x2d88,
    0x11d3,
    [0x9a, 0x16, 0x00, 0x90, 0x27, 0x3f, 0xc1, 0x4d],
);

pub const DTB_TABLE_GUID: Guid = Guid::new(
    0xb1b621d5,
    0xf19c,
    0x41a5,
    [0x83, 0x0b, 0xd9, 0x15, 0x2c, 0x69, 0xaa, 0xe0],
);

pub const RISCV_BOOT_GUID: Guid = Guid::new(
    0xccd15fec,
    0x6f73,
    0x4eec,
    [0x83, 0x95, 0x3e, 0x69, 0xe4, 0xb9, 0x40, 0xbf],
);

#[repr(C)]
#[derive(Clone, Copy)]
pub struct EfiTableHeader {
    pub signature: u64,
    pub revision: u32,
    pub header_size: u32,
    pub crc32: u32,
    pub reserved: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct EfiTime {
    pub year: u16,
    pub month: u8,
    pub day: u8,
    pub hour: u8,
    pub minute: u8,
    pub second: u8,
    pub pad1: u8,
    pub nanosecond: u32,
    pub time_zone: i16,
    pub daylight: u8,
    pub pad2: u8,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct EfiConfigurationTable {
    pub vendor_guid: Guid,
    pub vendor_table: *mut c_void,
}

pub const EFI_RESERVED_MEMORY_TYPE: u32 = 0;
pub const EFI_LOADER_CODE: u32 = 1;
pub const EFI_LOADER_DATA: u32 = 2;
pub const EFI_BOOT_SERVICES_CODE: u32 = 3;
pub const EFI_BOOT_SERVICES_DATA: u32 = 4;
pub const EFI_RUNTIME_SERVICES_CODE: u32 = 5;
pub const EFI_RUNTIME_SERVICES_DATA: u32 = 6;
pub const EFI_CONVENTIONAL_MEMORY: u32 = 7;
pub const EFI_UNUSABLE_MEMORY: u32 = 8;
pub const EFI_ACPI_RECLAIM_MEMORY: u32 = 9;
pub const EFI_ACPI_MEMORY_NVS: u32 = 10;
pub const EFI_MEMORY_MAPPED_IO: u32 = 11;
pub const EFI_PERSISTENT_MEMORY: u32 = 14;

pub const ALLOCATE_ANY_PAGES: u32 = 0;
pub const ALLOCATE_MAX_ADDRESS: u32 = 1;
pub const ALLOCATE_ADDRESS: u32 = 2;

pub const RESET_COLD: u32 = 0;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct EfiMemoryDescriptor {
    pub kind: u32,
    pub pad: u32,
    pub physical_start: u64,
    pub virtual_start: u64,
    pub number_of_pages: u64,
    pub attribute: u64,
}

#[repr(C)]
pub struct EfiSimpleTextOutputMode {
    pub max_mode: i32,
    pub mode: i32,
    pub attribute: i32,
    pub cursor_column: i32,
    pub cursor_row: i32,
    pub cursor_visible: Boolean,
}

#[repr(C)]
pub struct EfiSimpleTextOutputProtocol {
    pub reset: unsafe extern "efiapi" fn(*mut Self, Boolean) -> EfiStatus,
    pub output_string: unsafe extern "efiapi" fn(*mut Self, *const Char16) -> EfiStatus,
    pub test_string: unsafe extern "efiapi" fn(*mut Self, *const Char16) -> EfiStatus,
    pub query_mode:
        unsafe extern "efiapi" fn(*mut Self, usize, *mut usize, *mut usize) -> EfiStatus,
    pub set_mode: unsafe extern "efiapi" fn(*mut Self, usize) -> EfiStatus,
    pub set_attribute: unsafe extern "efiapi" fn(*mut Self, usize) -> EfiStatus,
    pub clear_screen: unsafe extern "efiapi" fn(*mut Self) -> EfiStatus,
    pub set_cursor_position: unsafe extern "efiapi" fn(*mut Self, usize, usize) -> EfiStatus,
    pub enable_cursor: unsafe extern "efiapi" fn(*mut Self, Boolean) -> EfiStatus,
    pub mode: *mut EfiSimpleTextOutputMode,
}

pub const EFI_BLACK: u8 = 0x00;
pub const EFI_BLUE: u8 = 0x01;
pub const EFI_GREEN: u8 = 0x02;
pub const EFI_CYAN: u8 = 0x03;
pub const EFI_RED: u8 = 0x04;
pub const EFI_MAGENTA: u8 = 0x05;
pub const EFI_BROWN: u8 = 0x06;
pub const EFI_LIGHTGRAY: u8 = 0x07;
pub const EFI_DARKGRAY: u8 = 0x08;
pub const EFI_LIGHTBLUE: u8 = 0x09;
pub const EFI_LIGHTGREEN: u8 = 0x0A;
pub const EFI_LIGHTCYAN: u8 = 0x0B;
pub const EFI_LIGHTRED: u8 = 0x0C;
pub const EFI_LIGHTMAGENTA: u8 = 0x0D;
pub const EFI_YELLOW: u8 = 0x0E;
pub const EFI_WHITE: u8 = 0x0F;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct EfiInputKey {
    pub scan_code: u16,
    pub unicode_char: Char16,
}

pub const EFI_SCAN_UP: u16 = 0x01;
pub const EFI_SCAN_DOWN: u16 = 0x02;
pub const EFI_SCAN_RIGHT: u16 = 0x03;
pub const EFI_SCAN_LEFT: u16 = 0x04;
pub const EFI_SCAN_HOME: u16 = 0x05;
pub const EFI_SCAN_END: u16 = 0x06;
pub const EFI_SCAN_DELETE: u16 = 0x08;

#[repr(C)]
pub struct EfiSimpleTextInputProtocol {
    pub reset: unsafe extern "efiapi" fn(*mut Self, Boolean) -> EfiStatus,
    pub read_key_stroke: unsafe extern "efiapi" fn(*mut Self, *mut EfiInputKey) -> EfiStatus,
    pub wait_for_key: EfiEvent,
}

pub type EfiRaiseTpl = unsafe extern "efiapi" fn(usize) -> EfiStatus;
pub type EfiRestoreTpl = unsafe extern "efiapi" fn(usize);
pub type EfiAllocatePages =
    unsafe extern "efiapi" fn(u32, u32, usize, *mut EfiPhysicalAddress) -> EfiStatus;
pub type EfiFreePages = unsafe extern "efiapi" fn(EfiPhysicalAddress, usize) -> EfiStatus;
pub type EfiGetMemoryMap = unsafe extern "efiapi" fn(
    *mut usize,
    *mut EfiMemoryDescriptor,
    *mut usize,
    *mut usize,
    *mut u32,
) -> EfiStatus;
pub type EfiAllocatePool = unsafe extern "efiapi" fn(u32, usize, *mut *mut c_void) -> EfiStatus;
pub type EfiFreePool = unsafe extern "efiapi" fn(*mut c_void) -> EfiStatus;
pub type EfiCreateEvent =
    unsafe extern "efiapi" fn(u32, usize, *mut c_void, *mut EfiEvent) -> EfiStatus;
pub type EfiSetTimer = unsafe extern "efiapi" fn(EfiEvent, u32, u64) -> EfiStatus;
pub type EfiWaitForEvent = unsafe extern "efiapi" fn(usize, *mut EfiEvent, *mut usize) -> EfiStatus;
pub type EfiSignalEvent = unsafe extern "efiapi" fn(EfiEvent) -> EfiStatus;
pub type EfiCloseEvent = unsafe extern "efiapi" fn(EfiEvent) -> EfiStatus;
pub type EfiCheckEvent = unsafe extern "efiapi" fn(EfiEvent) -> EfiStatus;
pub type EfiInstallProtocolInterface =
    unsafe extern "efiapi" fn(*mut EfiHandle, *mut Guid, u32, *mut c_void) -> EfiStatus;
pub type EfiReinstallProtocolInterface =
    unsafe extern "efiapi" fn(EfiHandle, *mut Guid, *mut c_void, *mut c_void) -> EfiStatus;
pub type EfiUninstallProtocolInterface =
    unsafe extern "efiapi" fn(EfiHandle, *mut Guid, *mut c_void) -> EfiStatus;
pub type EfiHandleProtocol =
    unsafe extern "efiapi" fn(EfiHandle, *mut Guid, *mut *mut c_void) -> EfiStatus;
pub type EfiRegisterProtocolNotify =
    unsafe extern "efiapi" fn(*mut Guid, EfiEvent, *mut *mut c_void) -> EfiStatus;
pub type EfiLocateHandle =
    unsafe extern "efiapi" fn(u32, *mut Guid, *mut c_void, *mut usize, *mut EfiHandle) -> EfiStatus;
pub type EfiLocateDevicePath =
    unsafe extern "efiapi" fn(*mut Guid, *mut *mut c_void, *mut EfiHandle) -> EfiStatus;
pub type EfiInstallConfigurationTable =
    unsafe extern "efiapi" fn(*mut Guid, *mut c_void) -> EfiStatus;
pub type EfiImageLoad = unsafe extern "efiapi" fn(
    Boolean,
    EfiHandle,
    *mut c_void,
    *mut c_void,
    usize,
    *mut EfiHandle,
) -> EfiStatus;
pub type EfiImageStart =
    unsafe extern "efiapi" fn(EfiHandle, *mut usize, *mut *mut Char16) -> EfiStatus;
pub type EfiExit = unsafe extern "efiapi" fn(EfiHandle, EfiStatus, usize, *mut Char16) -> EfiStatus;
pub type EfiImageUnload = unsafe extern "efiapi" fn(EfiHandle) -> EfiStatus;
pub type EfiExitBootServices = unsafe extern "efiapi" fn(EfiHandle, usize) -> EfiStatus;
pub type EfiGetNextMonotonicCount = unsafe extern "efiapi" fn(*mut u64) -> EfiStatus;
pub type EfiStall = unsafe extern "efiapi" fn(usize) -> EfiStatus;
pub type EfiSetWatchdogTimer =
    unsafe extern "efiapi" fn(usize, u64, usize, *mut Char16) -> EfiStatus;
pub type EfiConnectController =
    unsafe extern "efiapi" fn(EfiHandle, *mut EfiHandle, *mut c_void, Boolean) -> EfiStatus;
pub type EfiDisconnectController =
    unsafe extern "efiapi" fn(EfiHandle, EfiHandle, EfiHandle) -> EfiStatus;
pub type EfiOpenProtocol = unsafe extern "efiapi" fn(
    EfiHandle,
    *mut Guid,
    *mut *mut c_void,
    EfiHandle,
    EfiHandle,
    u32,
) -> EfiStatus;
pub type EfiCloseProtocol =
    unsafe extern "efiapi" fn(EfiHandle, *mut Guid, EfiHandle, EfiHandle) -> EfiStatus;
pub type EfiOpenProtocolInformation =
    unsafe extern "efiapi" fn(EfiHandle, *mut Guid, *mut *mut c_void, *mut usize) -> EfiStatus;
pub type EfiProtocolsPerHandle =
    unsafe extern "efiapi" fn(EfiHandle, *mut *mut *mut Guid, *mut usize) -> EfiStatus;
pub type EfiLocateHandleBuffer = unsafe extern "efiapi" fn(
    u32,
    *mut Guid,
    *mut c_void,
    *mut usize,
    *mut *mut EfiHandle,
) -> EfiStatus;
pub type EfiLocateProtocol =
    unsafe extern "efiapi" fn(*mut Guid, *mut c_void, *mut *mut c_void) -> EfiStatus;
pub type EfiCalculateCrc32 = unsafe extern "efiapi" fn(*mut c_void, usize, *mut u32) -> EfiStatus;
pub type EfiCopyMem = unsafe extern "efiapi" fn(*mut c_void, *const c_void, usize);
pub type EfiSetMem = unsafe extern "efiapi" fn(*mut c_void, usize, u8);
pub type EfiCreateEventEx =
    unsafe extern "efiapi" fn(u32, usize, *mut c_void, *mut Guid, *mut EfiEvent) -> EfiStatus;
pub type EfiGetVariable = unsafe extern "efiapi" fn(
    *mut Char16,
    *mut Guid,
    *mut u32,
    *mut usize,
    *mut c_void,
) -> EfiStatus;

#[repr(C)]
pub struct EfiBootServices {
    pub hdr: EfiTableHeader,
    pub raise_tpl: EfiRaiseTpl,
    pub restore_tpl: EfiRestoreTpl,
    pub allocate_pages: EfiAllocatePages,
    pub free_pages: EfiFreePages,
    pub get_memory_map: EfiGetMemoryMap,
    pub allocate_pool: EfiAllocatePool,
    pub free_pool: EfiFreePool,
    pub create_event: EfiCreateEvent,
    pub set_timer: EfiSetTimer,
    pub wait_for_event: EfiWaitForEvent,
    pub signal_event: EfiSignalEvent,
    pub close_event: EfiCloseEvent,
    pub check_event: EfiCheckEvent,
    pub install_protocol_interface: EfiInstallProtocolInterface,
    pub reinstall_protocol_interface: EfiReinstallProtocolInterface,
    pub uninstall_protocol_interface: EfiUninstallProtocolInterface,
    pub handle_protocol: EfiHandleProtocol,
    pub reserved: *mut c_void,
    pub register_protocol_notify: EfiRegisterProtocolNotify,
    pub locate_handle: EfiLocateHandle,
    pub locate_device_path: EfiLocateDevicePath,
    pub install_configuration_table: EfiInstallConfigurationTable,
    pub load_image: EfiImageLoad,
    pub start_image: EfiImageStart,
    pub exit: EfiExit,
    pub unload_image: EfiImageUnload,
    pub exit_boot_services: EfiExitBootServices,
    pub get_next_monotonic_count: EfiGetNextMonotonicCount,
    pub stall: EfiStall,
    pub set_watchdog_timer: EfiSetWatchdogTimer,
    pub connect_controller: EfiConnectController,
    pub disconnect_controller: EfiDisconnectController,
    pub open_protocol: EfiOpenProtocol,
    pub close_protocol: EfiCloseProtocol,
    pub open_protocol_information: EfiOpenProtocolInformation,
    pub protocols_per_handle: EfiProtocolsPerHandle,
    pub locate_handle_buffer: EfiLocateHandleBuffer,
    pub locate_protocol: EfiLocateProtocol,
    pub install_multiple_protocol_interfaces:
        unsafe extern "efiapi" fn(*mut EfiHandle, ...) -> EfiStatus,
    pub uninstall_multiple_protocol_interfaces:
        unsafe extern "efiapi" fn(EfiHandle, ...) -> EfiStatus,
    pub calculate_crc32: EfiCalculateCrc32,
    pub copy_mem: EfiCopyMem,
    pub set_mem: EfiSetMem,
    pub create_event_ex: EfiCreateEventEx,
}

pub type EfiResetSystem = unsafe extern "efiapi" fn(u32, EfiStatus, usize, *mut c_void);

#[repr(C)]
pub struct EfiRuntimeServices {
    pub hdr: EfiTableHeader,
    pub get_time: *mut c_void,
    pub set_time: *mut c_void,
    pub get_wakeup_time: *mut c_void,
    pub set_wakeup_time: *mut c_void,
    pub set_virtual_address_map: *mut c_void,
    pub convert_pointer: *mut c_void,
    pub get_variable: EfiGetVariable,
    pub get_next_variable_name: *mut c_void,
    pub set_variable: *mut c_void,
    pub get_next_high_monotonic_count: *mut c_void,
    pub reset_system: EfiResetSystem,
    pub update_capsule: *mut c_void,
    pub query_capsule_capabilities: *mut c_void,
    pub query_variable_info: *mut c_void,
}

#[repr(C)]
pub struct EfiSystemTable {
    pub hdr: EfiTableHeader,
    pub firmware_vendor: *mut Char16,
    pub firmware_revision: u32,
    pub console_in_handle: EfiHandle,
    pub con_in: *mut EfiSimpleTextInputProtocol,
    pub console_out_handle: EfiHandle,
    pub con_out: *mut EfiSimpleTextOutputProtocol,
    pub standard_error_handle: EfiHandle,
    pub std_err: *mut EfiSimpleTextOutputProtocol,
    pub runtime_services: *mut EfiRuntimeServices,
    pub boot_services: *mut EfiBootServices,
    pub number_of_table_entries: usize,
    pub configuration_table: *mut EfiConfigurationTable,
}

#[repr(C)]
pub struct EfiLoadedImageProtocol {
    pub revision: u32,
    pub parent_handle: EfiHandle,
    pub system_table: *mut EfiSystemTable,
    pub device_handle: EfiHandle,
    pub file_path: *mut c_void,
    pub reserved: *mut c_void,
    pub load_options_size: u32,
    pub load_options: *mut c_void,
    pub image_base: *mut c_void,
    pub image_size: u64,
    pub image_code_type: u32,
    pub image_data_type: u32,
    pub unload: unsafe extern "efiapi" fn(EfiHandle) -> EfiStatus,
}

#[repr(C)]
pub struct EfiFileProtocol {
    pub revision: u64,
    pub open: unsafe extern "efiapi" fn(
        *mut Self,
        *mut *mut EfiFileProtocol,
        *const Char16,
        u64,
        u64,
    ) -> EfiStatus,
    pub close: unsafe extern "efiapi" fn(*mut Self) -> EfiStatus,
    pub delete: unsafe extern "efiapi" fn(*mut Self) -> EfiStatus,
    pub read: unsafe extern "efiapi" fn(*mut Self, *mut usize, *mut c_void) -> EfiStatus,
    pub write: unsafe extern "efiapi" fn(*mut Self, *mut usize, *const c_void) -> EfiStatus,
    pub get_position: unsafe extern "efiapi" fn(*mut Self, *mut u64) -> EfiStatus,
    pub set_position: unsafe extern "efiapi" fn(*mut Self, u64) -> EfiStatus,
    pub get_info:
        unsafe extern "efiapi" fn(*mut Self, *mut Guid, *mut usize, *mut c_void) -> EfiStatus,
    pub set_info: unsafe extern "efiapi" fn(*mut Self, *mut Guid, usize, *mut c_void) -> EfiStatus,
    pub flush: unsafe extern "efiapi" fn(*mut Self) -> EfiStatus,
}

#[repr(C)]
pub struct EfiFileInfo {
    pub size: u64,
    pub file_size: u64,
    pub physical_size: u64,
    pub create_time: EfiTime,
    pub last_access_time: EfiTime,
    pub modification_time: EfiTime,
    pub attribute: u64,
}

pub const EFI_FILE_MODE_READ: u64 = 0x0000_0000_0000_0001;

#[repr(C)]
pub struct EfiSimpleFileSystemProtocol {
    pub revision: u64,
    pub open_volume: unsafe extern "efiapi" fn(*mut Self, *mut *mut EfiFileProtocol) -> EfiStatus,
}

pub const PIXEL_RED_GREEN_BLUE_RESERVED_8BIT: u32 = 0;
pub const PIXEL_BLUE_GREEN_RED_RESERVED_8BIT: u32 = 1;
pub const PIXEL_BIT_MASK: u32 = 2;
pub const PIXEL_BLT_ONLY: u32 = 3;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct EfiPixelBitmask {
    pub red_mask: u32,
    pub green_mask: u32,
    pub blue_mask: u32,
    pub reserved_mask: u32,
}

#[repr(C)]
pub struct EfiGraphicsOutputModeInformation {
    pub version: u32,
    pub horizontal_resolution: u32,
    pub vertical_resolution: u32,
    pub pixel_format: u32,
    pub pixel_information: EfiPixelBitmask,
    pub pixels_per_scan_line: u32,
}

#[repr(C)]
pub struct EfiGraphicsOutputProtocolMode {
    pub max_mode: u32,
    pub mode: u32,
    pub info: *mut EfiGraphicsOutputModeInformation,
    pub size_of_info: usize,
    pub frame_buffer_base: u64,
    pub frame_buffer_size: usize,
}

#[repr(C)]
pub struct EfiGraphicsOutputProtocol {
    pub query_mode: unsafe extern "efiapi" fn(
        *mut Self,
        u32,
        *mut usize,
        *mut *mut EfiGraphicsOutputModeInformation,
    ) -> EfiStatus,
    pub set_mode: unsafe extern "efiapi" fn(*mut Self, u32) -> EfiStatus,
    pub blt: unsafe extern "efiapi" fn(
        *mut Self,
        *mut c_void,
        u32,
        usize,
        usize,
        usize,
        usize,
        usize,
        usize,
        usize,
    ) -> EfiStatus,
    pub mode: *mut EfiGraphicsOutputProtocolMode,
}

#[repr(C)]
pub struct RiscvEfiBootProtocol {
    pub revision: u64,
    pub get_boot_hart_id: unsafe extern "efiapi" fn(*mut Self, *mut u64) -> EfiStatus,
}
