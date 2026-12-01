// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 PlatypuxOS contributors
// SHA-256 与 RSA-2048 PKCS#1 v1.5 验签。只做公钥运算，私钥不进镜像。
//
// 这套实现刻意不依赖任何 crate：它跑在 `ExitBootServices` 之前的固件环境里，
// 既没有分配器也没有 std。上层用它验证 Linux 格式的 PKCS#7 签名
// （SHA-256 + RSA-2048 PKCS#1 v1.5，指数 65537），见 pkcs7.rs。

const SHA256_K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

/// 流式 SHA-256。大文件按块喂进来，避免为了算哈希再拷一份。
pub struct Hasher {
    h: [u32; 8],
    buf: [u8; 64],
    used: usize,
    total: u64,
}

impl Default for Hasher {
    fn default() -> Self {
        Self::new()
    }
}

impl Hasher {
    pub const fn new() -> Self {
        Self {
            h: [
                0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
                0x5be0cd19,
            ],
            buf: [0; 64],
            used: 0,
            total: 0,
        }
    }

    fn compress(&mut self, block: &[u8; 64]) {
        let mut w = [0u32; 64];
        for (i, item) in w.iter_mut().enumerate().take(16) {
            let j = i * 4;
            *item = u32::from_be_bytes([block[j], block[j + 1], block[j + 2], block[j + 3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }

        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = self.h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ (!e & g);
            let t1 = h
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(SHA256_K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }

        for (dst, add) in self.h.iter_mut().zip([a, b, c, d, e, f, g, h]) {
            *dst = dst.wrapping_add(add);
        }
    }

    pub fn update(&mut self, mut data: &[u8]) {
        self.total = self.total.wrapping_add(data.len() as u64);
        if self.used != 0 {
            let take = (64 - self.used).min(data.len());
            self.buf[self.used..self.used + take].copy_from_slice(&data[..take]);
            self.used += take;
            data = &data[take..];
            if self.used == 64 {
                let block = self.buf;
                self.compress(&block);
                self.used = 0;
            } else {
                // 还欠着半块，直接返回；下面那句 `self.used = data.len()`
                // 会把已经缓存好的字节长度抹掉。
                return;
            }
        }
        while data.len() >= 64 {
            let mut block = [0u8; 64];
            block.copy_from_slice(&data[..64]);
            self.compress(&block);
            data = &data[64..];
        }
        self.buf[..data.len()].copy_from_slice(data);
        self.used = data.len();
    }

    pub fn finish(mut self) -> [u8; 32] {
        let bits = self.total.wrapping_mul(8);
        self.buf[self.used] = 0x80;
        self.used += 1;
        if self.used > 56 {
            self.buf[self.used..].fill(0);
            let block = self.buf;
            self.compress(&block);
            self.used = 0;
        }
        self.buf[self.used..56].fill(0);
        self.buf[56..64].copy_from_slice(&bits.to_be_bytes());
        let block = self.buf;
        self.compress(&block);

        let mut out = [0u8; 32];
        for (i, v) in self.h.iter().enumerate() {
            out[i * 4..i * 4 + 4].copy_from_slice(&v.to_be_bytes());
        }
        out
    }
}

pub fn sha256(data: &[u8]) -> [u8; 32] {
    let mut ctx = Hasher::new();
    ctx.update(data);
    ctx.finish()
}

pub const RSA_BYTES: usize = 256;
const LIMBS: usize = RSA_BYTES / 8;

#[derive(Clone, Copy)]
pub struct RsaKey {
    pub n: [u8; RSA_BYTES],
    pub e: u32,
}

fn load_limbs(bytes: &[u8; RSA_BYTES]) -> [u64; LIMBS] {
    let mut out = [0u64; LIMBS];
    for (i, limb) in out.iter_mut().enumerate() {
        let mut v = 0u64;
        for j in 0..8 {
            // limb 0 是最低 64 位，取数组末尾那 8 个字节，按大端拼。
            v = (v << 8) | bytes[RSA_BYTES - (i + 1) * 8 + j] as u64;
        }
        *limb = v;
    }
    out
}

fn sub_assign(a: &mut [u64; LIMBS], b: &[u64; LIMBS]) {
    let mut borrow = 0u64;
    for i in 0..LIMBS {
        let (x, b1) = a[i].overflowing_sub(b[i]);
        let (y, b2) = x.overflowing_sub(borrow);
        a[i] = y;
        borrow = (b1 as u64) | (b2 as u64);
    }
}

fn geq(a: &[u64; LIMBS], b: &[u64; LIMBS]) -> bool {
    for i in (0..LIMBS).rev() {
        if a[i] != b[i] {
            return a[i] > b[i];
        }
    }
    true
}

/// CIOS Montgomery 乘法：返回 a*b*R^-1 mod n，R = 2^2048。
/// 这里的下标就是算法本身（t 的高低位错位），换成迭代器只会更难读。
#[allow(clippy::needless_range_loop)]
fn mont_mul(a: &[u64; LIMBS], b: &[u64; LIMBS], n: &[u64; LIMBS], n0inv: u64) -> [u64; LIMBS] {
    let mut t = [0u64; LIMBS + 2];
    for i in 0..LIMBS {
        let mut carry = 0u64;
        let ai = a[i] as u128;
        for j in 0..LIMBS {
            let x = ai * b[j] as u128 + t[j] as u128 + carry as u128;
            t[j] = x as u64;
            carry = (x >> 64) as u64;
        }
        let x = t[LIMBS] as u128 + carry as u128;
        t[LIMBS] = x as u64;
        t[LIMBS + 1] = (x >> 64) as u64;

        let m = t[0].wrapping_mul(n0inv);
        let mut carry = 0u64;
        let mm = m as u128;
        for j in 0..LIMBS {
            let x = mm * n[j] as u128 + t[j] as u128 + carry as u128;
            t[j] = x as u64;
            carry = (x >> 64) as u64;
        }
        let x = t[LIMBS] as u128 + carry as u128;
        t[LIMBS] = x as u64;
        t[LIMBS + 1] = t[LIMBS + 1].wrapping_add((x >> 64) as u64);

        for j in 0..LIMBS + 1 {
            t[j] = t[j + 1];
        }
        t[LIMBS + 1] = 0;
    }

    let mut r = [0u64; LIMBS];
    r.copy_from_slice(&t[..LIMBS]);
    if t[LIMBS] != 0 {
        // 多出来的那一 limb 说明结果 >= 2^2048 > n，减一次即可。
        sub_assign(&mut r, n);
    } else if geq(&r, n) {
        sub_assign(&mut r, n);
    }
    r
}

fn mod_double(a: &mut [u64; LIMBS], n: &[u64; LIMBS]) {
    let mut carry = 0u64;
    for v in a.iter_mut() {
        let hi = *v >> 63;
        *v = (*v << 1) | carry;
        carry = hi;
    }
    if carry != 0 || geq(a, n) {
        sub_assign(a, n);
    }
}

/// 把 1 转成 Montgomery 形式：R mod n。
fn one_mont(n: &[u64; LIMBS]) -> [u64; LIMBS] {
    let mut r = [0u64; LIMBS];
    r[0] = 1;
    // r 从 1 出发，翻 2048 次变成 2^2048 mod n。
    for _ in 0..LIMBS * 64 {
        mod_double(&mut r, n);
    }
    r
}

fn to_limbs_be(v: &[u64; LIMBS]) -> [u8; RSA_BYTES] {
    let mut out = [0u8; RSA_BYTES];
    for i in 0..LIMBS {
        out[RSA_BYTES - 8 - i * 8..RSA_BYTES - i * 8].copy_from_slice(&v[i].to_be_bytes());
    }
    out
}

/// PKCS#1 v1.5 的 EM 结构：00 01 FF..FF 00 || DigestInfo(SHA-256) || hash。
fn emsa_pkcs1_sha256(hash: &[u8; 32]) -> [u8; RSA_BYTES] {
    // SHA-256 的 DigestInfo 前缀，RFC 8017 附录 A.2.4。
    const PREFIX: [u8; 19] = [
        0x30, 0x31, 0x30, 0x0d, 0x06, 0x09, 0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02, 0x01,
        0x05, 0x00, 0x04, 0x20,
    ];
    let mut em = [0u8; RSA_BYTES];
    em[0] = 0x00;
    em[1] = 0x01;
    // 2 字节头 + 202 字节 FF + 1 字节 0 + 19 字节 DigestInfo + 32 字节 hash。
    let ps_end = RSA_BYTES - PREFIX.len() - hash.len() - 1;
    em[2..ps_end].fill(0xff);
    em[ps_end] = 0x00;
    em[ps_end + 1..ps_end + 1 + PREFIX.len()].copy_from_slice(&PREFIX);
    em[ps_end + 1 + PREFIX.len()..].copy_from_slice(hash);
    em
}

/// 用公钥验证 `sig` 是否是 `hash` 的 PKCS#1 v1.5 SHA-256 签名。
/// 只支持 2048 位模数；不足位数或顶部不是奇数一律拒绝。
pub fn rsa_verify(key: &RsaKey, sig: &[u8], hash: &[u8; 32]) -> bool {
    let Some(got) = modexp_be(key, sig) else {
        return false;
    };
    let want = emsa_pkcs1_sha256(hash);

    // 整段比较，别在第一个不等处提前返回。
    let mut diff = 0u8;
    for i in 0..RSA_BYTES {
        diff |= got[i] ^ want[i];
    }
    diff == 0
}

/// sig^e mod n，按大端输出。签名值必须小于模数。
fn modexp_be(key: &RsaKey, sig: &[u8]) -> Option<[u8; RSA_BYTES]> {
    if sig.len() != RSA_BYTES {
        return None;
    }
    let n = load_limbs(&key.n);
    if n[0] & 1 == 0 || n[LIMBS - 1] & 0x8000_0000_0000_0000 == 0 {
        return None;
    }

    let mut s = [0u8; RSA_BYTES];
    s.copy_from_slice(sig);
    let s_limbs = load_limbs(&s);
    if geq(&s_limbs, &n) {
        return None;
    }

    // n0inv = -n^-1 mod 2^64，牛顿迭代 6 轮收敛到 64 位。
    let mut inv = 1u64;
    for _ in 0..6 {
        inv = inv.wrapping_mul(2u64.wrapping_sub(n[0].wrapping_mul(inv)));
    }
    let n0inv = inv.wrapping_neg();

    let one = one_mont(&n);
    // RR = R^2 mod n：从 R 再翻 2048 次。
    let mut rr = one;
    for _ in 0..LIMBS * 64 {
        mod_double(&mut rr, &n);
    }

    let base = mont_mul(&s_limbs, &rr, &n, n0inv);
    let mut acc = one;
    let mut started = false;
    for bit in (0..32).rev() {
        if !started {
            if key.e & (1 << bit) == 0 {
                continue;
            }
            started = true;
            acc = base;
            continue;
        }
        acc = mont_mul(&acc, &acc, &n, n0inv);
        if key.e & (1 << bit) != 0 {
            acc = mont_mul(&acc, &base, &n, n0inv);
        }
    }
    if !started {
        return None;
    }

    let mut unit = [0u64; LIMBS];
    unit[0] = 1;
    let plain = mont_mul(&acc, &unit, &n, n0inv);
    Some(to_limbs_be(&plain))
}
