// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 PlatypuxOS contributors
#[cfg(target_arch = "riscv64")]
pub mod riscv64;
#[cfg(target_arch = "riscv64")]
pub mod riscv64_smp;
#[cfg(target_arch = "x86_64")]
pub mod x86_64;
#[cfg(target_arch = "x86_64")]
pub mod x86_64_smp;

#[derive(Clone, Copy, Default)]
pub struct SmpStarted {
    pub cpus: u64,
    pub started: u64,
    pub failed: u64,
}

#[cfg(target_arch = "x86_64")]
pub const NAME: &str = "x86_64";
#[cfg(target_arch = "riscv64")]
pub const NAME: &str = "riscv64";

pub fn init() {
    #[cfg(target_arch = "x86_64")]
    x86_64::rng_init();
    #[cfg(target_arch = "riscv64")]
    riscv64::rng_init();
}

pub fn rng_available() -> bool {
    #[cfg(target_arch = "x86_64")]
    {
        x86_64::rng_available()
    }
    #[cfg(target_arch = "riscv64")]
    {
        riscv64::rng_available()
    }
}

pub fn random_u64(out: &mut u64) -> i32 {
    #[cfg(target_arch = "x86_64")]
    {
        x86_64::random_u64(out)
    }
    #[cfg(target_arch = "riscv64")]
    {
        riscv64::random_u64(out)
    }
}

pub fn high_half_base(bits: u8) -> u64 {
    #[cfg(target_arch = "x86_64")]
    {
        x86_64::high_half_base(bits)
    }
    #[cfg(target_arch = "riscv64")]
    {
        riscv64::high_half_base(bits)
    }
}

pub fn halt() -> ! {
    #[cfg(target_arch = "x86_64")]
    {
        x86_64::halt()
    }
    #[cfg(target_arch = "riscv64")]
    {
        riscv64::halt()
    }
}

pub fn reboot() -> ! {
    #[cfg(target_arch = "x86_64")]
    {
        x86_64::reboot()
    }
    #[cfg(target_arch = "riscv64")]
    {
        riscv64::reboot()
    }
}

pub fn smp_prepare(page_table: u64, bits: u8, entry: u64, arg: u64, stack_size: u64) {
    #[cfg(target_arch = "x86_64")]
    x86_64_smp::prepare(page_table, bits, entry, arg, stack_size);
    #[cfg(target_arch = "riscv64")]
    riscv64_smp::prepare(page_table, bits, entry, arg, stack_size);
}

pub fn smp_start() -> SmpStarted {
    #[cfg(target_arch = "x86_64")]
    {
        x86_64_smp::start()
    }
    #[cfg(target_arch = "riscv64")]
    {
        riscv64_smp::start()
    }
}

/// 关中断，返回关之前的状态。
pub fn interrupts_off() -> bool {
    #[cfg(target_arch = "x86_64")]
    {
        let flags: u64;
        unsafe {
            core::arch::asm!("pushfq; pop {}", out(reg) flags, options(nomem, preserves_flags));
            core::arch::asm!("cli", options(nomem, nostack, preserves_flags));
        }
        flags & (1 << 9) != 0
    }
    #[cfg(target_arch = "riscv64")]
    {
        let bits: u64;
        unsafe {
            core::arch::asm!("csrr {}, sstatus", out(reg) bits, options(nomem, nostack));
            core::arch::asm!("csrc sstatus, {}", in(reg) 2u64, options(nomem, nostack));
        }
        bits & 2 != 0
    }
}

pub fn interrupts_on() {
    #[cfg(target_arch = "x86_64")]
    unsafe {
        core::arch::asm!("sti", options(nomem, nostack, preserves_flags));
    }
    #[cfg(target_arch = "riscv64")]
    unsafe {
        core::arch::asm!("csrs sstatus, {}", in(reg) 2u64, options(nomem, nostack));
    }
}

pub fn boot_hartid() -> u64 {
    #[cfg(target_arch = "x86_64")]
    {
        x86_64::boot_hartid()
    }
    #[cfg(target_arch = "riscv64")]
    {
        riscv64::boot_hartid()
    }
}
