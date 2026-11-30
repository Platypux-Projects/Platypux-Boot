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

pub const PB_KASLR_AUTO: u8 = 0;
pub const PB_KASLR_ON: u8 = 1;
pub const PB_KASLR_OFF: u8 = 2;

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
            entries: [Entry::new(); PB_MAX_ENTRIES],
        }
    }
}

static CFG: SyncCell<MaybeUninit<Config>> = SyncCell::new(MaybeUninit::uninit());

pub fn protocol_name(proto: u8) -> &'static str {
    match proto {
        PB_PROTO_MULTIBOOT2 => "multiboot2",
        PB_PROTO_LINUX => "linux",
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
    for entry in cfg.entries.iter_mut() {
        entry.clear();
    }

    let blob = load_config_text()?;
    let bytes = blob.as_slice();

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

    drop(blob);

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
