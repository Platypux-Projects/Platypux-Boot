// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 PlatypuxOS contributors
//!
//! 自带的 virtio-gpu 驱动（modern virtio 1.0 + PCI）。
//!
//! 为什么需要它：virtio-gpu 不像 VGA/QXL 那样在 BAR 里给你一块显存，也不
//! 一定有固件驱动（OVMF 精简构建、或者设备被显式指定 `disable-legacy`）。
//! 没有 GOP 就没有帧缓冲，`term` 也就没地方画字。
//!
//! virtio-gpu 的做法正好相反：**显存是客户机自己的内存**。我们分配一块
//! 连续物理内存，用 `RESOURCE_ATTACH_BACKING` 把它挂到资源上，再
//! `SET_SCANOUT` 让设备按这块内存扫描输出。所以 `Fb.address` 指向的是
//! 普通 RAM（默认 WB，缓存属性不用动），而不是 MMIO。
//!
//! 只做 2D：创建资源 → 挂背板 → 设扫描输出 → 之后直接往内存里写像素。

use super::memory;
use super::pci::Config as PciConfig;
use crate::gop::Fb;
use crate::boot_services;
use crate::sync::SyncCell;
use core::sync::atomic::{fence, Ordering};

// ---- PCI capability ----
const CAP_VENDOR: u8 = 0x09;
const CAP_COMMON: u8 = 1;
const CAP_NOTIFY: u8 = 2;
const CAP_DEVICE: u8 = 4;

// ---- 设备状态位 ----
const ST_ACK: u8 = 1;
const ST_DRIVER: u8 = 2;
const ST_DRIVER_OK: u8 = 4;
const ST_FEATURES_OK: u8 = 8;

/// `VIRTIO_F_VERSION_1`：位 32，也就是第 1 组特性的第 0 位。
const FEATURE_VERSION_1: u32 = 1 << 0;

// ---- 常用配置寄存器 ----
const CC_DEVICE_FEATURE_SEL: u32 = 0x00;
const CC_DEVICE_FEATURE: u32 = 0x04;
const CC_DRIVER_FEATURE_SEL: u32 = 0x08;
const CC_DRIVER_FEATURE: u32 = 0x0c;
const CC_DEVICE_STATUS: u32 = 0x14;
const CC_QUEUE_SELECT: u32 = 0x16;
const CC_QUEUE_SIZE: u32 = 0x18;
const CC_QUEUE_ENABLE: u32 = 0x1c;
const CC_QUEUE_NOTIFY_OFF: u32 = 0x1e;
const CC_QUEUE_DESC: u32 = 0x20;
const CC_QUEUE_DRIVER: u32 = 0x28;
const CC_QUEUE_DEVICE: u32 = 0x30;

// ---- 描述符标志 ----
const DESC_NEXT: u16 = 1;
const DESC_WRITE: u16 = 2;

// ---- virtio-gpu 命令 ----
//
// 编号是连续排的，中间没有空档：GET_DISPLAY_INFO 之后紧跟 CREATE_2D，
// 再往后才是 UNREF。错一位就会变成"拿 CREATE_2D 的参数去 UNREF"，
// 设备只会回一句 `illegal resource specified`。
const CMD_GET_DISPLAY_INFO: u32 = 0x0100;
const CMD_RESOURCE_CREATE_2D: u32 = 0x0101;
const CMD_SET_SCANOUT: u32 = 0x0103;
const CMD_RESOURCE_FLUSH: u32 = 0x0104;
const CMD_TRANSFER_TO_HOST_2D: u32 = 0x0105;
const CMD_RESOURCE_ATTACH_BACKING: u32 = 0x0106;

const RESP_OK_NODATA: u32 = 0x1100;
const RESP_OK_DISPLAY_INFO: u32 = 0x1101;

/// `VIRTIO_GPU_FORMAT_B8G8R8X8_UNORM`：内存里是 B,G,R,X，和 UEFI 的
/// `PixelBlueGreenRedReserved8BitPerColor` 一模一样。
const FORMAT_B8G8R8X8: u32 = 2;

const VIRTIO_VENDOR: u16 = 0x1af4;
/// modern virtio 的设备号是 0x1040 + virtio 设备号（GPU = 16）。
const VIRTIO_DEVICE_GPU: u16 = 0x1050;
/// 过渡设备的设备号是 0x1000 + 16，只有 legacy 接口，这里不支持。
const VIRTIO_DEVICE_GPU_LEGACY: u16 = 0x1010;

