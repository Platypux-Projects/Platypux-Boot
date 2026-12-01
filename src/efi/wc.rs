// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 PlatypuxOS contributors
//!
//! 把帧缓冲的缓存属性从 UC 换成 WC（write-combining）。
//!
//! 固件按惯例把显存映射成 UC：写一个像素就是一次总线事务，画一整屏文字
//! 要发几十万次。换成 WC 之后 CPU 会把相邻写合并成 64 字节的突发，同样的
//! 画面快一个数量级——尤其是 4K 分辨率下。
//!
//! 改属性的正道是 CPU 架构协议：它负责 MTRR/PAT（x86）或页表属性
//! （riscv64 + Svpbmt）。直接写 MTRR 是不行的：固件已经把这段范围按 UC
//! 记在 MTRR 里，得由它自己拆。

use super::*;
use crate::boot_services;
use core::sync::atomic::{AtomicU8, Ordering};

/// 0 = 还没试过，1 = WC 生效，2 = 仍然是 UC。
static STATE: AtomicU8 = AtomicU8::new(0);

/// 帧缓冲现在是不是写合并的。排障时值得打出来：UC 下画一整屏会明显卡。
pub fn enabled() -> bool {
    STATE.load(Ordering::Relaxed) == 1
}

/// `gEfiCpuArchProtocolGuid`
pub const CPU_ARCH_GUID: Guid = Guid::new(
    0x26ba_ccb1,
    0x6f42,
    0x11d4,
    [0xbc, 0xe7, 0x00, 0x80, 0xc7, 0x3c, 0x88, 0x81],
);

/// `EFI_MEMORY_WC`：写合并。
pub const EFI_MEMORY_WC: u64 = 0x2;

/// 只用前两个成员。EDK2 的 `EFI_CPU_ARCH_PROTOCOL` 就是这样开头的
/// （FlushDataCache、SetMemoryAttributes），后面的定时器成员我们用不上。
#[repr(C)]
pub struct EfiCpuArchProtocol {
    pub flush_data_cache: unsafe extern "efiapi" fn(*mut Self, u64, u64) -> EfiStatus,
    pub set_memory_attributes: unsafe extern "efiapi" fn(*mut Self, u64, u64, u64) -> EfiStatus,
}

/// 把 `[base, base+len)` 设成写合并。失败时调用方保持原样（UC）即可，
/// 功能不受影响，只是慢。
pub fn set_write_combining(base: u64, len: u64) -> Result<(), EfiStatus> {
    if len == 0 {
        return Err(EFI_INVALID_PARAMETER);
    }
    let Some(bs) = boot_services() else {
        return Err(EFI_NOT_FOUND);
    };
    let mut guid = CPU_ARCH_GUID;
    let mut cpu: *mut EfiCpuArchProtocol = core::ptr::null_mut();
    let status = unsafe {
        (bs.locate_protocol)(
            &mut guid,
            core::ptr::null_mut(),
            &mut cpu as *mut _ as *mut *mut core::ffi::c_void,
        )
    };
    if failed(status) {
        return Err(status);
    }
    if cpu.is_null() {
        return Err(EFI_NOT_FOUND);
    }

    // 属性按页生效，两端各对齐一下，别让最后一行像素落在范围外。
    const PAGE: u64 = 4096;
    let start = base & !(PAGE - 1);
    let end = (base + len + PAGE - 1) & !(PAGE - 1);

    // 先按失败记，成功了再翻过来：中途任何一条 return 都不会留下假的好消息。
    STATE.store(2, Ordering::Relaxed);
    let status = unsafe { ((*cpu).set_memory_attributes)(cpu, start, end - start, EFI_MEMORY_WC) };
    if failed(status) {
        return Err(status);
    }
    STATE.store(1, Ordering::Relaxed);
    Ok(())
}
