// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 PlatypuxOS contributors
pub unsafe fn le16(p: *const u8) -> u16 {
    u16::from_le_bytes([*p, *p.add(1)])
}

pub unsafe fn le32(p: *const u8) -> u32 {
    u32::from_le_bytes([*p, *p.add(1), *p.add(2), *p.add(3)])
}

pub unsafe fn le64(p: *const u8) -> u64 {
    u64::from_le_bytes([
        *p,
        *p.add(1),
        *p.add(2),
        *p.add(3),
        *p.add(4),
        *p.add(5),
        *p.add(6),
        *p.add(7),
    ])
}

pub unsafe fn bytes_eq(a: *const u8, b: &[u8]) -> bool {
    for (i, v) in b.iter().enumerate() {
        if *a.add(i) != *v {
            return false;
        }
    }
    true
}

pub unsafe fn find_table(rsdp_pa: u64, sig: &[u8; 4]) -> u64 {
    if rsdp_pa == 0 {
        return 0;
    }
    let rsdp = rsdp_pa as *const u8;
    if !bytes_eq(rsdp, b"RSD PTR ") {
        return 0;
    }

    let rev = *rsdp.add(15);
    let mut sdt_pa = 0u64;
    let mut use_xsdt = false;
    if rev >= 2 {
        sdt_pa = le64(rsdp.add(24));
        use_xsdt = true;
    }
    if sdt_pa == 0 {
        sdt_pa = le32(rsdp.add(16)) as u64;
        use_xsdt = false;
    }
    if sdt_pa == 0 {
        return 0;
    }

    let sdt = sdt_pa as *const u8;
    let sdt_len = le32(sdt.add(4));
    if sdt_len < 36 {
        return 0;
    }

    let entry_size = if use_xsdt { 8 } else { 4 };
    let n = (sdt_len - 36) / entry_size;
    for i in 0..n {
        let off = 36 + (i * entry_size) as usize;
        let tbl_pa = if use_xsdt {
            le64(sdt.add(off))
        } else {
            le32(sdt.add(off)) as u64
        };
        if tbl_pa == 0 {
            continue;
        }
        if bytes_eq(tbl_pa as *const u8, sig) {
            return tbl_pa;
        }
    }
    0
}