/// 队列深度。一条命令两个描述符（请求、响应），8 足够转起来。
const QUEUE_SIZE: u16 = 8;
/// 等设备回应时最多轮询多少次（每次 1 毫秒）。
const POLL_LIMIT: usize = 2000;

const REQ_MAX: usize = 64;
const RESP_MAX: usize = 512;

/// 脏区缓冲的容量。倒计时那种局部重画通常只有一块，8 足够应付一帧里的
/// 零散改动；真满了就并成整屏，宁可多传也不漏传。
const DAMAGE_MAX: usize = 8;

/// 一块脏区：屏幕坐标，右/下开区间，单位像素。
#[derive(Clone, Copy)]
struct Damage {
    x: u32,
    y: u32,
    w: u32,
    h: u32,
}

impl Damage {
    const EMPTY: Damage = Damage {
        x: 0,
        y: 0,
        w: 0,
        h: 0,
    };

    /// 相交或紧挨着就当同一块。逐像素标记（字形混合）全靠这一步并起来，
    /// 否则列表几行字就被拆碎。
    fn touches(self, o: Damage) -> bool {
        self.x <= o.x + o.w
            && o.x <= self.x + self.w
            && self.y <= o.y + o.h
            && o.y <= self.y + self.h
    }

    fn union(self, o: Damage) -> Damage {
        let x = self.x.min(o.x);
        let y = self.y.min(o.y);
        let x1 = (self.x + self.w).max(o.x + o.w);
        let y1 = (self.y + self.h).max(o.y + o.h);
        Damage {
            x,
            y,
            w: x1 - x,
            h: y1 - y,
        }
    }
}

struct Gpu {
    common: u64,
    notify: u64,
    notify_mul: u32,
    notify_off: u16,
    dev_cfg: u64,
    desc: *mut u8,
    avail: *mut u8,
    used: *mut u8,
    qsize: u16,
    last_used: u16,
    fb: u64,
    width: u32,
    height: u32,
    resource: u32,
    /// 上一版画面改过哪些区块。`present` 只把这些区块推给设备，没改过
    /// 就完全不碰 PCI。
    damage: [Damage; DAMAGE_MAX],
    ndamage: usize,
}

impl Gpu {
    const fn empty() -> Self {
        Self {
            common: 0,
            notify: 0,
            notify_mul: 0,
            notify_off: 0,
            dev_cfg: 0,
            desc: core::ptr::null_mut(),
            avail: core::ptr::null_mut(),
            used: core::ptr::null_mut(),
            qsize: 0,
            last_used: 0,
            fb: 0,
            width: 0,
            height: 0,
            resource: 0,
            damage: [Damage::EMPTY; DAMAGE_MAX],
            ndamage: 0,
        }
    }

    /// 把一块脏区并进缓冲。
    fn add_damage(&mut self, d: Damage) {
        let mut d = d;
        let mut i = 0;
        while i < self.ndamage {
            if self.damage[i].touches(d) {
                d = d.union(self.damage[i]);
                self.ndamage -= 1;
                self.damage[i] = self.damage[self.ndamage];
                i = 0; // 并完之后可能又碰到别的块，从头再扫一遍
                continue;
            }
            i += 1;
        }
        if self.ndamage < DAMAGE_MAX {
            self.damage[self.ndamage] = d;
            self.ndamage += 1;
        } else {
            self.mark_all();
        }
    }

    /// 整屏都脏（首帧、滚动这类改动）。
    fn mark_all(&mut self) {
        self.damage[0] = Damage {
            x: 0,
            y: 0,
            w: self.width,
            h: self.height,
        };
        self.ndamage = 1;
    }
}

static GPU: SyncCell<Gpu> = SyncCell::new(Gpu::empty());
/// 0 = 没试过，1 = 用的就是 virtio-gpu，2 = 不是。
static STATE: SyncCell<u8> = SyncCell::new(0);

/// 现在这块帧缓冲是不是我们自己驱动的 virtio-gpu。
pub fn active() -> bool {
    STATE.load() == 1
}

