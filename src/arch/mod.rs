// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 PlatypuxOS contributors
#[cfg(target_arch = "x86_64")]
pub mod x86_64;
#[cfg(target_arch = "riscv64")]
pub mod riscv64;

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
