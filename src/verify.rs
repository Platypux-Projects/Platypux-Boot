// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 PlatypuxOS contributors
// 加载前的签名校验。签名格式跟 Linux 走，两种都认：
//
//   1. 旁挂 `<file>.sig`：内容就是 PKCS#7 DER，等价于 `openssl cms -sign
//      -binary -noattr -outform DER`，也是 `scripts/sign-file` 写进模块尾部的那段。
//   2. 追加在文件尾：`[数据][签名][12 字节 struct module_signature][魔数]`，
//      即 Linux 模块签名的原始布局。内核镜像不放这条路上——bzImage 的大小
//      字段是按整个文件算的，尾巴多出几十字节就没法加载了。
//
// 校验发生在把文件读进内存之后、解析之前，所以被篡改的镜像一进来就被挡住。

use crate::crypto::sha256;
use crate::efi::fs;
use crate::keys::Trusted;
use crate::kprint;
use crate::module_sig;
use crate::pkcs7;
use crate::secureboot::{self, Mode};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// 按文件长度使用的东西：内核镜像、initrd、dtb。只认旁挂签名，
    /// 因为调用方拿到的字节会原样当成整个镜像。
    Image,
    /// 模块这类不透明 blob：既认旁挂签名，也认 Linux 的尾部追加签名。
    Module,
}

enum Verdict {
    Signed {
        fp: [u8; 32],
        how: &'static str,
        attrs: bool,
    },
    Missing,
    Bad(pkcs7::Error),
    /// 尾部有魔数，但结构体里的长度立不住。
    BadTrailer,
    /// 内核这类整个文件当镜像用的东西，不接受追加签名。
    AppendedOnImage,
}

/// 校验一个要加载的文件。返回 false 表示必须放弃启动。
pub fn check_file(path: &str, kind: Kind) -> bool {
    let st = secureboot::state();
    if st.mode == Mode::Off {
        return true;
    }

    let Some(blob) = fs::load_alloc(path) else {
        // 读不到文件时交给调用者报“文件不存在”，这里不重复判死。
        kprint!("Verify: cannot read {}\n", path);
        return st.mode != Mode::Enforce;
    };
    let data = blob.as_slice();

    let mut buf = [0u8; 320];
    let sig_path = join(path, ".sig", &mut buf);
    let detached = sig_path.and_then(fs::load_alloc);

    let verdict = match locate(kind, data, detached.as_ref()) {
        Ok((cms, content, how)) => {
            let trusted = Trusted::builtin();
            let hash = sha256(content);
            match pkcs7::verify(cms, &hash, &trusted) {
                Ok(out) => Verdict::Signed {
                    fp: out.fingerprint,
                    how,
                    attrs: out.attributes,
                },
                Err(e) => Verdict::Bad(e),
            }
        }
        Err(v) => v,
    };

    match verdict {
        Verdict::Signed { fp, how, attrs } => {
            kprint!(
                "Verify {}: ok, {} cert {}, {}{}\n",
                path,
                how,
                Fp(&fp),
                if attrs { "attrs" } else { "no attrs" },
                if st.secure_boot { "" } else { ", sb off" }
            );
            true
        }
        Verdict::Missing => {
            if st.mode == Mode::Enforce {
                kprint!(
                    "Verify {}: no signature, refusing to boot (verify={})\n",
                    path,
                    st.mode.name()
                );
                false
            } else {
                kprint!(
                    "Verify {}: unsigned, allowed (Secure Boot off, verify={})\n",
                    path,
                    st.mode.name()
                );
                true
            }
        }
        Verdict::Bad(e) => {
            kprint!("Verify {}: {}, refusing to boot\n", path, e.msg());
            false
        }
        Verdict::BadTrailer => {
            kprint!(
                "Verify {}: appended signature trailer is inconsistent, refusing to boot\n",
                path
            );
            false
        }
        Verdict::AppendedOnImage => {
            kprint!(
                "Verify {}: image carries an appended signature, use a detached .sig, refusing to boot\n",
                path
            );
            false
        }
    }
}

/// 选出签名和它覆盖的内容。旁挂签名优先，因为它覆盖整个文件。
type Located<'a> = (&'a [u8], &'a [u8], &'static str);

fn locate<'a>(
    kind: Kind,
    data: &'a [u8],
    detached: Option<&'a fs::Blob>,
) -> Result<Located<'a>, Verdict> {
    if let Some(sig) = detached {
        return Ok((sig.as_slice(), data, "detached"));
    }
    if kind == Kind::Image {
        if module_sig::has_trailer(data) {
            return Err(Verdict::AppendedOnImage);
        }
        return Err(Verdict::Missing);
    }

    match module_sig::split(data) {
        Some(sm) => Ok((sm.signature, sm.content, "appended")),
        None if module_sig::has_trailer(data) => Err(Verdict::BadTrailer),
        None => Err(Verdict::Missing),
    }
}

fn join<'a>(path: &str, suffix: &str, buf: &'a mut [u8; 320]) -> Option<&'a str> {
    let p = path.as_bytes();
    let s = suffix.as_bytes();
    let n = p.len() + s.len();
    if n >= buf.len() {
        return None;
    }
    buf[..p.len()].copy_from_slice(p);
    buf[p.len()..n].copy_from_slice(s);
    core::str::from_utf8(&buf[..n]).ok()
}

struct Fp<'a>(&'a [u8; 32]);

impl core::fmt::Display for Fp<'_> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        for b in &self.0[..8] {
            write!(f, "{:02x}", b)?;
        }
        Ok(())
    }
}