pub fn resolution() -> Option<(u32, u32)> {
    if !active() {
        return None;
    }
    let g = unsafe { GPU.as_mut() };
    Some((g.width, g.height))
}

// ---- MMIO ----

unsafe fn rd32(a: u64) -> u32 {
    core::ptr::read_volatile(a as *const u32)
}

unsafe fn wr32(a: u64, v: u32) {
    core::ptr::write_volatile(a as *mut u32, v)
}

unsafe fn rd16(a: u64) -> u16 {
    core::ptr::read_volatile(a as *const u16)
}

unsafe fn wr16(a: u64, v: u16) {
    core::ptr::write_volatile(a as *mut u16, v)
}

unsafe fn rdb(a: u64) -> u8 {
    core::ptr::read_volatile(a as *const u8)
}

unsafe fn wrb(a: u64, v: u8) {
    core::ptr::write_volatile(a as *mut u8, v)
}

fn stall(ms: usize) {
    if let Some(bs) = boot_services() {
        unsafe {
            (bs.stall)(ms * 1000);
        }
    }
}

/// 小端的命令构造器。手写字节而不是 `repr(C)` 结构体：virtio 的头部
/// 字段之间夹着 padding，靠 `repr(C)` 对不上一次就是几个小时的排查。
struct W {
    b: [u8; REQ_MAX],
    n: usize,
}

impl W {
    fn new(cmd: u32) -> Self {
        let mut w = Self {
            b: [0; REQ_MAX],
            n: 0,
        };
        w.u32(cmd);
        w.n = 24; // 留出 ctrl_hdr 剩余字段（flags/fence/ctx/padding）
        w
    }

    fn u32(&mut self, v: u32) {
        if self.n + 4 <= self.b.len() {
            self.b[self.n..self.n + 4].copy_from_slice(&v.to_le_bytes());
            self.n += 4;
        }
    }

    fn u64(&mut self, v: u64) {
        if self.n + 8 <= self.b.len() {
            self.b[self.n..self.n + 8].copy_from_slice(&v.to_le_bytes());
            self.n += 8;
        }
    }

    fn rect(&mut self, x: u32, y: u32, w: u32, h: u32) {
        self.u32(x);
        self.u32(y);
        self.u32(w);
        self.u32(h);
    }
}

fn rd_le32(b: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([b[off], b[off + 1], b[off + 2], b[off + 3]])
}

impl Gpu {
    fn cc_r32(&self, off: u32) -> u32 {
        unsafe { rd32(self.common + off as u64) }
    }

    fn cc_w32(&self, off: u32, v: u32) {
        unsafe { wr32(self.common + off as u64, v) }
    }

    /// 64 位寄存器在 common cfg 里就是两个相邻的 32 位小端槽位。
    fn cc_w64(&self, off: u32, v: u64) {
        self.cc_w32(off, v as u32);
        self.cc_w32(off + 4, (v >> 32) as u32);
    }

    fn cc_r16(&self, off: u32) -> u16 {
        unsafe { rd16(self.common + off as u64) }
    }

    fn cc_w16(&self, off: u32, v: u16) {
        unsafe { wr16(self.common + off as u64, v) }
    }

    fn cc_rb(&self, off: u32) -> u8 {
        unsafe { rdb(self.common + off as u64) }
    }

    fn cc_wb(&self, off: u32, v: u8) {
        unsafe { wrb(self.common + off as u64, v) }
    }

    fn status(&mut self, bits: u8) {
        let v = self.cc_rb(CC_DEVICE_STATUS) | bits;
        self.cc_wb(CC_DEVICE_STATUS, v);
    }

    fn reset(&mut self) {
        self.cc_wb(CC_DEVICE_STATUS, 0);
        // 设备复位是异步的，等它真回到 0 再往下走。
        for _ in 0..100 {
            if self.cc_rb(CC_DEVICE_STATUS) == 0 {
                return;
            }
            stall(1);
        }
    }

