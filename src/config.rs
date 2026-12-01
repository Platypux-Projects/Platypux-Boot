// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 PlatypuxOS contributors
use crate::efi::fs;
use crate::kprint;
use crate::sync::SyncCell;
use core::mem::MaybeUninit;

pub const PB_MAX_ENTRIES: usize = 16;
pub const PB_MAX_MODULES: usize = 16;
pub const PB_MAX_FDT: usize = 4;

pub const PB_PROTO_NATIVE: u8 = 0;
pub const PB_PROTO_MULTIBOOT2: u8 = 1;
pub const PB_PROTO_LINUX: u8 = 2;
/// 不是"载入内核"，而是把控制权交给另一个 .EFI（LoadImage + StartImage）。
pub const PB_PROTO_CHAINLOAD: u8 = 3;

pub const PB_KASLR_AUTO: u8 = 0;
pub const PB_KASLR_ON: u8 = 1;
pub const PB_KASLR_OFF: u8 = 2;

/// 全局验签策略，对应 boot.cfg 里的 `verify`。
pub const PB_VERIFY_AUTO: u8 = 0;
pub const PB_VERIFY_ON: u8 = 1;
pub const PB_VERIFY_OFF: u8 = 2;

/// 屏幕输出走哪儿，对应 boot.cfg 里的 `console`。
pub const PB_CONSOLE_FB: u8 = 0;
pub const PB_CONSOLE_EFI: u8 = 1;

/// 显示输出怎么选：auto = 有 GOP 用 GOP，没有就自己驱动 virtio-gpu。
pub const PB_GPU_AUTO: u8 = 0;
pub const PB_GPU_GOP: u8 = 1;
pub const PB_GPU_VIRTIO: u8 = 2;

#[derive(Clone, Copy)]
pub struct CString<const N: usize> {
    buf: [u8; N],
    len: usize,
}

impl<const N: usize> Default for CString<N> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const N: usize> CString<N> {
    pub const fn new() -> Self {
        Self {
            buf: [0; N],
            len: 0,
        }
    }

