// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 PlatypuxOS contributors
use crate::acpi::{self, le16, le32};
use crate::arch::riscv64;
use crate::arch::SmpStarted;
use crate::efi::{self, memory};
use crate::kprint;
use crate::sync::SyncCell;

pub const MAX_APS: usize = 64;

const DEFAULT_STACK: u64 = 16 * 1024;
const MAX_STACK: u64 = 1024 * 1024;

const RV_V: u64 = 1 << 0;
const RV_R: u64 = 1 << 1;
const RV_W: u64 = 1 << 2;
const RV_X: u64 = 1 << 3;
const RV_A: u64 = 1 << 6;
const RV_D: u64 = 1 << 7;

const SBI_HSM: u64 = 0x0048_534D;
const SBI_HSM_HART_START: u64 = 0;

const RHCT_NODE_RINTC: u16 = 0xFFFF;

const D_SATP: u64 = 0;
const D_STACK: u64 = 8;
const D_CPU: u64 = 16;
const D_ENTRY: u64 = 24;
const D_ARG: u64 = 32;
const D_COUNTER: u64 = 40;
const D_COUNTER_SLOT: u64 = 48;

struct State {
    harts: [u64; MAX_APS],
    stack_top: [u64; MAX_APS],
    count: usize,
    tramp_pa: u64,
    data_pa: u64,
    satp: u64,
    entry: u64,
    arg: u64,
    ready: bool,
}

impl State {
    const fn new() -> Self {
        Self {
            harts: [0; MAX_APS],
            stack_top: [0; MAX_APS],
            count: 0,
            tramp_pa: 0,
            data_pa: 0,
            satp: 0,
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

fn rdtime() -> u64 {
    let v: u64;
    unsafe {
        core::arch::asm!("rdtime {}", out(reg) v, options(nomem, nostack));
    }
    v
}

unsafe fn sbi_hart_start(hartid: u64, start: u64, opaque: u64) -> i64 {
    let err: i64;
    let _ret_a1: u64;
    core::arch::asm!(
        "ecall",
        inlateout("a0") hartid as i64 => err,
        inlateout("a1") start => _ret_a1,
        in("a2") opaque,
        in("a6") SBI_HSM_HART_START,
        in("a7") SBI_HSM,
        options(nostack)
    );
    err
}

unsafe fn collect_harts(st: &mut State) {
    let rsdp = efi::tables::rsdp();
    let rhct = acpi::find_table(rsdp, b"RHCT");
    if rhct == 0 {
        kprint!("SMP: no ACPI RHCT\n");
        return;
    }

    let p = rhct as *const u8;
    let len = le32(p.add(4)) as usize;
    let count = le32(p.add(48)) as usize;
    let off = le32(p.add(52)) as usize;
    if len < 56 || off >= len {
        kprint!("SMP: malformed RHCT\n");
        return;
    }

    let mut cur = off;
    for _ in 0..count {
        if cur + 4 > len {
            break;
        }
        let kind = le16(p.add(cur));
        let nlen = le16(p.add(cur + 2)) as usize;
        if nlen < 4 || cur + nlen > len {
            break;
        }
        if kind == RHCT_NODE_RINTC && nlen >= 24 {
            let hart = le32(p.add(cur + 8)) as u64;
            if st.count < MAX_APS && !st.harts[..st.count].contains(&hart) {
                st.harts[st.count] = hart;
                st.count += 1;
            }
        }
        cur += nlen;
    }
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
    st.satp = page_table;
    st.entry = entry;
    st.arg = arg;

    unsafe {
        collect_harts(st);
    }

    let boot = crate::arch::boot_hartid();
    let mut keep = 0usize;
    for i in 0..st.count {
        if st.harts[i] != boot {
            st.harts[keep] = st.harts[i];
            keep += 1;
        }
    }
    st.count = keep;
    if st.count == 0 {
        kprint!("SMP: no secondary hart\n");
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

    let Some(tramp) = memory::alloc_pages(1) else {
        kprint!("SMP: cannot allocate trampoline page\n");
        st.count = 0;
        return;
    };
    let Some(data) = memory::alloc_pages(1) else {
        kprint!("SMP: cannot allocate trampoline data page\n");
        st.count = 0;
        return;
    };
    st.tramp_pa = tramp;
    st.data_pa = data;

    let start = core::ptr::addr_of!(ap_trampoline_start) as u64;
    let end = core::ptr::addr_of!(ap_trampoline_end) as u64;
    let size = end.saturating_sub(start);
    if size == 0 || size > 4096 {
        kprint!("SMP: bad trampoline size {}\n", size);
        st.count = 0;
        return;
    }
    unsafe {
        core::ptr::copy_nonoverlapping(start as *const u8, tramp as *mut u8, size as usize);
        core::ptr::write_bytes(data as *mut u8, 0, 4096);
    }

    let root = (page_table & ((1 << 44) - 1)) << 12;
    if root == 0 || !riscv64::map_identity_4k(root, bits, tramp, RV_V | RV_R | RV_X | RV_A | RV_D) {
        kprint!("SMP: cannot map trampoline page\n");
        st.count = 0;
        return;
    }
    // 跳板切完 satp 还要往数据页的自增槽里写一次，那会儿用的已经是内核的表。
    // 现在这页只是被 RAM 的恒等映射顺带盖住的，显式映射成 RW 不依赖那个前提。
    if !riscv64::map_identity_4k(root, bits, data, RV_V | RV_R | RV_W | RV_A | RV_D) {
        kprint!("SMP: cannot map trampoline data page\n");
        st.count = 0;
        return;
    }

    write64(data + D_SATP, st.satp);
    write64(data + D_ENTRY, st.entry);
    write64(data + D_ARG, st.arg);
    write64(data + D_COUNTER, data + D_COUNTER_SLOT);

    st.ready = true;
    kprint!("SMP: {} AP hart(s) prepared\n", st.count);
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

    let tramp = st.tramp_pa;
    let data = st.data_pa;
    for i in 0..st.count {
        write64(data + D_STACK, st.stack_top[i] & !0xFu64);
        write64(data + D_CPU, i as u64 + 1);
        write64(data + D_ENTRY, st.entry);
        write64(data + D_ARG, st.arg);
        core::sync::atomic::fence(core::sync::atomic::Ordering::SeqCst);

        let err = unsafe { sbi_hart_start(st.harts[i], tramp, data) };
        if err != 0 {
            out.failed += 1;
            continue;
        }

        let deadline = rdtime();
        while read64(data + D_COUNTER_SLOT) <= i as u64 {
            if rdtime().wrapping_sub(deadline) > 10_000_000 {
                break;
            }
            core::hint::spin_loop();
        }
        if read64(data + D_COUNTER_SLOT) > i as u64 {
            out.started += 1;
        } else {
            out.failed += 1;
        }
    }
    out
}
