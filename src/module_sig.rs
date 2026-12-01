// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 PlatypuxOS contributors
// Linux 模块签名的尾部布局。
//
// `scripts/sign-file` 把签名直接追加在模块后面：
//
//     [模块数据][签名][struct module_signature][~Module signature appended~\n]
//
// 结构体定长 12 字节，魔数含结尾换行共 28 字节。内核的 module_sig_check()
// 就是从这个魔数往回找的，我们照抄，好处是拿现成签名过的模块能直接加载。

/// 魔数，注意结尾那个换行也是它的一部分。
pub const MAGIC: &[u8] = b"~Module signature appended~\n";

/// `struct module_signature` 的固定长度。
pub const STRUCT_SIZE: usize = 12;

/// 尾部固定占用的字节数。
pub const TRAILER: usize = MAGIC.len() + STRUCT_SIZE;

/// `id_type == PKEY_ID_PKCS7`：签名本身就是一段 PKCS#7，不再单列
/// signer/key_id，这也是 sign-file 唯一会写的类型。
pub const PKEY_ID_PKCS7: u8 = 2;

pub struct Split<'a> {
    /// 真正属于模块的数据，签名之前的部分。
    pub content: &'a [u8],
    /// 只是签名，不含尾部结构体。
    pub signature: &'a [u8],
}

pub fn has_trailer(data: &[u8]) -> bool {
    let n = data.len();
    n >= TRAILER && &data[n - MAGIC.len()..] == MAGIC
}

/// 按尾部结构体切出 (内容, 签名)。结构体自身不自洽时返回 None。
pub fn split(data: &[u8]) -> Option<Split<'_>> {
    if !has_trailer(data) {
        return None;
    }
    let struct_at = data.len() - TRAILER;
    let raw = &data[struct_at + 8..struct_at + 12];
    let sig_len = u32::from_be_bytes([raw[0], raw[1], raw[2], raw[3]]) as usize;
    if sig_len == 0 || sig_len > struct_at {
        return None;
    }
    Some(Split {
        content: &data[..struct_at - sig_len],
        signature: &data[struct_at - sig_len..struct_at],
    })
}
