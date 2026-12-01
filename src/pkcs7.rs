// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 PlatypuxOS contributors
// PKCS#7 / CMS SignedData 验签，格式与 Linux 内核签名一致。
//
// `scripts/sign-file` 产出的就是这段 DER：一层 ContentInfo 包住 SignedData，
// 里面带签名者的 X.509 证书。内核用 `verify_pkcs7_signature()` 验它，我们这里
// 只做 bootloader 需要的那一小块：
//
//   * 只认 SignedData，只认 SHA-256 摘要、RSA-2048 PKCS#1 v1.5 签名；
//   * 证书必须在内置信任表里，验证用证书自带公钥，不做链式校验；
//   * 带 signedAttrs 的签名按 CMS 规定先验 signedAttrs，再比对 messageDigest；
//   * 不带 signedAttrs（`openssl cms -sign -noattr`，sign-file 的默认做法）时
//     签名直接盖在内容摘要上。
//
// 任何一步不合规都拒绝，不做“降级继续”。

use crate::crypto::{self, Hasher};
use crate::der::*;
use crate::keys::{self, Trusted};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Malformed,
    NotSignedData,
    UnsupportedDigest,
    UnsupportedKey,
    NoCertificate,
    UntrustedKey,
    BadSignature,
    MissingDigest,
}

impl Error {
    pub fn msg(self) -> &'static str {
        match self {
            Self::Malformed => "signature blob is not valid DER",
            Self::NotSignedData => "signature is not PKCS#7 SignedData",
            Self::UnsupportedDigest => "unsupported digest algorithm (need SHA-256)",
            Self::UnsupportedKey => "unsupported key (need RSA-2048)",
            Self::NoCertificate => "signature carries no certificate",
            Self::UntrustedKey => "signing certificate is not in the trusted list",
            Self::BadSignature => "signature does not match the file",
            Self::MissingDigest => "signed attributes carry no messageDigest",
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Outcome {
    pub fingerprint: [u8; 32],
    /// 签名是否带 signedAttrs（`openssl cms` 不带 `-noattr` 时会有）。
    pub attributes: bool,
}

/// `content_hash` 是被签文件内容的 SHA-256。
pub fn verify(cms: &[u8], content_hash: &[u8; 32], trusted: &Trusted) -> Result<Outcome, Error> {
    let top = Tlv::parse(cms).ok_or(Error::Malformed)?;
    if !top.is(TAG_SEQUENCE) {
        return Err(Error::Malformed);
    }

    let mut outer = top.children();
    let oid = outer.next().ok_or(Error::Malformed)?;
    if !oid_eq(&oid, OID_SIGNED_DATA) {
        return Err(Error::NotSignedData);
    }
    let explicit = outer.next().ok_or(Error::Malformed)?;
    if !explicit.is(TAG_CTX0) {
        return Err(Error::NotSignedData);
    }
    let sd = Tlv::parse(explicit.body).ok_or(Error::Malformed)?;
    if !sd.is(TAG_SEQUENCE) {
        return Err(Error::NotSignedData);
    }

    // SignedData ::= SEQUENCE { version, digestAlgorithms, encapContentInfo,
    //                           [0] certificates, [1] crls, signerInfos }
    let mut certificates: Option<Tlv> = None;
    let mut signer_infos: Option<Tlv> = None;
    for child in sd.children() {
        if child.is(TAG_CTX0) {
            certificates = Some(child);
        } else if child.is(TAG_SET) {
            // digestAlgorithms 也是 SET，但它排在前面，取最后一个就是 signerInfos。
            signer_infos = Some(child);
        }
    }
    let certificates = certificates.ok_or(Error::NoCertificate)?;
    let signer_infos = signer_infos.ok_or(Error::Malformed)?;

    let mut trusted_keys: [Option<crypto::RsaKey>; keys::MAX_TRUSTED] = [None; keys::MAX_TRUSTED];
    let mut fps = [[0u8; 32]; keys::MAX_TRUSTED];
    let mut candidates = 0usize;
    let mut saw_cert = false;
    for cert in certificates.children() {
        if !cert.is(TAG_SEQUENCE) {
            // 其它 CertificateChoices（属性证书等）不参与验签。
            continue;
        }
        saw_cert = true;
        let fp = keys::fingerprint(cert.full);
        if !trusted.contains(&fp) || candidates == keys::MAX_TRUSTED {
            continue;
        }
        let Some(key) = cert_rsa_key(&cert) else {
            continue;
        };
        trusted_keys[candidates] = Some(key);
        fps[candidates] = fp;
        candidates += 1;
    }
    if !saw_cert {
        return Err(Error::NoCertificate);
    }
    if candidates == 0 {
        return Err(Error::UntrustedKey);
    }

    for si in signer_infos.children() {
        let parsed = parse_signer_info(&si)?;
        // 先把摘要算出来：这一步跟用哪把钥匙无关。
        let digest = match parsed.signed_attrs {
            Some(attrs) => {
                let mut h = Hasher::new();
                hash_wrapped(&mut h, TAG_SET, attrs.body);
                let attrs_hash = h.finish();
                let md = find_attr(attrs.body, OID_MESSAGE_DIGEST).ok_or(Error::MissingDigest)?;
                if !octets_eq(&md, content_hash)? {
                    continue;
                }
                attrs_hash
            }
            None => *content_hash,
        };

        for i in 0..candidates {
            let Some(key) = trusted_keys[i] else {
                continue;
            };
            if crypto::rsa_verify(&key, parsed.signature, &digest) {
                return Ok(Outcome {
                    fingerprint: fps[i],
                    attributes: parsed.signed_attrs.is_some(),
                });
            }
        }
    }

    Err(Error::BadSignature)
}

struct SignerInfo<'a> {
    signed_attrs: Option<Tlv<'a>>,
    signature: &'a [u8],
}

fn parse_signer_info<'a>(si: &Tlv<'a>) -> Result<SignerInfo<'a>, Error> {
    if !si.is(TAG_SEQUENCE) {
        return Err(Error::Malformed);
    }
    let mut it = si.children();
    let _version = it.next().ok_or(Error::Malformed)?;
    let _sid = it.next().ok_or(Error::Malformed)?;

    let digest_alg = it.next().ok_or(Error::Malformed)?;
    if !alg_is(&digest_alg, OID_SHA256) {
        return Err(Error::UnsupportedDigest);
    }

    let mut signed_attrs = None;
    let mut next = it.next().ok_or(Error::Malformed)?;
    if next.is(TAG_CTX0) {
        signed_attrs = Some(next);
        next = it.next().ok_or(Error::Malformed)?;
    }
    // next 是 signatureAlgorithm。RSA 有两张常见写法：裸 rsaEncryption，
    // 或者 sha256WithRSAEncryption。PSS、ECDSA 之类进了这里就没法用 RSA
    // 数学去验，必须明确拒绝，不能拿公钥硬算。
    if !next.is(TAG_SEQUENCE) {
        return Err(Error::Malformed);
    }
    let rsa_alg = match next.children().next() {
        Some(o) => oid_eq(&o, OID_RSA_ENCRYPTION) || oid_eq(&o, OID_SHA256_RSA),
        None => false,
    };
    if !rsa_alg {
        return Err(Error::UnsupportedKey);
    }
    let signature = it.next().ok_or(Error::Malformed)?;
    if !signature.is(TAG_OCTET_STRING) {
        return Err(Error::Malformed);
    }

    Ok(SignerInfo {
        signed_attrs,
        signature: signature.body,
    })
}

