// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 PlatypuxOS contributors
use crate::acpi;
use crate::arch::x86_64;
use crate::arch::SmpStarted;
use crate::efi::{self, memory};
use crate::kprint;
use crate::sync::SyncCell;

pub const MAX_APS: usize = 64;

const TRAMPOLINE_PA: u64 = 0x8000;
const DATA_PA: u64 = 0x9000;
const DEFAULT_STACK: u64 = 16 * 1024;
const MAX_STACK: u64 = 1024 * 1024;

const D_CR4: u64 = DATA_PA;
const D_CR3: u64 = DATA_PA + 0x08;
const D_STACK: u64 = DATA_PA + 0x10;
const D_CPU: u64 = DATA_PA + 0x18;
const D_ARG: u64 = DATA_PA + 0x20;
const D_ONLINE: u64 = DATA_PA + 0x28;
const D_ENTRY: u64 = DATA_PA + 0x30;
const D_CR0: u64 = DATA_PA + 0x38;

const PTE_P: u64 = 1 << 0;
const PTE_W: u64 = 1 << 1;
const PTE_PWT: u64 = 1 << 3;
const PTE_PCD: u64 = 1 << 4;
const PTE_NX: u64 = 1 << 63;

const LAPIC_DEFAULT: u64 = 0xFEE0_0000;
const MSR_APIC_BASE: u32 = 0x1B;
const MSR_X2APIC_ID: u32 = 0x802;
const MSR_X2APIC_ICR: u32 = 0x830;

struct State {
    apic: [u32; MAX_APS],
    stack_top: [u64; MAX_APS],
    count: usize,
    lapic: u64,
    x2apic: bool,
    cr3: u64,
    cr4: u64,
    cr0: u64,
    cycles_per_ms: u64,
    entry: u64,
    arg: u64,
    ready: bool,
}

impl State {
    const fn new() -> Self {
        Self {
            apic: [0; MAX_APS],
            stack_top: [0; MAX_APS],
            count: 0,
            lapic: 0,
            x2apic: false,
            cr3: 0,
            cr4: 0,
            cr0: 0,
            cycles_per_ms: 0,
            entry: 0,
            arg: 0,
            ready: false,
        }
    }
}

static ST: SyncCell<State> = SyncCell::new(State::new());

extern "C" {
    static ap_trampoline_start: u8;
    static ap_trampoline_end: u8;
}

fn rdmsr(msr: u32) -> u64 {
    let lo: u32;
    let hi: u32;
    unsafe {
        core::arch::asm!("rdmsr", in("ecx") msr, out("eax") lo, out("edx") hi, options(nomem, nostack));
    }
    ((hi as u64) << 32) | lo as u64
}

fn wrmsr(msr: u32, value: u64) {
    unsafe {
        core::arch::asm!(
            "wrmsr",
            in("ecx") msr,
            in("eax") value as u32,
            in("edx") (value >> 32) as u32,
            options(nomem, nostack)
        );
    }
}

fn read_cr4() -> u64 {
    let v: u64;
    unsafe {
        core::arch::asm!("mov {}, cr4", out(reg) v, options(nomem, nostack, preserves_flags));
    }
    v
}

fn read_cr0() -> u64 {
    let v: u64;
    unsafe {
        core::arch::asm!("mov {}, cr0", out(reg) v, options(nomem, nostack, preserves_flags));
    }
    v
}

fn rdtsc() -> u64 {
    let lo: u32;
    let hi: u32;
    unsafe {
        core::arch::asm!("rdtsc", out("eax") lo, out("edx") hi, options(nomem, nostack));
    }
    ((hi as u64) << 32) | lo as u64
}

fn spin_until(start: u64, cycles: u64) {
    while rdtsc().wrapping_sub(start) < cycles {
        core::hint::spin_loop();
    }
}

fn delay_us(cycles_per_ms: u64, us: u64) {
    if cycles_per_ms == 0 {
        return;
    }
    let cycles = (cycles_per_ms / 1000).max(1) * us;
    spin_until(rdtsc(), cycles);
}

fn delay_ms(cycles_per_ms: u64, ms: u64) {
    if cycles_per_ms == 0 {
        return;
    }
    spin_until(rdtsc(), cycles_per_ms * ms);
}

fn calibrate() -> u64 {
    let Some(bs) = crate::boot_services() else {
        return 0;
    };
    let t0 = rdtsc();
    unsafe {
        (bs.stall)(1000);
    }
    let t1 = rdtsc();
    t1.wrapping_sub(t0).max(1)
}

fn push_apic(st: &mut State, id: u32) {
    if st.count >= MAX_APS || st.apic[..st.count].contains(&id) {
        return;
    }
    st.apic[st.count] = id;
    st.count += 1;
}