    /// 协商特性。只认 modern：没有 `VIRTIO_F_VERSION_1` 就说明这是台只有
    /// legacy 接口的设备，我们的寄存器布局对不上，直接放弃。
    fn negotiate(&mut self) -> bool {
        self.cc_wb(CC_DEVICE_STATUS, 0);
        self.status(ST_ACK);
        self.status(ST_DRIVER);

        self.cc_w32(CC_DEVICE_FEATURE_SEL, 0);
        let feat_lo = self.cc_r32(CC_DEVICE_FEATURE);
        self.cc_w32(CC_DEVICE_FEATURE_SEL, 1);
        let feat_hi = self.cc_r32(CC_DEVICE_FEATURE);

        if feat_hi & FEATURE_VERSION_1 == 0 {
            crate::kprint!(
                "virtio-gpu: no VIRTIO_F_VERSION_1 (features {:08x}:{:08x}), legacy device?\n",
                feat_hi,
                feat_lo
            );
            return false;
        }

        self.cc_w32(CC_DRIVER_FEATURE_SEL, 0);
        self.cc_w32(CC_DRIVER_FEATURE, 0);
        self.cc_w32(CC_DRIVER_FEATURE_SEL, 1);
        self.cc_w32(CC_DRIVER_FEATURE, FEATURE_VERSION_1);

        self.status(ST_FEATURES_OK);
        if self.cc_rb(CC_DEVICE_STATUS) & ST_FEATURES_OK == 0 {
            crate::kprint!("virtio-gpu: device refused FEATURES_OK\n");
            return false;
        }
        true
    }

    fn setup_queue(&mut self) -> bool {
        self.cc_w16(CC_QUEUE_SELECT, 0);
        let max = self.cc_r16(CC_QUEUE_SIZE);
        if max == 0 {
            crate::kprint!("virtio-gpu: queue 0 missing\n");
            return false;
        }
        // 队列深度必须是 2 的幂，取设备给的上限和我们的目标里小的那个。
        let size = QUEUE_SIZE.min(max);
        self.cc_w16(CC_QUEUE_SIZE, size);
        self.qsize = size;

        let Some(page) = memory::alloc_pages(1) else {
            crate::kprint!("virtio-gpu: cannot allocate the virtqueue\n");
            return false;
        };
        memory::zero(page, 4096);
        let base = page as *mut u8;
        let n = size as u64;
        let avail_off = 16 * n;
        // used ring 要求 4 字节对齐。
        let used_off = (avail_off + 6 + 2 * n + 3) & !3;
        self.desc = base;
        self.avail = unsafe { base.add(avail_off as usize) };
        self.used = unsafe { base.add(used_off as usize) };

        // 环地址是 64 位物理地址，低高两半分开写。机器内存不可能超过 4G
        // 也用不着在这里省事——照规范写满。
        self.cc_w64(CC_QUEUE_DESC, page);
        self.cc_w64(CC_QUEUE_DRIVER, page + avail_off);
        self.cc_w64(CC_QUEUE_DEVICE, page + used_off);
        self.notify_off = self.cc_r16(CC_QUEUE_NOTIFY_OFF);
        // 队列就绪是最后一步：设了 enable 之后设备就会开始看这些环。
        self.cc_w16(CC_QUEUE_ENABLE, 1);
        true
    }

    fn notify(&self) {
        if self.notify == 0 {
            return;
        }
        let addr = self.notify + self.notify_off as u64 * self.notify_mul as u64;
        unsafe { wr16(addr, 0) };
    }

    /// 发一条命令，返回响应的类型。`None` 表示没等到回应。
    fn send(&mut self, req: &[u8], resp: &mut [u8]) -> Option<u32> {
        let n = self.qsize;
        if n == 0 || req.is_empty() || resp.is_empty() {
            return None;
        }
        resp.fill(0);
        let desc = self.desc;
        unsafe {
            // 描述符 0：请求，设备读。
            core::ptr::write_volatile(desc as *mut u64, req.as_ptr() as u64);
            core::ptr::write_volatile(desc.add(8) as *mut u32, req.len() as u32);
            core::ptr::write_volatile(desc.add(12) as *mut u16, DESC_NEXT);
            core::ptr::write_volatile(desc.add(14) as *mut u16, 1);
            // 描述符 1：响应，设备写。
            core::ptr::write_volatile(desc.add(16) as *mut u64, resp.as_mut_ptr() as u64);
            core::ptr::write_volatile(desc.add(24) as *mut u32, resp.len() as u32);
            core::ptr::write_volatile(desc.add(28) as *mut u16, DESC_WRITE);
            core::ptr::write_volatile(desc.add(30) as *mut u16, 0);

            let idx = core::ptr::read_volatile(self.avail.add(2) as *const u16);
            let slot = (idx % n) as usize;
            core::ptr::write_volatile(self.avail.add(4 + slot * 2) as *mut u16, 0);
            fence(Ordering::SeqCst);
            core::ptr::write_volatile(self.avail.add(2) as *mut u16, idx.wrapping_add(1));
            fence(Ordering::SeqCst);
        }
        self.notify();

        for i in 0..POLL_LIMIT {
            let used = unsafe { core::ptr::read_volatile(self.used.add(2) as *const u16) };
            if used != self.last_used {
                let slot = (self.last_used % n) as usize;
                let id = unsafe {
                    core::ptr::read_volatile(self.used.add(4 + slot * 8) as *const u32)
                };
                self.last_used = self.last_used.wrapping_add(1);
                fence(Ordering::SeqCst);
                if id == 0 {
                    return Some(rd_le32(resp, 0));
                }
            }
            // 前几轮空转就够快设备了，后面放慢一点，别把 CPU 焊死。
            if i > 8 && i % 8 == 0 {
                stall(1);
            }
        }
        None
    }