fn alg_is(alg: &Tlv, oid: &[u8]) -> bool {
    if !alg.is(TAG_SEQUENCE) {
        return false;
    }
    match alg.children().next() {
        Some(o) => oid_eq(&o, oid),
        None => false,
    }
}

/// 在 signedAttrs 里找某个属性，返回它 SET 里的第一个值。
fn find_attr<'a>(attrs: &'a [u8], oid: &[u8]) -> Option<Tlv<'a>> {
    let mut data = attrs;
    while !data.is_empty() {
        let attr = Tlv::parse(data)?;
        data = attr.rest();
        if !attr.is(TAG_SEQUENCE) {
            continue;
        }
        let mut it = attr.children();
        let Some(id) = it.next() else { continue };
        if !oid_eq(&id, oid) {
            continue;
        }
        let Some(set) = it.next() else { continue };
        if !set.is(TAG_SET) {
            continue;
        }
        return set.children().next();
    }
    None
}

fn octets_eq(value: &Tlv, want: &[u8; 32]) -> Result<bool, Error> {
    if !value.is(TAG_OCTET_STRING) || value.body.len() != want.len() {
        return Err(Error::Malformed);
    }
    let mut diff = 0u8;
    for (a, b) in value.body.iter().zip(want.iter()) {
        diff |= a ^ b;
    }
    Ok(diff == 0)
}

fn cert_rsa_key(cert: &Tlv) -> Option<crypto::RsaKey> {
    let tbs = cert.children().next()?;
    if !tbs.is(TAG_SEQUENCE) {
        return None;
    }
    // tbsCertificate 里 SEQUENCE 很多（签名算法、签发者、有效期、主体……），
    // 只有 SubjectPublicKeyInfo 是“算法 + BIT STRING”的形状。这里不能用 `?`
    // 提前返回：主体名之类的 SEQUENCE 只有一个子项，`?` 会把整个证书判死。
    for child in tbs.children() {
        if !child.is(TAG_SEQUENCE) {
            continue;
        }
        let mut it = child.children();
        let (Some(alg), Some(bits)) = (it.next(), it.next()) else {
            continue;
        };
        if alg.is(TAG_SEQUENCE) && bits.is(TAG_BIT_STRING) {
            return rsa_spki(&alg, &bits);
        }
    }
    None
}

/// SubjectPublicKeyInfo ::= SEQUENCE { algorithm, subjectPublicKey BIT STRING }
fn rsa_spki(alg: &Tlv, bits: &Tlv) -> Option<crypto::RsaKey> {
    if !alg_is(alg, OID_RSA_ENCRYPTION) {
        return None;
    }
    // BIT STRING 第一个字节是未用位数，RSA 公钥这里必须是 0。
    if bits.body.first().copied() != Some(0) {
        return None;
    }
    let spk = Tlv::parse(&bits.body[1..])?;
    if !spk.is(TAG_SEQUENCE) {
        return None;
    }
    let mut it = spk.children();
    let n = it.next()?;
    let e = it.next()?;
    if !n.is(TAG_INTEGER) {
        return None;
    }

    let mut modulus = [0u8; crypto::RSA_BYTES];
    let raw = trim_zeros(n.body);
    if raw.len() > crypto::RSA_BYTES {
        return None;
    }
    modulus[crypto::RSA_BYTES - raw.len()..].copy_from_slice(raw);

    let exp = trim_zeros(e.body);
    if exp.len() > 4 {
        return None;
    }
    let mut e32 = 0u32;
    for &b in exp {
        e32 = (e32 << 8) | b as u32;
    }
    if e32 < 3 || e32 & 1 == 0 {
        return None;
    }

    Some(crypto::RsaKey { n: modulus, e: e32 })
}

fn trim_zeros(b: &[u8]) -> &[u8] {
    let mut i = 0;
    while i + 1 < b.len() && b[i] == 0 {
        i += 1;
    }
    &b[i..]
}