    pub fn parse(s: &str) -> Self {
        let mut out = Self::new();
        out.set(s);
        out
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn as_str(&self) -> &str {
        core::str::from_utf8(&self.buf[..self.len]).unwrap_or("")
    }

    pub fn as_ptr(&self) -> *const u8 {
        self.buf.as_ptr()
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn set(&mut self, s: &str) {
        let bytes = s.as_bytes();
        let n = bytes.len().min(N - 1);
        self.buf[..n].copy_from_slice(&bytes[..n]);
        self.buf[n] = 0;
        self.len = n;
    }
}

#[derive(Clone, Copy)]
pub struct Entry {
    pub title: CString<80>,
    pub protocol: u8,
    pub paging: u8,
    pub kaslr: u8,
    pub kernel: CString<256>,
    pub initrd: CString<256>,
    pub fdt: [CString<256>; PB_MAX_FDT],
    pub fdt_count: usize,
    pub cmdline: CString<512>,
    pub modules: [CString<256>; PB_MAX_MODULES],
    pub module_count: usize,
}

impl Default for Entry {
    fn default() -> Self {
        Self::new()
    }
}

impl Entry {
    pub fn clear(&mut self) {
        self.title = CString::new();
        self.protocol = PB_PROTO_NATIVE;
        self.paging = 0;
        self.kaslr = PB_KASLR_AUTO;
        self.kernel = CString::new();
        self.initrd = CString::new();
        self.fdt = [CString::new(); PB_MAX_FDT];
        self.fdt_count = 0;
        self.cmdline = CString::new();
        self.modules = [CString::new(); PB_MAX_MODULES];
        self.module_count = 0;
    }

    pub const fn new() -> Self {
        Self {
            title: CString::new(),
            protocol: PB_PROTO_NATIVE,
            paging: 0,
            kaslr: PB_KASLR_AUTO,
            kernel: CString::new(),
            initrd: CString::new(),
            fdt: [CString::new(); PB_MAX_FDT],
            fdt_count: 0,
            cmdline: CString::new(),
            modules: [CString::new(); PB_MAX_MODULES],
            module_count: 0,
        }
    }
}

pub struct Config {
    pub timeout: i32,
    pub default_index: usize,
    pub entry_count: usize,
    pub verify: u8,
    /// 启动时是否扫描 ESP 上其它引导器（目前是 Windows Boot Manager）。
    pub scan: bool,
    /// 拉丁主字体路径；空表示按 `term::DEFAULT_FONTS[LATIN]` 找。
    pub font: CString<64>,
    /// 拉丁主字体在 TTC 集合里的序号。
    pub font_face: i32,
    /// CJK 补充字体；空表示按默认候选找。汉字优先从这份取字形。
    pub font_cjk: CString<64>,
    pub font_cjk_face: i32,
    /// emoji 字体；空表示按默认候选找。
    pub font_emoji: CString<64>,
    pub font_emoji_face: i32,
    /// 显示输出，取 `PB_GPU_*`。
    pub gpu: u8,
    /// 字号（em 的像素高度），0 表示用默认值。
    pub font_size: i32,
    /// `PB_CONSOLE_FB`（自己画）或 `PB_CONSOLE_EFI`（固件 ConOut）。
    pub console: u8,
    /// 主题：`off` 关闭，空/default 自动找，绝对路径或主题名二选一。
    /// 找不到主题不影响启动，菜单退回纯字符版。
    pub theme: CString<128>,
    pub entries: [Entry; PB_MAX_ENTRIES],
}

impl Default for Config {
    fn default() -> Self {
        Self::new()
    }
}

impl Config {
    pub const fn new() -> Self {
        Self {
            timeout: 5,
            default_index: 0,
            entry_count: 0,
            verify: PB_VERIFY_AUTO,
            scan: true,
            font: CString::new(),
            font_face: 0,
            font_cjk: CString::new(),
            font_cjk_face: 2,
            font_emoji: CString::new(),
            font_emoji_face: 0,
            gpu: PB_GPU_AUTO,
            font_size: 0,
            console: PB_CONSOLE_FB,
            theme: CString::new(),
            entries: [Entry::new(); PB_MAX_ENTRIES],
        }
    }
}

static CFG: SyncCell<MaybeUninit<Config>> = SyncCell::new(MaybeUninit::uninit());

pub fn protocol_name(proto: u8) -> &'static str {
    match proto {
        PB_PROTO_MULTIBOOT2 => "multiboot2",
        PB_PROTO_LINUX => "linux",
        PB_PROTO_CHAINLOAD => "chainload",
        _ => "native",
    }
}

fn unquote(s: &str) -> &str {
    let b = s.as_bytes();
    if b.len() >= 2 && b[0] == b'"' && b[b.len() - 1] == b'"' {
        &s[1..s.len() - 1]
    } else {
        s
    }
}

fn parse_int(s: &str) -> i32 {
    let mut v: i64 = 0;
    for c in s.bytes() {
        if !c.is_ascii_digit() {
            break;
        }
        v = v * 10 + (c - b'0') as i64;
        if v > i32::MAX as i64 {
            return i32::MAX;
        }
    }
    v as i32
}

fn proto_from_name(s: &str) -> u8 {
    match s {
        "multiboot2" | "mb2" => PB_PROTO_MULTIBOOT2,
        "linux" => PB_PROTO_LINUX,
        "chainload" | "chain" | "efi" | "pe" => PB_PROTO_CHAINLOAD,
        _ => PB_PROTO_NATIVE,
    }
}

fn load_config_text() -> Option<fs::Blob> {
    const PATHS: [&str; 3] = ["/boot/boot.cfg", "/boot.cfg", "/EFI/BOOT/boot.cfg"];
    for path in PATHS {
        if let Some(blob) = fs::load_alloc(path) {
            kprint!("Config: {}\n", path);
            return Some(blob);
        }
    }
    None
}

pub fn load() -> Option<&'static mut Config> {
    let cfg: &mut Config = unsafe { &mut *CFG.as_mut().as_mut_ptr() };
    cfg.timeout = 5;
    cfg.default_index = 0;
    cfg.entry_count = 0;
    cfg.verify = PB_VERIFY_AUTO;
    cfg.scan = true;
    cfg.font.set("");
    cfg.font_face = 0;
    cfg.font_cjk.set("");
    cfg.font_cjk_face = 2;
    cfg.font_emoji.set("");
    cfg.font_emoji_face = 0;
    cfg.gpu = PB_GPU_AUTO;
    cfg.font_size = 0;
    cfg.console = PB_CONSOLE_FB;
    cfg.theme.set("");
    for entry in cfg.entries.iter_mut() {
        entry.clear();
    }

