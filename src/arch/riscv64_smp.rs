// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 PlatypuxOS contributors
use crate::acpi::{self, le16, le32, le64};
use crate::arch::riscv64;
use crate::arch::riscv64::{fdt_be32, FDT_BEGIN_NODE, FDT_END_NODE, FDT_MAGIC, FDT_NOP, FDT_PROP};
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
    timebase: u64,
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
            timebase: 0,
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

fn push_hart(st: &mut State, hart: u64) {
    if st.count < MAX_APS && !st.harts[..st.count].contains(&hart) {
        st.harts[st.count] = hart;
        st.count += 1;
    }
}

unsafe fn parse_rhct(rhct: u64, st: &mut State) -> u64 {
    let p = rhct as *const u8;
    let len = le32(p.add(4)) as usize;
    if len < 56 {
        kprint!("SMP: malformed RHCT\n");
        return 0;
    }
    // 表头 offset 40 是 time_base_freq（36 字节 ACPI 头 + 4 字节 reserved），
    // 全系统一个，和 DTB 的 /cpus/timebase-frequency 等价。
    let timebase = if len >= 48 { le64(p.add(40)) } else { 0 };

    let count = le32(p.add(48)) as usize;
    let off = le32(p.add(52)) as usize;
    if off >= len {
        kprint!("SMP: malformed RHCT\n");
        return timebase;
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
            push_hart(st, le32(p.add(cur + 8)) as u64);
        }
        cur += nlen;
    }
    timebase
}

unsafe fn name_is(p: *const u8, n: usize, s: &[u8]) -> bool {
    n == s.len() && acpi::bytes_eq(p, s)
}

/// 没有 RHCT 的板子只有 DTB。顺着 FDT 结构块走一遍，收 `/cpus/cpu@N` 的
/// `reg` 和 `/cpus` 的 `timebase-frequency`。返回 0 表示这个 DTB 不可用。
unsafe fn scan_dtb(fdt: u64, st: &mut State) -> u64 {
    if fdt == 0 {
        return 0;
    }
    let base = fdt as *const u8;
    if fdt_be32(base) != FDT_MAGIC {
        return 0;
    }
    let off_struct = fdt_be32(base.add(8)) as usize;
    let off_strings = fdt_be32(base.add(12)) as usize;
    let size_struct = fdt_be32(base.add(36)) as usize;

    let blk = base.add(off_struct);
    let strtab = base.add(off_strings);
    let mut pos = 0usize;
    let mut depth = 0usize;
    let mut in_cpus = false;
    let mut is_cpu = false;
    let mut timebase = 0u64;

    while pos + 4 <= size_struct {
        let tok = fdt_be32(blk.add(pos));
        pos += 4;
        match tok {
            FDT_BEGIN_NODE => {
                let mut n = 0usize;
                while pos + n < size_struct && *blk.add(pos + n) != 0 {
                    n += 1;
                }
                let name = blk.add(pos);
                pos += (n + 1 + 3) & !3usize;
                depth += 1;
                if depth == 2 && name_is(name, n, b"cpus") {
                    in_cpus = true;
                }
                is_cpu = depth == 3
                    && in_cpus
                    && (name_is(name, n, b"cpu") || (n > 4 && acpi::bytes_eq(name, b"cpu@")));
            }
            FDT_END_NODE => {
                if depth == 2 {
                    in_cpus = false;
                }
                is_cpu = false;
                depth = depth.saturating_sub(1);
            }
            FDT_PROP => {
                if pos + 8 > size_struct {
                    break;
                }
                let len = fdt_be32(blk.add(pos)) as usize;
                let noff = fdt_be32(blk.add(pos + 4)) as usize;
                pos += 8;
                let padded = (len + 3) & !3usize;
                if pos + padded > size_struct {
                    break;
                }
                let pname = strtab.add(noff);
                if is_cpu && len >= 4 && acpi::bytes_eq(pname, b"reg\0") {
                    push_hart(st, fdt_be32(blk.add(pos)) as u64);
                }
                if timebase == 0
                    && len >= 4
                    && (depth == 1 || (depth == 2 && in_cpus))
                    && acpi::bytes_eq(pname, b"timebase-frequency\0")
                {
                    timebase = fdt_be32(blk.add(pos)) as u64;
                }
                pos += padded;
            }
            FDT_NOP => {}
            _ => break,
        }
    }
    timebase
}

/// 枚举 AP。RHCT 是 ACPI 路线，DTB 是设备树路线，两者能同时存在
/// （QEMU 带 ACPI 时两边都有一份），按 hart id 去重后合并。
unsafe fn collect_harts(st: &mut State) {
    let rsdp = efi::tables::rsdp();
    let rhct = acpi::find_table(rsdp, b"RHCT");
    let mut timebase = 0u64;
    if rhct != 0 {
        timebase = parse_rhct(rhct, st);
    }

    let dtb_timebase = scan_dtb(efi::tables::dtb(), st);
    if dtb_timebase != 0 {
        timebase = dtb_timebase;
    }

    st.timebase = if timebase != 0 {
        timebase
    } else {
        // 两条路都拿不到频率时的保守值。QEMU virt 就是这个数。
        10_000_000
    };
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

    // 和 x86 同理：退出 BootServices 之后原有的 trap 向量不能再用，先把
    // SIE 清掉再让 AP 上线。
    unsafe {
        core::arch::asm!("csrc sstatus, {}", in(reg) 2u64, options(nomem, nostack));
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

        // 上限一秒。timebase 从 DTB 或 RHCT 里取，不能按 QEMU virt 的
        // 10 MHz 写死：1 GHz 的核上 10^7 只有 10 ms，慢一点的 SBI 会被
        // 误判成起不来。
        let limit = st.timebase.max(1);
        let deadline = rdtime();
        while read64(data + D_COUNTER_SLOT) <= i as u64 {
            if rdtime().wrapping_sub(deadline) > limit {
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
