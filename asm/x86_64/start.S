/* SPDX-License-Identifier: Apache-2.0 */
/* Copyright 2026 PlatypuxOS contributors */
    .section .text.start, "ax", @progbits
    .globl _start
    .type _start, @function
_start:
    cld
    pushq %rbx
    pushq %rbp
    pushq %r12
    pushq %r13
    pushq %r14
    pushq %r15
    movq  %rsp, %rbp

    movq %rcx, %r12
    movq %rdx, %r13

    leaq _start(%rip), %r15
    subq $0x1000, %r15

    leaq _bss_start(%rip), %rdi
    leaq _bss_end(%rip), %rcx
    subq %rdi, %rcx
    xorl %eax, %eax
    rep stosb

    leaq _rela_start(%rip), %r14
    leaq _rela_end(%rip), %rbx
.Lreloc_loop:
    cmpq %rbx, %r14
    jae  .Lreloc_done
    movq 8(%r14), %rdx
    movl %edx, %ecx
    cmpl $8, %ecx
    je   .Lreloc_apply
    cmpl $1, %ecx
    jne  .Lreloc_next
.Lreloc_apply:
    movq 0(%r14), %rdx
    addq %r15, %rdx
    movq 16(%r14), %rax
    addq %r15, %rax
    movq %rax, (%rdx)
.Lreloc_next:
    addq $24, %r14
    jmp  .Lreloc_loop
.Lreloc_done:

    movq %r12, %rdi
    movq %r13, %rsi
    andq $-16, %rsp
    call efi_main

    movq %rbp, %rsp
    popq %r15
    popq %r14
    popq %r13
    popq %r12
    popq %rbp
    popq %rbx
    ret
    .size _start, . - _start
