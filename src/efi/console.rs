// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 PlatypuxOS contributors
use super::*;
use crate::sync::SyncCell;
use crate::term;

/// 输出走哪儿：固件的 ConOut，还是我们自己画到帧缓冲上。
pub const BACKEND_EFI: u8 = 0;
pub const BACKEND_FB: u8 = 1;

static OUT: SyncCell<*mut EfiSimpleTextOutputProtocol> = SyncCell::new(core::ptr::null_mut());
static BACKEND: SyncCell<u8> = SyncCell::new(BACKEND_EFI);
static COLS: SyncCell<i32> = SyncCell::new(80);
static ROWS: SyncCell<i32> = SyncCell::new(25);
static ATTR: SyncCell<u8> = SyncCell::new(EFI_LIGHTGRAY);

const CRLF: [Char16; 3] = [b'\r' as Char16, b'\n' as Char16, 0];
const CR: [Char16; 2] = [b'\r' as Char16, 0];
const BS: [Char16; 2] = [0x08, 0];

#[inline]
fn out() -> *mut EfiSimpleTextOutputProtocol {
    OUT.load()
}

#[inline]
fn on_fb() -> bool {
    BACKEND.load() == BACKEND_FB
}

/// 切到帧缓冲终端。切换那一刻屏幕上的固件文字就没了（下一帧全部重画）。
pub fn set_backend(backend: u8) {
    BACKEND.store(backend);
}

pub fn backend() -> u8 {
    BACKEND.load()
}

unsafe fn out_string(s: *const Char16) {
    let o = out();
    if !o.is_null() && !s.is_null() {
        let _ = ((*o).output_string)(o, s);
    }
}

pub fn init(st: *mut EfiSystemTable) {
    let Some(st_ref) = (unsafe { st.as_ref() }) else {
        return;
    };
    OUT.store(st_ref.con_out);
    let o = out();
    if o.is_null() {
        return;
    }

    unsafe {
        let _ = ((*o).reset)(o, 0);
        let _ = ((*o).set_attribute)(o, EFI_LIGHTGRAY as usize);
        let _ = ((*o).enable_cursor)(o, 1);

        let mode = (*o).mode;
        if let Some(mode_ref) = mode.as_ref() {
            let mut cols: usize = 0;
            let mut rows: usize = 0;
            let status = ((*o).query_mode)(o, mode_ref.mode as usize, &mut cols, &mut rows);
            if !failed(status) && cols != 0 && rows != 0 {
                COLS.store(cols as i32);
                ROWS.store(rows as i32);
            }
        }
        let _ = ((*o).clear_screen)(o);
        let _ = ((*o).set_cursor_position)(o, 0, 0);
    }
    ATTR.store(EFI_LIGHTGRAY);
}

pub fn columns() -> i32 {
    if on_fb() {
        return term::columns();
    }
    COLS.load()
}

pub fn rows() -> i32 {
    if on_fb() {
        return term::rows();
    }
    ROWS.load()
}

pub fn clear() {
    if on_fb() {
        term::set_attr(ATTR.load());
        term::clear();
        return;
    }
    let o = out();
    if o.is_null() {
        return;
    }
    unsafe {
        let _ = ((*o).clear_screen)(o);
        let _ = ((*o).set_attribute)(o, ATTR.load() as usize);
        let _ = ((*o).set_cursor_position)(o, 0, 0);
    }
}

pub fn set_color(attr: u8) {
    ATTR.store(attr);
    if on_fb() {
        term::set_attr(attr);
        return;
    }
    let o = out();
    if !o.is_null() {
        unsafe {
            let _ = ((*o).set_attribute)(o, attr as usize);
        }
    }
}

pub fn set_cursor(x: i32, y: i32) {
    if on_fb() {
        term::set_cursor(x, y);
        return;
    }
    let o = out();
    if o.is_null() {
        return;
    }
    let cols = COLS.load();
    let rows = ROWS.load();
    let x = x.max(0).min(if cols > 0 { cols - 1 } else { 0 });
    let y = y.max(0).min(if rows > 0 { rows - 1 } else { 0 });
    unsafe {
        let _ = ((*o).set_cursor_position)(o, x as usize, y as usize);
    }
}

struct LineBuf {
    buf: [Char16; 128],
    used: usize,
}

impl LineBuf {
    fn new() -> Self {
        Self {
            buf: [0; 128],
            used: 0,
        }
    }

    fn flush(&mut self) {
        if self.used == 0 {
            return;
        }
        self.buf[self.used] = 0;
        unsafe { out_string(self.buf.as_ptr()) };
        self.used = 0;
    }

    fn push(&mut self, ch: Char16) {
        self.buf[self.used] = ch;
        self.used += 1;
        if self.used == self.buf.len() - 1 {
            self.flush();
        }
    }
}

pub fn puts(s: &str) {
    if on_fb() {
        term::puts(s);
        return;
    }
    if out().is_null() {
        return;
    }
    let mut line = LineBuf::new();
    for c in s.chars() {
        match c {
            '\n' => {
                line.flush();
                unsafe { out_string(CRLF.as_ptr()) };
            }
            '\r' => {
                line.flush();
                unsafe { out_string(CR.as_ptr()) };
            }
            '\u{8}' => {
                line.flush();
                unsafe { out_string(BS.as_ptr()) };
            }
            _ => {
                let code = if (c as u32) <= 0xFFFF {
                    c as u16
                } else {
                    b'?' as u16
                };
                line.push(code);
            }
        }
    }
    line.flush();
}

pub fn putc(c: char) {
    let mut buf = [0u8; 4];
    puts(c.encode_utf8(&mut buf));
}

pub struct Writer;

impl core::fmt::Write for Writer {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        puts(s);
        Ok(())
    }
}
