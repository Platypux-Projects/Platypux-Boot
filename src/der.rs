// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 PlatypuxOS contributors
// DER 的最小读取器：只够走 PKCS#7 的固定结构。
//
// 不解析多字节标签、不认不定长编码，遇到就返回 None——PKCS#7 签名里不会出现，
// 出现了也说明不是我们该接受的输入。

pub const TAG_INTEGER: u8 = 0x02;
pub const TAG_BIT_STRING: u8 = 0x03;
pub const TAG_OCTET_STRING: u8 = 0x04;
pub const TAG_OID: u8 = 0x06;
pub const TAG_SEQUENCE: u8 = 0x30;
pub const TAG_SET: u8 = 0x31;

/// 上下文相关的构造类型：[0] EXPECTED / IMPLICIT 都是 0xa0 起。
pub const TAG_CTX0: u8 = 0xa0;

#[derive(Clone, Copy)]
pub struct Tlv<'a> {
    pub tag: u8,
    /// 整个 TLV（头部 + body），算证书指纹时要逐字节喂给哈希。
    pub full: &'a [u8],
    pub body: &'a [u8],
    rest: &'a [u8],
}

impl<'a> Tlv<'a> {
    pub fn parse(data: &'a [u8]) -> Option<Tlv<'a>> {
        let (&tag, tail) = data.split_first()?;
        // 低 5 位全 1 表示标签号还有后续字节，这里不支持。
        if tag & 0x1f == 0x1f {
            return None;
        }
        let (&first, tail) = tail.split_first()?;
        let (len, tail) = if first < 0x80 {
            (first as usize, tail)
        } else {
            let n = (first & 0x7f) as usize;
            if n == 0 || n > 4 || tail.len() < n {
                return None;
            }
            let mut v = 0usize;
            for &b in &tail[..n] {
                v = (v << 8) | b as usize;
            }
            (v, &tail[n..])
        };
        if tail.len() < len {
            return None;
        }
        let head = data.len() - tail.len();
        Some(Tlv {
            tag,
            full: &data[..head + len],
            body: &tail[..len],
            rest: &tail[len..],
        })
    }

    /// 紧跟在当前 TLV 后面的字节。
    pub fn rest(&self) -> &'a [u8] {
        self.rest
    }

    pub fn children(&self) -> Children<'a> {
        Children { data: self.body }
    }

    pub fn is(&self, tag: u8) -> bool {
        self.tag == tag
    }
}

pub struct Children<'a> {
    data: &'a [u8],
}

impl<'a> Iterator for Children<'a> {
    type Item = Tlv<'a>;

    fn next(&mut self) -> Option<Tlv<'a>> {
        if self.data.is_empty() {
            return None;
        }
        let tlv = Tlv::parse(self.data)?;
        // 长度对不上时 Tlv::parse 已经返回 None，这里用 rest 推进。
        self.data = tlv.rest;
        Some(tlv)
    }
}

/// 比较 OID 的 body 部分，避开点分字符串。
pub fn oid_eq(tlv: &Tlv, want: &[u8]) -> bool {
    tlv.tag == TAG_OID && tlv.body == want
}

pub const OID_SIGNED_DATA: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x07, 0x02];
pub const OID_MESSAGE_DIGEST: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x09, 0x04];
pub const OID_SHA256: &[u8] = &[0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02, 0x01];
pub const OID_RSA_ENCRYPTION: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x01];
pub const OID_SHA256_RSA: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x0b];

/// 把一段 body 重新包成 `tag || len || body` 喂给哈希。
///
/// signedAttrs 在 SignerInfo 里是按 IMPLICIT [0] 编码的，签名算的却是
/// 把它当成 `SET OF Attribute`（0x31）重新编码后的字节，所以只能自己拼头部。
pub fn hash_wrapped(hasher: &mut crate::crypto::Hasher, tag: u8, body: &[u8]) {
    hasher.update(&[tag]);
    let len = body.len();
    if len < 0x80 {
        hasher.update(&[len as u8]);
    } else if len <= 0xff {
        hasher.update(&[0x81, len as u8]);
    } else if len <= 0xffff {
        hasher.update(&[0x82, (len >> 8) as u8, len as u8]);
    } else {
        hasher.update(&[0x83, (len >> 16) as u8, (len >> 8) as u8, len as u8]);
    }
    hasher.update(body);
}
