// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 PlatypuxOS contributors
use crate::config::{protocol_name, Config, Entry};
use crate::efi::console::{self, putc};
use crate::efi::*;
use crate::{kprint, st};

const ATTR_NORMAL: u8 = 0x07;
const ATTR_SELECT: u8 = 0x70;

const CMDLINE_MAX: usize = 512;

fn attr(a: u8) {
    console::set_color(a);
}

fn hline(x: i32, y: i32, width: i32) {
    attr(ATTR_NORMAL);
    console::set_cursor(x, y);
    putc('+');
    for _ in 0..width {
        putc('-');
    }
    putc('+');
}

fn draw_line(x: i32, y: i32, width: i32, text: &str, selected: bool) {
    attr(ATTR_NORMAL);
    console::set_cursor(x, y);
    putc('|');
    putc(' ');

    if selected {
        attr(ATTR_SELECT);
    }
    let mut used = 1;
    let mut printed = 0i32;
    let limit = (width - 2).max(0);
    let mut chars = text.chars();
    while printed < limit {
        let Some(c) = chars.next() else { break };
        putc(c);
        printed += 1;
    }
    used += printed;
    while used < width {
        putc(' ');
        used += 1;
    }

    attr(ATTR_NORMAL);
    putc('|');
}

fn format_entry(buf: &mut [u8; 192], index: usize, entry: &Entry) -> usize {
    let mut p = 0usize;
    let push = |buf: &mut [u8; 192], p: &mut usize, b: u8| {
        if *p + 1 < buf.len() {
            buf[*p] = b;
            *p += 1;
        }
    };

    if index < 9 {
        push(buf, &mut p, b'1' + index as u8);
    } else {
        push(buf, &mut p, b'1' + (index / 10) as u8);
        push(buf, &mut p, b'0' + (index % 10) as u8);
    }
    push(buf, &mut p, b'.');
    push(buf, &mut p, b' ');

    let title = if entry.title.is_empty() {
        "(unnamed)"
    } else {
        entry.title.as_str()
    };
    for b in title.bytes() {
        push(buf, &mut p, b);
    }

    let proto = protocol_name(entry.protocol);
    if p + 3 + proto.len() < buf.len() - 1 {
        push(buf, &mut p, b' ');
        push(buf, &mut p, b' ');
        push(buf, &mut p, b'[');
        for b in proto.bytes() {
            push(buf, &mut p, b);
        }
        push(buf, &mut p, b']');
    }
    p
}

fn draw_menu(cfg: &Config, sel: usize, remaining: i32) {
    attr(ATTR_NORMAL);
    console::clear();

    let mut width = 44i32;
    for entry in cfg.entries.iter().take(cfg.entry_count) {
        let l = entry.title.len() as i32 + 18;
        width = width.max(l);
    }
    width = width.min(52);

    let x = 2;
    let mut y = 2;
    hline(x, y, width);
    y += 1;

    let mut buf = [0u8; 192];
    for (i, entry) in cfg.entries.iter().take(cfg.entry_count).enumerate() {
        let n = format_entry(&mut buf, i, entry);
        let text = core::str::from_utf8(&buf[..n]).unwrap_or("");
        draw_line(x, y, width, text, i == sel);
        y += 1;
    }

    hline(x, y, width);
    y += 1;

    console::set_cursor(x, y + 1);
    if remaining > 0 {
        kprint!("Autoboot in {} seconds. [Any key] to pause", remaining);
    } else {
        kprint!("Autoboot paused. Press Enter to boot");
    }
    console::set_cursor(x, y + 2);
    kprint!("Up/Down: select  Enter: boot  e: edit cmdline");
}

fn poll_key() -> Option<EfiInputKey> {
    let st_ref = (unsafe { st().as_ref() })?;
    let con_in = st_ref.con_in;
    if con_in.is_null() {
        return None;
    }
    let mut key = EfiInputKey {
        scan_code: 0,
        unicode_char: 0,
    };
    let status = unsafe { ((*con_in).read_key_stroke)(con_in, &mut key) };
    if failed(status) {
        None
    } else {
        Some(key)
    }
}

fn stall_10ms() {
    if let Some(bs) = crate::boot_services() {
        unsafe {
            let _ = (bs.stall)(10_000);
        }
    }
}

struct EditBuf {
    buf: [u8; CMDLINE_MAX],
    len: usize,
    pos: usize,
}

