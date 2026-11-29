/* SPDX-License-Identifier: Apache-2.0 */
/* Copyright 2026 PlatypuxOS contributors */
    .section .text.start, "ax", @progbits
    .globl _start
    .type _start, @function
_start:
    addi sp, sp, -64
    sd   ra, 0(sp)
    sd   s0, 8(sp)
    sd   s1, 16(sp)
    sd   s2, 24(sp)
    sd   s3, 32(sp)
    sd   s4, 40(sp)
    sd   s5, 48(sp)
    sd   s6, 56(sp)

    mv   s0, a0
    mv   s1, a1

    lla  s2, _start
    li   t0, 0x1000
    sub  s2, s2, t0

    lla  t0, _bss_start
    lla  t1, _bss_end
.Lbss_loop:
    bgeu t0, t1, .Lbss_done
    sb   zero, 0(t0)
    addi t0, t0, 1
    j    .Lbss_loop
.Lbss_done:

    lla  t3, _rela_start
    lla  t4, _rela_end
.Lreloc_loop:
    bgeu t3, t4, .Lreloc_done
    ld   t0, 8(t3)
    slli t1, t0, 32
    srli t1, t1, 32
    li   t5, 3
    beq  t1, t5, .Lreloc_apply
    li   t5, 2
    bne  t1, t5, .Lreloc_next
.Lreloc_apply:
    ld   t0, 0(t3)
    add  t0, t0, s2
    ld   t1, 16(t3)
    add  t1, t1, s2
    sd   t1, 0(t0)
.Lreloc_next:
    addi t3, t3, 24
    j    .Lreloc_loop
.Lreloc_done:

    mv   a0, s0
    mv   a1, s1
    call efi_main

    ld   s6, 56(sp)
    ld   s5, 48(sp)
    ld   s4, 40(sp)
    ld   s3, 32(sp)
    ld   s2, 24(sp)
    ld   s1, 16(sp)
    ld   s0, 8(sp)
    ld   ra, 0(sp)
    addi sp, sp, 64
    ret
    .size _start, . - _start

    .section .text, "ax", @progbits
    .balign 4
    .globl riscv_zkr_probe_trap
    .type riscv_zkr_probe_trap, @function
riscv_zkr_probe_trap:
    csrr t0, sepc
    addi t0, t0, 4
    csrw sepc, t0
    lla  t1, zkr_trap_flag
    li   t2, 1
    sd   t2, 0(t1)
    sret
    .size riscv_zkr_probe_trap, . - riscv_zkr_probe_trap