    // 没有 boot.cfg 不等于没有可启动的东西：ESP 上可能就躺着一个 Windows。
    match load_config_text() {
        Some(blob) => {
            parse(cfg, blob.as_slice());
            drop(blob);
        }
        None => kprint!("No boot.cfg found, scanning the ESP for other loaders.\n"),
    }

    if cfg.scan {
        scan_external(cfg);
    }

    if cfg.entry_count == 0 {
        return None;
    }
    if cfg.default_index >= cfg.entry_count {
        cfg.default_index = 0;
    }
    if cfg.timeout < 0 {
        cfg.timeout = 0;
    }
    Some(cfg)
}

/// 扫描 ESP 上现成的引导器，把它们变成链式加载条目。
///
/// 只认确定存在的文件：Windows 的 `bootmgfw.efi` 是它自己的 Boot Manager，
/// 位置固定。已经在配置里写过的路径不重复添加，`scan = off` 可以整体关掉。
fn scan_external(cfg: &mut Config) {
    const CANDIDATES: [(&str, &str); 3] = [
        ("Windows Boot Manager", "/EFI/Microsoft/Boot/bootmgfw.efi"),
        ("Windows Boot Manager", "/EFI/Microsoft/Boot/BOOTMGFW.EFI"),
        ("Windows Boot Manager", "/EFI/BOOT/bootmgfw.efi"),
    ];

    for (title, path) in CANDIDATES {
        if fs::size(path).is_none() {
            continue;
        }
        if has_kernel(cfg, path) {
            continue;
        }
        if !add_chain_entry(cfg, title, path) {
            kprint!("Not adding {}, the entry table is full\n", path);
        } else {
            kprint!("Found {} at {}\n", title, path);
        }
        // 同一个 Boot Manager 只加一次，别名路径不必都试。
        break;
    }
}

fn has_kernel(cfg: &Config, path: &str) -> bool {
    cfg.entries
        .iter()
        .take(cfg.entry_count)
        .any(|e| e.kernel.as_str().eq_ignore_ascii_case(path))
}

fn add_chain_entry(cfg: &mut Config, title: &str, path: &str) -> bool {
    if cfg.entry_count >= PB_MAX_ENTRIES {
        return false;
    }
    let idx = cfg.entry_count;
    cfg.entries[idx].clear();
    cfg.entries[idx].protocol = PB_PROTO_CHAINLOAD;
    cfg.entries[idx].kernel.set(path);
    cfg.entries[idx].title.set(title);
    cfg.entry_count += 1;
    true
}

