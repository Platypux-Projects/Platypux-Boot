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

    /* INIT 之后 CR0 是 0x60000010，CD/NW 都置位。直接在当前值上 or 一位 PG，
       AP 就会带着关缓存的状态进内核；照搬 BSP 的 CR0 又会把 WP 一起带过来，
       而 WP=1 时切 64 位代码段在 KVM 下会三重故障（跳板页本身是只读映射）。
       所以这里按固定组合重建：清 CD/NW，置 ET/MP/NE/PE/PG，WP 留到 long mode
       之后再打开。 */
    movl %cr0, %eax
    andl $0x9FFFFFFF, %eax
    orl $0x80000033, %eax
    movl %eax, %cr0
    ljmpl $0x10, $0x8000 + (ap_long - ap_trampoline_start)

    .code64
ap_long:
    movw $0x18, %ax
    movw %ax, %ds
    movw %ax, %es
    movw %ax, %ss
    /* 已经进了 long mode，再补上写保护，和 BSP 的 CR0 保持一致。 */
    movq %cr0, %rax
    orq $0x10000, %rax
    movq %rax, %cr0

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
