/* SPDX-License-Identifier: Apache-2.0 */
/* Copyright 2026 PlatypuxOS contributors */
.code16
.section .text
.globl _start
_start:
    cli
    xorw %ax, %ax
    movw %ax, %ds
    movw %ax, %es
    movw %ax, %ss
    movw $0x7c00, %sp
    sti
    cld

    movb $0x06, %ah
    xorw %cx, %cx
    movw $0x184f, %dx
    movb $0x00, %al
    movb $0x07, %bh
    int $0x10
    movw $0, pos

    movw $msg_red, %si
    movb $0x0c, %bl
    call puts

    movw $msg_rest, %si
    movb $0x07, %bl
    call puts

.Lwait:
    xorw %ax, %ax
    int $0x16
    cmpb $0x0d, %al
    jne .Lwait

    cli
    .byte 0xea, 0x00, 0x00, 0xff, 0xff

puts:
    movb (%si), %al
    incw %si
    testb %al, %al
    jz .Lputs_done
    cmpb $0x0d, %al
    je .Lputs_cr
    cmpb $0x0a, %al
    je .Lputs_lf
    call emit
    jmp puts
.Lputs_cr:
    movb $0, pos
    movb $0x0d, %al
    call serial_putc
    jmp puts
.Lputs_lf:
    incb pos+1
    movb $0x0a, %al
    call serial_putc
    jmp puts
.Lputs_done:
    ret

emit:
    pushw %ax
    pushw %bx
    pushw %cx
    pushw %dx

    call serial_putc

    movb $0, %bh
    movw pos, %dx
    movb $0x02, %ah
    int $0x10
    movb $0x09, %ah
    movw $0x0001, %cx
    int $0x10

    incb pos
    cmpb $80, pos
    jb .Lemit_done
    movb $0, pos
    incb pos+1
.Lemit_done:
    popw %dx
    popw %cx
    popw %bx
    popw %ax
    ret

serial_putc:
    pushw %ax
    pushw %dx
    movw $0x3f8, %dx
    outb %al, %dx
    popw %dx
    popw %ax
    ret

msg_red:
    .asciz "PlatypuxOS does not support BIOS boot.\r\n"
msg_rest:
    .asciz "Please boot from UEFI instead.\r\nPress Enter to reboot.\r\n"

pos:
    .word 0

    .org 510
    .word 0xaa55
    .org 2048
