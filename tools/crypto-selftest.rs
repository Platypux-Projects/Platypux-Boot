// SPDX-License-Identifier: Apache-2.0
// 宿主机验签自测：用 OpenSSL 生成的密钥、消息、签名跑一遍 crypto.rs。
// 编译方式见 tools/crypto-selftest.sh，不进 EFI 产物。

#[path = "../src/crypto.rs"]
mod crypto;

use std::fs;

fn read_modulus(path: &str) -> [u8; 256] {
    let text = fs::read_to_string(path).expect("read modulus");
    let hex = text
        .trim()
        .split_once('=')
        .map(|(_, v)| v)
        .unwrap_or(text.trim())
        .trim();
    let hex = hex.trim();
    assert_eq!(hex.len(), 512, "modulus must be 2048 bits, got {}", hex.len());
    let mut out = [0u8; 256];
    for i in 0..256 {
        out[i] = u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).expect("hex");
    }
    out
}

fn main() {
    let mut args = std::env::args().skip(1);
    let modulus = args.next().expect("modulus file");
    let msg_path = args.next().expect("message file");
    let sig_path = args.next().expect("signature file");

    let n = read_modulus(&modulus);
    let msg = fs::read(&msg_path).expect("read message");
    let sig = fs::read(&sig_path).expect("read signature");
    assert_eq!(sig.len(), 256, "signature must be 256 bytes");

    let key = crypto::RsaKey { n, e: 65537 };
    let hash = crypto::sha256(&msg);

    assert!(crypto::rsa_verify(&key, &sig, &hash), "valid signature rejected");

    let mut bad_hash = hash;
    bad_hash[0] ^= 1;
    assert!(!crypto::rsa_verify(&key, &sig, &bad_hash), "tampered hash accepted");

    let mut bad_sig = sig.clone();
    bad_sig[100] ^= 0x40;
    assert!(!crypto::rsa_verify(&key, &bad_sig, &hash), "tampered signature accepted");

    let mut bad_key = key;
    bad_key.n[200] ^= 0x01;
    assert!(!crypto::rsa_verify(&bad_key, &sig, &hash), "wrong key accepted");

    // 流式接口必须和一次性接口逐位一致，否则大文件按块哈希会算错。
    for len in [0usize, 1, 3, 55, 56, 63, 64, 65, 127, 128, 1000] {
        let data: Vec<u8> = (0..len).map(|i| (i * 7 + 3) as u8).collect();
        let want = crypto::sha256(&data);
        for chunk in [1usize, 13, 64, 200] {
            let mut h = crypto::Hasher::new();
            for part in data.chunks(chunk.max(1)) {
                h.update(part);
            }
            assert_eq!(h.finish(), want, "streaming mismatch at len {} chunk {}", len, chunk);
        }
    }

    // SHA-256 自身的已知向量。
    assert_eq!(
        crypto::sha256(b"abc"),
        [
            0xba, 0x78, 0x16, 0xbf, 0x8f, 0x01, 0xcf, 0xea, 0x41, 0x41, 0x40, 0xde, 0x5d, 0xae,
            0x22, 0x23, 0xb0, 0x03, 0x61, 0xa3, 0x96, 0x17, 0x7a, 0x9c, 0xb4, 0x10, 0xff, 0x61,
            0xf2, 0x00, 0x15, 0xad
        ]
    );
    assert_eq!(
        crypto::sha256(b""),
        [
            0xe3, 0xb0, 0xc4, 0x42, 0x98, 0xfc, 0x1c, 0x14, 0x9a, 0xfb, 0xf4, 0xc8, 0x99, 0x6f,
            0xb9, 0x24, 0x27, 0xae, 0x41, 0xe4, 0x64, 0x9b, 0x93, 0x4c, 0xa4, 0x95, 0x99, 0x1b,
            0x78, 0x52, 0xb8, 0x55
        ]
    );

    println!("crypto selftest: OK");
}
