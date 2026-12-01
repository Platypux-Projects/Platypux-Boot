// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 PlatypuxOS contributors
// 内置的信任锚：被信任证书的 SHA-256 指纹表。
//
// 与 Linux 的做法一样，信任锚是编译进镜像的，运行时不可更改；换钥必须重编引导器。
// 表由 keys/trusted.sha256 提供，改完证书跑一次 tools/sign.sh trust。

use crate::crypto::sha256;

pub const MAX_TRUSTED: usize = 8;

const BUILTIN: &str = include_str!("../keys/trusted.sha256");

pub struct Trusted {
    fps: [[u8; 32]; MAX_TRUSTED],
    count: usize,
}

impl Trusted {
    const fn empty() -> Self {
        Self {
            fps: [[0u8; 32]; MAX_TRUSTED],
            count: 0,
        }
    }

    /// 解析 `<64 位十六进制指纹> [注释]` 行，`#` 起注释整行。
    pub fn parse(text: &str) -> Self {
        let mut t = Self::empty();
        for line in text.lines() {
            let line = match line.find('#') {
                Some(i) => &line[..i],
                None => line,
            };
            let line = line.trim();
            if line.len() < 64 {
                continue;
            }
            let Some(fp) = hex32(&line[..64]) else {
                continue;
            };
            if t.count == MAX_TRUSTED {
                break;
            }
            t.fps[t.count] = fp;
            t.count += 1;
        }
        t
    }

    pub fn builtin() -> Self {
        Self::parse(BUILTIN)
    }

    pub fn count(&self) -> usize {
        self.count
    }

    pub fn contains(&self, fp: &[u8; 32]) -> bool {
        let mut hit = false;
        for stored in self.fps.iter().take(self.count) {
            let mut diff = 0u8;
            for (a, b) in stored.iter().zip(fp.iter()) {
                diff |= a ^ b;
            }
            hit |= diff == 0;
        }
        hit
    }
}

fn hex32(s: &str) -> Option<[u8; 32]> {
    let b = s.as_bytes();
    if b.len() != 64 {
        return None;
    }
    let mut out = [0u8; 32];
    for (i, byte) in out.iter_mut().enumerate() {
        let hi = hex_digit(b[i * 2])?;
        let lo = hex_digit(b[i * 2 + 1])?;
        *byte = (hi << 4) | lo;
    }
    Some(out)
}

fn hex_digit(c: u8) -> Option<u8> {
    match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        b'A'..=b'F' => Some(c - b'A' + 10),
        _ => None,
    }
}

/// 证书指纹：对整段 DER 取 SHA-256，与 `openssl x509 -fingerprint -sha256` 一致。
pub fn fingerprint(cert_der: &[u8]) -> [u8; 32] {
    sha256(cert_der)
}