    /// 发一条"只要成功、不要数据"的命令。失败时把设备回的类型打出来：
    /// `0x1200..` 是各种 ERR，`None` 是压根没等到回应（队列配错了）。
    fn cmd0(&mut self, w: &W, resp: &mut [u8], what: &str) -> bool {
        match self.send(&w.b[..w.n], resp) {
            Some(t) if t == RESP_OK_NODATA => true,
            Some(t) => {
                crate::kprint!("virtio-gpu: {} rejected, device said {:#x}\n", what, t);
                crate::kprint!("  request {} bytes:", w.n);
                let mut i = 0;
                while i + 4 <= w.n {
                    crate::kprint!(" {:08x}", rd_le32(&w.b, i));
                    i += 4;
                }
                crate::kprint!("\n");
                false
            }
            None => {
                crate::kprint!("virtio-gpu: {} timed out\n", what);
                false
            }
        }
    }

    /// 问设备当前扫描输出的分辨率。设备刚起来时可能一个都没启用。
    fn display_info(&mut self) -> Option<(u32, u32)> {
        let mut resp = [0u8; RESP_MAX];
        let w = W::new(CMD_GET_DISPLAY_INFO);
        if self.send(&w.b[..w.n], &mut resp)? != RESP_OK_DISPLAY_INFO {
            return None;
        }
        for i in 0..16 {
            let base = 24 + i * 24;
            let width = rd_le32(&resp, base + 8);
            let height = rd_le32(&resp, base + 12);
            let enabled = rd_le32(&resp, base + 16);
            if enabled & 1 != 0 && width >= 320 && height >= 200 {
                return Some((width, height));
            }
        }
        None
    }

    fn create_2d(&mut self, width: u32, height: u32, resource: u32) -> bool {
        let mut w = W::new(CMD_RESOURCE_CREATE_2D);
        w.u32(resource);
        w.u32(FORMAT_B8G8R8X8);
        w.u32(width);
        w.u32(height);
        let mut resp = [0u8; 32];
        self.cmd0(&w, &mut resp, "RESOURCE_CREATE_2D")
    }

    fn attach_backing(&mut self, resource: u32, addr: u64, len: u32) -> bool {
        let mut w = W::new(CMD_RESOURCE_ATTACH_BACKING);
        w.u32(resource);
        w.u32(1); // nr_entries
        w.u64(addr);
        w.u32(len);
        w.u32(0); // padding
        let mut resp = [0u8; 32];
        self.cmd0(&w, &mut resp, "RESOURCE_ATTACH_BACKING")
    }

    fn set_scanout(&mut self, width: u32, height: u32, scanout: u32, resource: u32) -> bool {
        let mut w = W::new(CMD_SET_SCANOUT);
        w.rect(0, 0, width, height);
        w.u32(scanout);
        w.u32(resource);
        let mut resp = [0u8; 32];
        self.cmd0(&w, &mut resp, "SET_SCANOUT")
    }

    fn transfer_2d(&mut self, d: Damage, resource: u32) -> bool {
        let mut w = W::new(CMD_TRANSFER_TO_HOST_2D);
        w.rect(d.x, d.y, d.w, d.h);
        w.u64(0); // 区块位置由 rect 表达，offset 从资源起点算
        w.u32(resource);
        w.u32(0); // padding
        let mut resp = [0u8; 32];
        self.cmd0(&w, &mut resp, "RESOURCE_ATTACH_BACKING")
    }

