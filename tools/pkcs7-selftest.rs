// SPDX-License-Identifier: Apache-2.0
// 宿主机验签自测：拿 OpenSSL 真实产出的 PKCS#7 跑 pkcs7.rs / module_sig.rs。
// 编译方式见 tools/pkcs7-selftest.sh，不进 EFI 产物。

#[path = "../src/crypto.rs"]
mod crypto;
#[path = "../src/der.rs"]
mod der;
#[path = "../src/keys.rs"]
mod keys;
#[path = "../src/module_sig.rs"]
mod module_sig;
#[path = "../src/pkcs7.rs"]
mod pkcs7;

use std::fs;

fn read(path: &str) -> Vec<u8> {
    fs::read(path).unwrap_or_else(|e| panic!("read {}: {}", path, e))
}

fn hex(fp: &[u8]) -> String {
    fp.iter().map(|b| format!("{:02x}", b)).collect()
}

fn trusted_from(cert_der: &[u8]) -> keys::Trusted {
    keys::Trusted::parse(&format!("{}  selftest\n", hex(&keys::fingerprint(cert_der))))
}

fn main() {
    let mut args = std::env::args().skip(1);
    let db_der = args.next().expect("signer cert DER");
    let other_der = args.next().expect("untrusted cert DER");
    let msg_path = args.next().expect("message");
    let noattr_path = args.next().expect("noattr signature");
    let attrs_path = args.next().expect("signedAttrs signature");
    let other_path = args.next().expect("untrusted signature");
    let tool_appended = args.next().expect("file signed by tools/sign.sh append");
    let tool_cert = args.next().expect("cert used by tools/sign.sh");

    let cert = read(&db_der);
    let other_cert = read(&other_der);
    let msg = read(&msg_path);
    let hash = crypto::sha256(&msg);
    let trusted = trusted_from(&cert);

    assert_eq!(trusted.count(), 1, "trusted table should hold one key");
    assert!(
        trusted.contains(&keys::fingerprint(&cert)),
        "fingerprint of the DER must round-trip through the hex table"
    );

    // 1) sign-file 的默认做法：不带 signedAttrs，签名直接盖在内容摘要上。
    let noattr = read(&noattr_path);
    let out = pkcs7::verify(&noattr, &hash, &trusted)
        .unwrap_or_else(|e| panic!("noattr signature rejected: {}", e.msg()));
    assert!(!out.attributes, "noattr signature reported attributes");
    assert_eq!(
        out.fingerprint,
        keys::fingerprint(&cert),
        "outcome carries the wrong signer"
    );

    // 2) `openssl cms -sign` 默认带 signedAttrs，走另一条摘要路径。
    let attrs = read(&attrs_path);
    let out = pkcs7::verify(&attrs, &hash, &trusted)
        .unwrap_or_else(|e| panic!("signedAttrs signature rejected: {}", e.msg()));
    assert!(out.attributes, "signedAttrs not detected");

    // 3) 内容被改：两种格式都必须拒绝。
    let mut bad = hash;
    bad[7] ^= 0x80;
    assert_eq!(
        pkcs7::verify(&noattr, &bad, &trusted).unwrap_err(),
        pkcs7::Error::BadSignature
    );
    assert_eq!(
        pkcs7::verify(&attrs, &bad, &trusted).unwrap_err(),
        pkcs7::Error::BadSignature
    );

    // 4) 签名被改。
    let mut broken = noattr.clone();
    let mid = broken.len() / 2;
    broken[mid] ^= 0x40;
    assert!(
        pkcs7::verify(&broken, &hash, &trusted).is_err(),
        "tampered signature accepted"
    );

    // 5) 证书不在信任表里。
    assert_eq!(
        pkcs7::verify(&read(&other_path), &hash, &trusted).unwrap_err(),
        pkcs7::Error::UntrustedKey
    );
    assert_eq!(
        pkcs7::verify(&noattr, &hash, &keys::Trusted::parse("# empty\n")).unwrap_err(),
        pkcs7::Error::UntrustedKey
    );
    // 换了信任表之后，另一把钥匙就应该通过——确认上面不是“谁都拒”。
    let other_trusted = trusted_from(&other_cert);
    assert!(pkcs7::verify(&read(&other_path), &hash, &other_trusted).is_ok());

    // 6) 尾部追加布局：拆出来的内容和签名要能直接验过。
    let appended = build_appended(&msg, &noattr);
    let split = module_sig::split(&appended).expect("appended trailer not recognised");
    assert_eq!(split.content, &msg[..], "content trimmed wrongly");
    assert_eq!(split.signature, &noattr[..], "signature slice is wrong");
    let split_hash = crypto::sha256(split.content);
    assert!(
        pkcs7::verify(split.signature, &split_hash, &trusted).is_ok(),
        "appended signature rejected after split"
    );

    // 7) 尾巴不自洽（sig_len 超出范围）时不能瞎切。
    let mut lying = appended.clone();
    let at = lying.len() - module_sig::TRAILER;
    lying[at + 8..at + 12].copy_from_slice(&0xFFFF_FFFFu32.to_be_bytes());
    assert!(module_sig::split(&lying).is_none(), "bogus sig_len accepted");
    assert!(module_sig::split(&msg).is_none(), "plain data treated as signed");

    // 7b) tools/sign.sh append 写出来的文件：布局要和 module_sig::split 对得上，
    //     验过的内容要正好是原始数据。
    let tool = read(&tool_appended);
    let tool_trusted = trusted_from(&read(&tool_cert));
    let split = module_sig::split(&tool).expect("sign.sh append layout not recognised");
    assert_eq!(split.content, &msg[..], "sign.sh appended over wrong bytes");
    assert!(
        pkcs7::verify(
            split.signature,
            &crypto::sha256(split.content),
            &tool_trusted
        )
        .is_ok(),
        "sign.sh appended signature rejected"
    );
    assert_eq!(
        pkcs7::verify(split.signature, &crypto::sha256(split.content), &trusted).unwrap_err(),
        pkcs7::Error::UntrustedKey,
        "tool certificate must not be trusted by an unrelated table"
    );

    // 8) 不是 SignedData 的 DER 要明确拒绝。
    assert_eq!(
        pkcs7::verify(&cert, &hash, &trusted).unwrap_err(),
        pkcs7::Error::NotSignedData
    );

    // 内置信任表必须能被解析（默认是空表，编译期 include 进来的文件格式要对）。
    println!(
        "builtin trusted keys: {}",
        keys::Trusted::builtin().count()
    );
    println!(
        "pkcs7 selftest: ok (fingerprint {}, {} byte signature)",
        &hex(&keys::fingerprint(&cert))[..16],
        noattr.len()
    );
}

fn build_appended(msg: &[u8], sig: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(msg);
    out.extend_from_slice(sig);
    // struct module_signature：algo/hash/id_type 各一字节，signer_len/key_id_len
    // 各一字节，pad 三字节，最后是 4 字节大端 sig_len。
    out.push(0); // algo: PKEY_ALGO_UNDEF，PKCS#7 里自带算法
    out.push(0); // hash: 同上，以 PKCS#7 内部为准
    out.push(module_sig::PKEY_ID_PKCS7);
    out.push(0); // signer_len
    out.push(0); // key_id_len
    out.extend_from_slice(&[0u8; 3]);
    out.extend_from_slice(&(sig.len() as u32).to_be_bytes());
    out.extend_from_slice(module_sig::MAGIC);
    out
}
