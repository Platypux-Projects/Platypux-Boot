// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 PlatypuxOS contributors
//!
//! 最小的 PCI 配置空间访问，只为找到并初始化 virtio-gpu。
//!
//! 走 `EFI_PCI_IO_PROTOCOL` 而不是 Root Bridge 的 `Pci.Read`：后者要自己
//! 拼 `(bus, dev, func)` 的地址位，各厂商实现对这个位布局的理解并不统一
//! （OVMF 上按规范拼出来的地址，读回来的是另一个设备）。`PciIo` 是按
//! 设备句柄给的，BDF 由固件自己记着，不会错，顺便还能拿到句柄去
//! `DisconnectController`。

use super::*;
use crate::boot_services;

/// `gEfiPciIoProtocolGuid`
pub const PCI_IO_GUID: Guid = Guid::new(
    0x4cf5_b200,
    0x68b8,
    0x4ca5,
    [0x9e, 0xec, 0xb2, 0x3e, 0x3f, 0x50, 0x02, 0x9a],
);

/// 访问宽度。只用 8/16/32 位，FIFO 那几种（UEFI 给 ISA 设备留的）用不上。
pub type EfiPciWidth = u32;
pub const WIDTH_UINT8: EfiPciWidth = 0;
pub const WIDTH_UINT16: EfiPciWidth = 1;
pub const WIDTH_UINT32: EfiPciWidth = 2;

/// `EFI_PCI_IO_PROTOCOL_CONFIG`：读/写一段配置空间。
/// `Offset` 是 0..255 的寄存器号，不是物理地址。
pub type PciIoConfigAccess = unsafe extern "efiapi" fn(
    *mut EfiPciIoProtocol,
    EfiPciWidth,
    u32,
    usize,
    *mut c_void,
) -> EfiStatus;

/// 一对读/写函数指针。**不是**一个指针——按指针写会让后面每个成员错位
/// 8 字节，`Pci.Read` 就落到别的函数上（读回来的全是垃圾）。
#[repr(C)]
pub struct ConfigAccess {
    pub read: PciIoConfigAccess,
    pub write: PciIoConfigAccess,
}

pub type PciIoGetLocation = unsafe extern "efiapi" fn(
    *mut EfiPciIoProtocol,
    *mut usize, // segment
    *mut usize, // bus
    *mut usize, // device
    *mut usize, // function
) -> EfiStatus;

/// `EFI_PCI_IO_PROTOCOL`。成员顺序照 UEFI 规范写全：只用到 `Pci` 和
/// `GetLocation`，但它们前面那十个成员的位置必须一个不差。
#[repr(C)]
pub struct EfiPciIoProtocol {
    pub poll_mem: *mut c_void,
    pub poll_io: *mut c_void,
    pub mem: ConfigAccess,
    pub io: ConfigAccess,
    pub pci: ConfigAccess,
    pub copy_mem: *mut c_void,
    pub map: *mut c_void,
    pub unmap: *mut c_void,
    pub allocate_buffer: *mut c_void,
    pub free_buffer: *mut c_void,
    pub flush: *mut c_void,
    pub get_location: PciIoGetLocation,
    pub attributes: *mut c_void,
    pub get_bar_attributes: *mut c_void,
    pub set_bar_attributes: *mut c_void,
    pub rom_size: u64,
    pub rom_image: *mut c_void,
}

/// 一个 PCI 设备的配置空间访问器。
pub struct Config {
    io: *mut EfiPciIoProtocol,
    handle: EfiHandle,
    seg: usize,
    bus: usize,
    dev: usize,
    func: usize,
}

impl Config {
    /// 在总线上按 vendor/device 找设备。命中第一个就返回。
    pub fn find(vendor: u16, device: u16) -> Option<Config> {
        let bs = boot_services()?;
        let mut guid = PCI_IO_GUID;
        let mut handles: *mut EfiHandle = core::ptr::null_mut();
        let mut count: usize = 0;
        let status = unsafe {
            (bs.locate_handle_buffer)(
                EFI_LOCATE_BY_PROTOCOL,
                &mut guid,
                core::ptr::null_mut(),
                &mut count,
                &mut handles,
            )
        };
        if failed(status) || handles.is_null() {
            return None;
        }

        let mut found = None;
        for i in 0..count {
            let handle = unsafe { *handles.add(i) };
            let mut io: *mut EfiPciIoProtocol = core::ptr::null_mut();
            let ok = unsafe {
                (bs.handle_protocol)(handle, &mut guid, &mut io as *mut _ as *mut *mut c_void)
            };
            if failed(ok) || io.is_null() {
                continue;
            }
            let (mut seg, mut bus, mut dev, mut func) = (0usize, 0usize, 0usize, 0usize);
            let ok = unsafe { ((*io).get_location)(io, &mut seg, &mut bus, &mut dev, &mut func) };
            if failed(ok) {
                continue;
            }
            let c = Config {
                io,
                handle,
                seg,
                bus,
                dev,
                func,
            };
            if c.vendor() == vendor && c.device() == device {
                found = Some(c);
                break;
            }
        }

        unsafe { (bs.free_pool)(handles as *mut c_void) };
        found
    }