    fn flush(&mut self, d: Damage, resource: u32) -> bool {
        let mut w = W::new(CMD_RESOURCE_FLUSH);
        w.rect(d.x, d.y, d.w, d.h);
        w.u32(resource);
        w.u32(0);
        let mut resp = [0u8; 32];
        self.cmd0(&w, &mut resp, "RESOURCE_FLUSH")
    }
}

/// 在 PCI 总线上找 virtio-gpu。返回配置空间访问器。
fn find_gpu() -> Option<PciConfig> {
    if let Some(cfg) = PciConfig::find(VIRTIO_VENDOR, VIRTIO_DEVICE_GPU) {
        return Some(cfg);
    }
    // 只有 legacy 接口时给一句明确的话：这种情况我们的 modern 寄存器
    // 布局对不上，不是"没找到设备"能说清的。
    if let Some(cfg) = PciConfig::find(VIRTIO_VENDOR, VIRTIO_DEVICE_GPU_LEGACY) {
        let (bus, dev, func) = cfg.bdf();
        crate::kprint!(
            "virtio-gpu: only the legacy interface at {:02x}:{:02x}.{} is present\n",
            bus,
            dev,
            func
        );
    }
    None
}

/// 走一遍 PCI capability 链表，把 virtio 的几段配置区找出来。
fn scan_caps(cfg: &PciConfig, gpu: &mut Gpu) -> bool {
    let Some(status) = cfg.read16(0x06) else {
        return false;
    };
    if status & 0x10 == 0 {
        return false;
    }
    let Some(first) = cfg.read8(0x34) else {
        return false;
    };
    let mut ptr = (first & 0xfc) as u16;
    let mut found_common = false;
    for _ in 0..48 {
        if ptr == 0 || ptr >= 0x100 {
            break;
        }
        let p = ptr as u8;
        let cap_id = cfg.read8(p).unwrap_or(0);
        let next = cfg.read8(p + 1).unwrap_or(0);
        if cap_id == CAP_VENDOR {
            let cfg_type = cfg.read8(p + 3).unwrap_or(0);
            let bar = cfg.read8(p + 4).unwrap_or(0);
            let offset = cfg.read32(p + 8).unwrap_or(0);
            let mul = cfg.read16(p + 16).unwrap_or(0) as u32;
            if let Some((base, is_io, _)) = cfg.bar(bar) {
                if !is_io {
                    match cfg_type {
                        CAP_COMMON => {
                            gpu.common = base + offset as u64;
                            found_common = true;
                        }
                        CAP_NOTIFY => {
                            gpu.notify = base + offset as u64;
                            gpu.notify_mul = mul;
                        }
                        CAP_DEVICE => gpu.dev_cfg = base + offset as u64,
                        _ => {}
                    }
                }
            }
        }
        ptr = (next & 0xfc) as u16;
    }
    let _ = gpu.dev_cfg;
    found_common && gpu.common != 0
}