fn parse(cfg: &mut Config, bytes: &[u8]) {
    let mut cur: Option<usize> = None;
    let mut in_entry = false;

    for raw in bytes.split(|&b| b == b'\n') {
        let Ok(line) = core::str::from_utf8(raw) else {
            continue;
        };
        let line = match line.find('#') {
            Some(i) => &line[..i],
            None => line,
        };
        let line = line.trim_matches([' ', '\t', '\r']);
        if line.is_empty() {
            continue;
        }

        if let Some(rest) = line.strip_prefix("entry") {
            let boundary_ok = matches!(
                rest.as_bytes().first().copied(),
                None | Some(b' ') | Some(b'\t') | Some(b'"') | Some(b'{')
            );
            if boundary_ok {
                if cfg.entry_count >= PB_MAX_ENTRIES {
                    kprint!("Too many entries (limit {})\n", PB_MAX_ENTRIES);
                    break;
                }
                let idx = cfg.entry_count;
                cfg.entries[idx].clear();
                cfg.entry_count += 1;

                let mut title = rest.trim_matches([' ', '\t']);
                if let Some(brace) = title.find('{') {
                    title = &title[..brace];
                }
                let title = unquote(title.trim_matches([' ', '\t']));
                if title.is_empty() {
                    make_entry_title(idx, &mut cfg.entries[idx].title);
                } else {
                    cfg.entries[idx].title.set(title);
                }

                cur = Some(idx);
                in_entry = true;
                continue;
            }
        }

        if line.starts_with('}') {
            in_entry = false;
            cur = None;
            continue;
        }

        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim_matches([' ', '\t']);
        let value = unquote(value.trim_matches([' ', '\t']));

        match key {
            "timeout" => {
                cfg.timeout = parse_int(value);
                continue;
            }
            "default" => {
                cfg.default_index = parse_int(value).max(0) as usize;
                continue;
            }
            "verify" => {
                cfg.verify = match value {
                    "on" | "yes" | "1" | "enforce" => PB_VERIFY_ON,
                    "off" | "no" | "0" | "none" => PB_VERIFY_OFF,
                    _ => PB_VERIFY_AUTO,
                };
                continue;
            }
            "scan" => {
                cfg.scan = !matches!(value, "off" | "no" | "0" | "none" | "false");
                continue;
            }
            "font" => {
                cfg.font.set(value);
                continue;
            }
            "font_cjk" | "font-cjk" => {
                cfg.font_cjk.set(unquote(value));
                continue;
            }
            "font_cjk_face" | "font-cjk-face" => {
                cfg.font_cjk_face = parse_int(value).max(0);
                continue;
            }
            "font_emoji" | "font-emoji" => {
                cfg.font_emoji.set(unquote(value));
                continue;
            }
            "font_emoji_face" | "font-emoji-face" => {
                cfg.font_emoji_face = parse_int(value).max(0);
                continue;
            }
            "gpu" => {
                cfg.gpu = match value {
                    "gop" | "firmware" | "uefi" => PB_GPU_GOP,
                    "virtio" | "virtio-gpu" => PB_GPU_VIRTIO,
                    _ => PB_GPU_AUTO,
                };
                continue;
            }
            "font_face" | "font-face" | "font_index" => {
                cfg.font_face = parse_int(value).max(0);
                continue;
            }
            "font_size" | "font-size" => {
                cfg.font_size = parse_int(value);
                continue;
            }
            "console" => {
                cfg.console = match value {
                    "efi" | "firmware" | "conout" => PB_CONSOLE_EFI,
                    _ => PB_CONSOLE_FB,
                };
                continue;
            }
            "theme" | "theme-file" => {
                cfg.theme.set(value);
                continue;
            }
            _ => {}
        }

        let (true, Some(idx)) = (in_entry, cur) else {
            continue;
        };
        let entry = &mut cfg.entries[idx];

        match key {
            "protocol" => entry.protocol = proto_from_name(value),
            "kernel" | "path" => entry.kernel.set(value),
            "cmdline" | "kernel_cmdline" => entry.cmdline.set(value),
            "initrd" => entry.initrd.set(value),
            "module" => {
                if entry.module_count < PB_MAX_MODULES {
                    let n = entry.module_count;
                    entry.modules[n].set(value);
                    entry.module_count += 1;
                }
            }
            "fdt" | "dtb" => {
                if entry.fdt_count < PB_MAX_FDT {
                    let n = entry.fdt_count;
                    entry.fdt[n].set(value);
                    entry.fdt_count += 1;
                }
            }
            "paging" => {
                entry.paging = match value {
                    "39" => 39,
                    "48" => 48,
                    "57" => 57,
                    _ => 0,
                }
            }
            "kaslr" => {
                entry.kaslr = match value {
                    "on" | "yes" | "1" => PB_KASLR_ON,
                    "off" | "no" | "0" => PB_KASLR_OFF,
                    _ => PB_KASLR_AUTO,
                }
            }
            "title" => entry.title.set(value),
            _ => {}
        }
    }
}

fn make_entry_title(index: usize, out: &mut CString<80>) {
    let mut tmp = [0u8; 80];
    let mut n = 0usize;
    for c in b"Entry " {
        tmp[n] = *c;
        n += 1;
    }

    let mut digits = [0u8; 20];
    let mut d = 0usize;
    let mut v = index;
    if v == 0 {
        digits[0] = b'0';
        d = 1;
    } else {
        while v > 0 {
            digits[d] = b'0' + (v % 10) as u8;
            v /= 10;
            d += 1;
        }
    }
    for i in 0..d {
        tmp[n] = digits[d - 1 - i];
        n += 1;
    }

    out.set(core::str::from_utf8(&tmp[..n]).unwrap_or("Entry"));
}