unsafe fn parse_madt(madt: u64, st: &mut State) -> bool {
    let p = madt as *const u8;
    let len = acpi::le32(p.add(4)) as usize;
    if len < 44 {
        return false;
    }
    let base = acpi::le32(p.add(36)) as u64;
    st.lapic = if base == 0 { LAPIC_DEFAULT } else { base };

    let mut off = 44usize;
    while off + 2 <= len {
        let kind = *p.add(off);
        let elen = *p.add(off + 1) as usize;
        if elen < 2 || off + elen > len {
            break;
        }
        match kind {
            0 if elen >= 8 => {
                let id = *p.add(off + 3) as u32;
                if acpi::le32(p.add(off + 4)) & 1 != 0 {
                    push_apic(st, id);
                }
            }
            9 if elen >= 16 => {
                let id = acpi::le32(p.add(off + 4));
                if acpi::le32(p.add(off + 8)) & 1 != 0 {
                    push_apic(st, id);
                }
            }
            _ => {}
        }
        off += elen;
    }
    true
}

fn bsp_apic_id(st: &State) -> u32 {
    if st.x2apic {
        rdmsr(MSR_X2APIC_ID) as u32
    } else {
        unsafe { (core::ptr::read_volatile((st.lapic + 0x20) as *const u32) >> 24) as u32 }
    }
}

unsafe fn icr_write(st: &State, dest: u32, low: u32) {
    if st.x2apic {
        // ICR 在 x2APIC 下就是一个 64 位 MSR 0x830，目的核在它的高 32 位。
        // 别拆成 0x831 再写一次：那不是一个有定义的 MSR，真机上直接 #GP。
        wrmsr(MSR_X2APIC_ICR, ((dest as u64) << 32) | low as u64);
        while rdmsr(MSR_X2APIC_ICR) & (1 << 12) != 0 {
            core::hint::spin_loop();
        }
    } else {
        let base = st.lapic;
        core::ptr::write_volatile((base + 0x310) as *mut u32, dest << 24);
        core::ptr::write_volatile((base + 0x300) as *mut u32, low);
        while core::ptr::read_volatile((base + 0x300) as *const u32) & (1 << 12) != 0 {
            core::hint::spin_loop();
        }
    }
}

unsafe fn send_init(st: &State, dest: u32) {
    icr_write(st, dest, 0x0000_C500);
}

unsafe fn send_sipi(st: &State, dest: u32, vector: u8) {
    icr_write(st, dest, 0x0000_C600 | vector as u32);
}

fn write64(addr: u64, value: u64) {
    unsafe {
        core::ptr::write_volatile(addr as *mut u64, value);
    }
}

fn read64(addr: u64) -> u64 {
    unsafe { core::ptr::read_volatile(addr as *const u64) }
}