/// 试着把 virtio-gpu 接管过来。成功返回一块可以画的帧缓冲。
pub fn init() -> Option<Fb> {
    if STATE.load() != 0 {
        return None;
    }
    STATE.store(2);

    // 每一步失败都留一句话：这台机器上"没有画面"的原因可能是固件不给
    // GOP、设备是 legacy 接口、或者能力表没找到，串口上是唯一能看出
    // 区别的地方。
    let Some(cfg) = find_gpu() else {
        crate::kprint!("virtio-gpu: no device on the PCI bus\n");
        return None;
    };
    // 先把固件的驱动请下来，再动设备。见 `pci::Config::detach_driver`：
    // 不做这一步，设备一复位固件驱动就卡在 CpuDeadLoop 里。
    if !cfg.detach_driver() {
        crate::kprint!("virtio-gpu: no firmware driver to detach, taking over as is\n");
    }
    // 顺序要紧：驱动的 Stop() 会把命令寄存器里的 memory/bus-master 位
    // 清掉，解码关了这个 BAR 读回来全是 0。断开之后再开一次。
    cfg.enable_bus_master();

    let mut gpu = Gpu::empty();
    if !scan_caps(&cfg, &mut gpu) {
        crate::kprint!("virtio-gpu: modern capabilities not found in PCI config space\n");
        return None;
    }

    gpu.reset();
    crate::kprint!(
        "virtio-gpu: status after reset {:#x}\n",
        gpu.cc_rb(CC_DEVICE_STATUS)
    );
    if !gpu.negotiate() {
        return None;
    }
    if !gpu.setup_queue() {
        return None;
    }
    gpu.status(ST_DRIVER_OK);

    let (width, height) = match gpu.display_info() {
        Some((w, h)) => {
            crate::kprint!("virtio-gpu: scanout 0 is {}x{}\n", w, h);
            (w, h)
        }
        None => {
            // 没有启用的扫描输出（纯无头启动）就自己挑一个常见分辨率：
            // 反正后面 SET_SCANOUT 会把这块资源推到 0 号输出上。
            crate::kprint!("virtio-gpu: no scanout enabled, using 1024x768\n");
            (1024, 768)
        }
    };
    let stride = width * 4;
    let bytes = stride as u64 * height as u64;
    let pages = bytes.div_ceil(4096);
    let Some(fb) = memory::alloc_pages(pages) else {
        crate::kprint!("virtio-gpu: cannot allocate {} KiB of framebuffer\n", bytes / 1024);
        return None;
    };
    memory::zero(fb, pages * 4096);

    // 资源号 1、扫描输出 0。引导器只用一个扫描输出，固定值够用。
    const RESOURCE: u32 = 5;
    if !gpu.create_2d(width, height, RESOURCE) {
        crate::kprint!("virtio-gpu: RESOURCE_CREATE_2D failed\n");
        return None;
    }
    if !gpu.attach_backing(RESOURCE, fb, bytes as u32) {
        crate::kprint!("virtio-gpu: RESOURCE_ATTACH_BACKING failed\n");
        return None;
    }
    if !gpu.set_scanout(width, height, 0, RESOURCE) {
        crate::kprint!("virtio-gpu: SET_SCANOUT failed\n");
        return None;
    }

    gpu.width = width;
    gpu.height = height;
    gpu.fb = fb;
    gpu.resource = RESOURCE;
    unsafe {
        *GPU.as_mut() = gpu;
    }
    STATE.store(1);
    Some(Fb {
        valid: true,
        address: fb,
        width,
        height,
        pitch: stride,
        bpp: 32,
        model: 1, // BGRX，和 PixelBlueGreenRedReserved8BitPerColor 同号
        red_size: 8,
        red_shift: 16,
        green_size: 8,
        green_shift: 8,
        blue_size: 8,
        blue_shift: 0,
        size: pages * 4096,
        host_memory: true,
    })
}

/// 把这一版画面推给设备。
///
/// 2D 资源的像素就在客户机内存里，但设备并不知道我们什么时候写完——所以
/// 要把脏区 transfer 一遍再 flush。只传改动过的区块：首帧是整屏一次
/// memcpy，倒计时那种只改一条的情况就只传那一条。
pub fn present() {
    if !active() {
        return;
    }
    let g = unsafe { GPU.as_mut() };
    if g.ndamage == 0 {
        return;
    }
    let n = g.ndamage;
    g.ndamage = 0;
    let r = g.resource;
    for i in 0..n {
        let d = g.damage[i];
        g.transfer_2d(d, r);
        g.flush(d, r);
    }
}

/// 标记整屏都变了，等下一次 `present` 提交。
pub fn mark_dirty() {
    if active() {
        unsafe { GPU.as_mut() }.mark_all();
    }
}

/// 标记一块矩形变了。越界部分裁掉；`present` 只提交标记过的区块。
pub fn mark_dirty_rect(x: i32, y: i32, w: i32, h: i32) {
    if !active() {
        return;
    }
    let g = unsafe { GPU.as_mut() };
    let (vw, vh) = (g.width as i32, g.height as i32);
    let (x0, y0) = (x.max(0), y.max(0));
    let (x1, y1) = ((x + w).min(vw), (y + h).min(vh));
    if x1 <= x0 || y1 <= y0 {
        return;
    }
    g.add_damage(Damage {
        x: x0 as u32,
        y: y0 as u32,
        w: (x1 - x0) as u32,
        h: (y1 - y0) as u32,
    });
}