impl EditBuf {
    fn new(src: &str) -> Self {
        let mut buf = [0u8; CMDLINE_MAX];
        let n = src.len().min(CMDLINE_MAX - 1);
        buf[..n].copy_from_slice(&src.as_bytes()[..n]);
        Self {
            buf,
            len: n,
            pos: n,
        }
    }

    fn as_str(&self) -> &str {
        core::str::from_utf8(&self.buf[..self.len]).unwrap_or("")
    }

    fn insert(&mut self, c: u8) {
        if self.len + 1 >= CMDLINE_MAX {
            return;
        }
        self.buf.copy_within(self.pos..self.len, self.pos + 1);
        self.buf[self.pos] = c;
        self.pos += 1;
        self.len += 1;
    }

    fn backspace(&mut self) {
        if self.pos == 0 {
            return;
        }
        self.buf.copy_within(self.pos..self.len, self.pos - 1);
        self.pos -= 1;
        self.len -= 1;
    }

    fn delete(&mut self) {
        if self.pos >= self.len {
            return;
        }
        self.buf.copy_within(self.pos + 1..self.len, self.pos);
        self.len -= 1;
    }
}

fn edit_entry(entry: &mut Entry) {
    let mut eb = EditBuf::new(entry.cmdline.as_str());
    let mut redraw = true;

    loop {
        if redraw {
            attr(ATTR_NORMAL);
            console::clear();
            console::set_cursor(2, 2);
            kprint!("Edit kernel command line");
            console::set_cursor(2, 3);
            kprint!("{}", entry.title.as_str());
            console::set_cursor(2, 5);
            kprint!("> ");

            let start = eb.pos.saturating_sub(72);
            let visible = (eb.len - start).min(72);
            for i in 0..visible {
                putc(eb.buf[start + i] as char);
            }
            console::set_cursor(2, 7);
            kprint!("Left/Right: move  Home/End: jump  Delete: erase");
            console::set_cursor(2, 8);
            kprint!("Enter: save  Esc: cancel  Backspace: erase left");
            console::set_cursor(4 + (eb.pos - start) as i32, 5);
            redraw = false;
        }

        let Some(key) = poll_key() else {
            stall_10ms();
            continue;
        };

        match key.scan_code {
            EFI_SCAN_LEFT => {
                if eb.pos > 0 {
                    eb.pos -= 1;
                }
                redraw = true;
                continue;
            }
            EFI_SCAN_RIGHT => {
                if eb.pos < eb.len {
                    eb.pos += 1;
                }
                redraw = true;
                continue;
            }
            EFI_SCAN_HOME => {
                eb.pos = 0;
                redraw = true;
                continue;
            }
            EFI_SCAN_END => {
                eb.pos = eb.len;
                redraw = true;
                continue;
            }
            EFI_SCAN_DELETE => {
                eb.delete();
                redraw = true;
                continue;
            }
            _ => {}
        }

        match key.unicode_char {
            0x0D | 0x0A => {
                entry.cmdline.set(eb.as_str());
                return;
            }
            0x1B => return,
            0x08 => {
                eb.backspace();
                redraw = true;
            }
            c @ 0x20..=0x7E => {
                eb.insert(c as u8);
                redraw = true;
            }
            _ => {}
        }
    }
}

pub fn menu_select(cfg: &mut Config) -> usize {
    let mut sel = cfg.default_index;
    let mut remaining = cfg.timeout;
    let mut redraw = true;

    if cfg.entry_count <= 1 && remaining == 0 {
        return sel;
    }

    loop {
        if redraw {
            draw_menu(cfg, sel, remaining);
            redraw = false;
        }

        for _ in 0..100 {
            while let Some(key) = poll_key() {
                remaining = 0;

                if key.scan_code == EFI_SCAN_UP {
                    sel = (sel + cfg.entry_count - 1) % cfg.entry_count;
                } else if key.scan_code == EFI_SCAN_DOWN {
                    sel = (sel + 1) % cfg.entry_count;
                } else if key.unicode_char == 0x0D || key.unicode_char == 0x0A {
                    attr(ATTR_NORMAL);
                    return sel;
                } else if key.unicode_char == b'e' as u16 || key.unicode_char == b'E' as u16 {
                    edit_entry(&mut cfg.entries[sel]);
                } else if key.unicode_char == 0x1B {
                    sel = cfg.default_index;
                }
                redraw = true;
            }
            if redraw {
                break;
            }
            stall_10ms();
        }
        if redraw {
            continue;
        }

        if remaining > 0 {
            remaining -= 1;
            redraw = true;
            if remaining == 0 {
                attr(ATTR_NORMAL);
                return sel;
            }
        }
    }
}