    pub fn bdf(&self) -> (usize, usize, usize) {
        (self.bus, self.dev, self.func)
    }

    pub fn segment(&self) -> usize {
        self.seg
    }

    pub fn read32(&self, reg: u8) -> Option<u32> {
        let mut v: u32 = 0;
        let status = unsafe {
            ((*self.io).pci.read)(
                self.io,
                WIDTH_UINT32,
                reg as u32 & 0xfc,
                1,
                &mut v as *mut u32 as *mut c_void,
            )
        };
        if failed(status) {
            None
        } else {
            Some(v)
        }
    }

    pub fn read16(&self, reg: u8) -> Option<u16> {
        // 宽度 16 的访问要按 32 位对齐读，回来再取那半个字。
        self.read32(reg).map(|v| {
            if reg & 2 == 0 {
                v as u16
            } else {
                (v >> 16) as u16
            }
        })
    }

    pub fn read8(&self, reg: u8) -> Option<u8> {
        self.read32(reg).map(|v| (v >> ((reg & 3) * 8)) as u8)
    }

    pub fn write32(&self, reg: u8, value: u32) -> bool {
        let status = unsafe {
            ((*self.io).pci.write)(
                self.io,
                WIDTH_UINT32,
                reg as u32 & 0xfc,
                1,
                &value as *const u32 as *mut c_void,
            )
        };
        !failed(status)
    }

    /// 读 16 位字段并写回（只改这半个字，另外半个原样保留）。
    pub fn write16(&self, reg: u8, value: u16) -> bool {
        let Some(old) = self.read32(reg) else {
            return false;
        };
        let merged = if reg & 2 == 0 {
            (old & 0xffff_0000) | value as u32
        } else {
            (old & 0x0000_ffff) | ((value as u32) << 16)
        };
        self.write32(reg, merged)
    }

    pub fn vendor(&self) -> u16 {
        self.read32(0x00).map(|v| v as u16).unwrap_or(0xffff)
    }

    pub fn device(&self) -> u16 {
        self.read32(0x00)
            .map(|v| (v >> 16) as u16)
            .unwrap_or(0xffff)
    }

    /// 读一个 BAR 的地址。返回 (物理地址, 是不是 I/O 空间, 是不是 64 位)。
    pub fn bar(&self, index: u8) -> Option<(u64, bool, bool)> {
        if index >= 6 {
            return None;
        }
        let reg = 0x10 + index * 4;
        let low = self.read32(reg)?;
        if low & 1 != 0 {
            return Some(((low & !3) as u64, true, false));
        }
        let is_64 = low & 0x4 != 0;
        let mut addr = (low & !0xf) as u64;
        if is_64 {
            let high = self.read32(reg + 4)?;
            addr |= (high as u64) << 32;
        }
        Some((addr, false, is_64))
    }

    /// 打开 memory 空间解码和 bus master。固件通常已经开过了，但我们要
    /// 自己发 DMA（virtqueue 和扫描输出都是设备读写客户机内存）。
    pub fn enable_bus_master(&self) {
        if let Some(cmd) = self.read16(0x04) {
            // bit1 = memory space，bit2 = bus master
            self.write16(0x04, cmd | 0x6);
        }
    }

    /// 让固件挂在这个设备上的驱动断开。
    ///
    /// 为什么要这一步：固件可能已经用自己那份 virtio-gpu 驱动把设备
    /// 初始化到 `DRIVER_OK` 了（OVMF 的 VirtioGpuDxe 就是这样，即使它
    /// 因为没显示器而没做出 GOP）。我们随后复位设备，那个驱动还挂着定时器
    /// 和未完成的命令，一超时它就在固件的 `CpuDeadLoop()` 里转圈——屏幕
    /// 和串口一起停在那里，看起来像我们的驱动死机了。
    ///
    /// 断开之后驱动自己的 `Stop()` 会收掉事件、关掉队列，我们再接管就干净了。
    pub fn detach_driver(&self) -> bool {
        let Some(bs) = boot_services() else {
            return false;
        };
        !failed(unsafe {
            (bs.disconnect_controller)(self.handle, core::ptr::null_mut(), core::ptr::null_mut())
        })
    }
}