pub fn prepare(page_table: u64, bits: u8, entry: u64, arg: u64, stack_size: u64) {
    let st = unsafe { ST.as_mut() };
    *st = State::new();
    st.cr3 = page_table;
    st.cr4 = read_cr4();
    st.cr0 = read_cr0();
    st.entry = entry;
    st.arg = arg;

    let rsdp = efi::tables::rsdp();
    let madt = unsafe { acpi::find_table(rsdp, b"APIC") };
    if madt == 0 {
        kprint!("SMP: no ACPI MADT, APs not started\n");
        return;
    }

    st.x2apic = rdmsr(MSR_APIC_BASE) & (1 << 10) != 0;
    if !unsafe { parse_madt(madt, st) } {
        kprint!("SMP: malformed MADT, APs not started\n");
        return;
    }

    let bsp = bsp_apic_id(st);
    let mut keep = 0usize;
    for i in 0..st.count {
        if st.apic[i] != bsp {
            st.apic[keep] = st.apic[i];
            keep += 1;
        }
    }
    st.count = keep;
    if st.count == 0 {
        kprint!("SMP: no AP in MADT\n");
        return;
    }

    let bytes = if stack_size == 0 {
        DEFAULT_STACK
    } else {
        stack_size.min(MAX_STACK).saturating_add(0xFFF) & !0xFFFu64
    };
    let pages = bytes.div_ceil(4096);
    for i in 0..st.count {
        let Some(base) = memory::alloc_pages(pages) else {
            kprint!("SMP: cannot allocate AP stack\n");
            st.count = 0;
            return;
        };
        st.stack_top[i] = base + pages * 4096;
    }

    // 跳板页和数据页必须落在 1 MiB 以下（SIPI 向量只有 8 位），而且必须是
    // 我们自己的内存。不先 AllocateAddress 就直接写，固件有可能在这段窗口里
    // 把它挪作他用，最终 memmap 里也不会算在 LoaderData 上。
    match memory::alloc_pages_at(TRAMPOLINE_PA, 2) {
        Some(a) if a == TRAMPOLINE_PA => {}
        _ => {
            kprint!("SMP: cannot reserve page at {:#x}\n", TRAMPOLINE_PA);
            st.count = 0;
            return;
        }
    }

    let start = core::ptr::addr_of!(ap_trampoline_start) as u64;
    let end = core::ptr::addr_of!(ap_trampoline_end) as u64;
    let size = end.saturating_sub(start);
    if size == 0 || size > 4096 {
        kprint!("SMP: bad trampoline size {}\n", size);
        st.count = 0;
        return;
    }
    memory::zero(DATA_PA, 4096);
    unsafe {
        core::ptr::copy_nonoverlapping(start as *const u8, TRAMPOLINE_PA as *mut u8, size as usize);
    }

    if !x86_64::map_identity_4k(page_table, bits, TRAMPOLINE_PA, PTE_P) {
        kprint!("SMP: cannot map trampoline page\n");
        st.count = 0;
        return;
    }
    let lapic_page = st.lapic & !0xFFF;
    if !x86_64::map_identity_4k(
        page_table,
        bits,
        lapic_page,
        PTE_P | PTE_W | PTE_PCD | PTE_PWT | PTE_NX,
    ) {
        kprint!("SMP: cannot map LAPIC page\n");
        st.count = 0;
        return;
    }

    st.cycles_per_ms = calibrate();
    write64(D_CR0, st.cr0);
    write64(D_CR4, st.cr4);
    write64(D_CR3, st.cr3);
    st.ready = true;
    kprint!("SMP: {} AP(s) prepared, lapic {:#x}\n", st.count, st.lapic);
}

pub fn start() -> SmpStarted {
    let st = unsafe { ST.as_mut() };
    let mut out = SmpStarted {
        cpus: st.count as u64,
        started: 0,
        failed: 0,
    };
    if !st.ready || st.entry == 0 {
        return out;
    }

    // 退出 BootServices 之后 IDT 已经作废，但 UEFI 只保证关掉 8254，别的
    // 中断源（LAPIC 定时器、别处仍 armed 的设备）还可能把 CPU 拽进一个
    // 不存在的处理程序。发 IPI 之前先把中断关掉。
    unsafe {
        core::arch::asm!("cli", options(nomem, nostack, preserves_flags));
    }

    // 从这里开始要写 ICR，先切到我们自己建的表：LAPIC 页在那张表里是 UC，
    // 固件那张表的属性不可知，缓存住的 ICR 写请求在真机上可能一直落不到 APIC。
    // 加载器的代码、数据、栈在这张表里都是有的（build_page_tables 建过），
    // 所以切完还能继续用当前的栈。
    unsafe {
        core::arch::asm!(
            "mov cr3, {}",
            in(reg) st.cr3,
            options(nostack, preserves_flags)
        );
    }

    let vector = (TRAMPOLINE_PA >> 12) as u8;
    let cpm = st.cycles_per_ms;
    for i in 0..st.count {
        let dest = st.apic[i];
        write64(D_CR4, st.cr4);
        write64(D_CR3, st.cr3);
        write64(D_STACK, st.stack_top[i] & !0xFu64);
        write64(D_CPU, i as u64 + 1);
        write64(D_ARG, st.arg);
        write64(D_ENTRY, st.entry);

        unsafe {
            send_init(st, dest);
        }
        delay_ms(cpm, 10);
        unsafe {
            send_sipi(st, dest, vector);
        }
        delay_us(cpm, 200);
        if read64(D_ONLINE) <= i as u64 {
            unsafe {
                send_sipi(st, dest, vector);
            }
        }

        if wait_online(i, cpm) {
            out.started += 1;
        } else {
            out.failed += 1;
        }
    }
    out
}

/// 等第 i 个 AP 把上线计数推到 i+1。TSC 没标定出来时退化成固定圈数忙等：
/// 无限等下去会卡死整机，而 AP 起不来本来就是起不来，报失败比挂住有用。
fn wait_online(i: usize, cpm: u64) -> bool {
    let deadline = rdtsc();
    let mut spins = 0u64;
    while read64(D_ONLINE) <= i as u64 {
        if cpm != 0 {
            if rdtsc().wrapping_sub(deadline) > cpm * 1000 {
                return false;
            }
        } else {
            spins += 1;
            if spins > 50_000_000 {
                return false;
            }
        }
        core::hint::spin_loop();
    }
    true
}
