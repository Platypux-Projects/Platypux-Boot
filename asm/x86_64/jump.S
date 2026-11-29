/* SPDX-License-Identifier: Apache-2.0 */
/* Copyright 2026 PlatypuxOS contributors */
    .section .text, "ax", @progbits

    .globl arch_x86_64_jump
    .type arch_x86_64_jump, @function
arch_x86_64_jump:
    cli
    movq %rsi, %cr3
    leaq gdt64_desc(%rip), %rax
    lgdt (%rax)

    pushq $0x08
    leaq 1f(%rip), %rax
    pushq %rax
    lretq
1:
    movw $0x10, %ax
    movw %ax, %ds
    movw %ax, %es
    movw %ax, %ss
    xorw %ax, %ax
    movw %ax, %fs
    movw %ax, %gs

    movq %rdx, %rsp
    xorq %rbp, %rbp
    jmp  *%rdi
    .size arch_x86_64_jump, . - arch_x86_64_jump

    .globl arch_enter_32bit
    .type arch_enter_32bit, @function
arch_enter_32bit:
    cli
    cld
    leaq gdt32_desc(%rip), %rax
    lgdt (%rax)
    leaq zero_idt(%rip), %rsi

    pushq $0x08
    leaq 1f(%rip), %rax
    pushq %rax
    lretq

    .code32
1:
    movw $0x10, %ax
    movw %ax, %ds
    movw %ax, %es
    movw %ax, %fs
    movw %ax, %gs
    movw %ax, %ss

    movl %cr0, %eax
    andl $0x7FFFFFFF, %eax
    movl %eax, %cr0

    movl %cr4, %eax
    andl $0xFFFFFFDF, %eax
    movl %eax, %cr4

    movl $0xC0000080, %ecx
    rdmsr
    andl $0xFFFFFEFF, %eax
    wrmsr

    lidtl (%esi)

    movl 4(%edi), %eax
    movl 8(%edi), %ebx
    movl 12(%edi), %ecx
    movl 16(%edi), %edx
    movl 20(%edi), %esi
    movl 28(%edi), %esp
    pushl 0(%edi)
    movl 24(%edi), %edi
    xorl %ebp, %ebp
    ret
    .size arch_enter_32bit, . - arch_enter_32bit

    .section .data, "aw", @progbits
    .align 16
gdt64:
    .quad 0
    .quad 0x00AF9A000000FFFF
    .quad 0x00CF92000000FFFF
gdt64_end:
gdt64_desc:
    .word gdt64_end - gdt64 - 1
    .quad gdt64

    .align 16
gdt32:
    .quad 0
    .quad 0x00CF9A000000FFFF
    .quad 0x00CF92000000FFFF
gdt32_end:
gdt32_desc:
    .word gdt32_end - gdt32 - 1
    .quad gdt32

zero_idt:
    .short 0
    .quad 0
