/* SPDX-License-Identifier: Apache-2.0 */
/* Copyright 2026 PlatypuxOS contributors */
    .section .text, "ax", @progbits
    .p2align 2
    .globl ap_trampoline_start
    .globl ap_trampoline_end
ap_trampoline_start:
    mv    s0, a1
    ld    t0, 0(s0)
    ld    sp, 8(s0)
    ld    t1, 24(s0)
    ld    a1, 16(s0)
    ld    a2, 32(s0)
    ld    t2, 40(s0)
    csrw  satp, t0
    sfence.vma zero, zero
    li    t3, 1
    amoadd.d zero, t3, (t2)
    jr    t1
ap_trampoline_end:
