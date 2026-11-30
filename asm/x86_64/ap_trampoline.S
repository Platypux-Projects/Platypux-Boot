/* SPDX-License-Identifier: Apache-2.0 */
/* Copyright 2026 PlatypuxOS contributors */
    .section .text, "ax", @progbits
    .p2align 4
    .globl ap_trampoline_start
    .globl ap_trampoline_end
ap_trampoline_start:
    .code16
    cli
    cld
    xorw %ax, %ax
    movw %ax, %ds
    movw %ax, %es
    movw %ax, %ss
    movw $0x7000, %sp
    lgdtl 0x8000 + (ap_gdt_desc - ap_trampoline_start)

    movl %cr0, %eax
    orl $1, %eax
    movl %eax, %cr0
    ljmpl $0x08, $0x8000 + (ap_pm32 - ap_trampoline_start)

    .code32
ap_pm32:
    movw $0x18, %ax
    movw %ax, %ds
    movw %ax, %es
    movw %ax, %ss

    movl 0x9000, %eax
    movl %eax, %cr4
    movl 0x9008, %eax
    movl %eax, %cr3

    movl $0xC0000080, %ecx
    rdmsr
    orl $0x900, %eax
    wrmsr

    /* INIT 之后 CR0 是 0x60000010，CD/NW 都是置位的。直接在当前值上 or 一位 PG，
       AP 就会带着关缓存的 CR0 进内核。这里改用 BSP 的 CR0（0x9038）。 */
    movl 0x9038, %eax
    orl $0x80000001, %eax
    movl %eax, %cr0
    ljmpl $0x10, $0x8000 + (ap_long - ap_trampoline_start)

    .code64
ap_long:
    movw $0x18, %ax
    movw %ax, %ds
    movw %ax, %es
    movw %ax, %ss
    movq 0x9010, %rsp
    movq 0x9018, %rdi
    movq 0x9020, %rsi
    xorq %rbp, %rbp
    lock incq 0x9028
    /* SysV 的函数入口是 rsp % 16 == 8：call 压了一个返回地址。这里用 jmp
       进去，编译器却仍按 call 语义对齐栈，所以手工压一个返回地址，凑出
       rsp % 16 == 8。entry 返回就落到下面的停机循环，不会跑飞。 */
    pushq $0x8000 + (ap_park - ap_trampoline_start)
    movq 0x9030, %rax
    jmp *%rax

ap_park:
    cli
    hlt
    jmp ap_park

    .p2align 3
ap_gdt:
    .quad 0
    .quad 0x00cf9a000000ffff
    .quad 0x00af9a000000ffff
    .quad 0x00cf92000000ffff
ap_gdt_end:
ap_gdt_desc:
    .word ap_gdt_end - ap_gdt - 1
    .long 0x8000 + (ap_gdt - ap_trampoline_start)
ap_trampoline_end:
