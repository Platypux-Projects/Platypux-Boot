/* SPDX-License-Identifier: Apache-2.0 */
/* Copyright 2026 PlatypuxOS contributors */
#if defined(__x86_64__)
#define PE_MACHINE 0x8664
#elif defined(__riscv)
#define PE_MACHINE 0x5064
#else
#error "unsupported architecture"
#endif

    .section .pe_header, "a", @progbits
    .globl pe_header_start
pe_header_start:
    .ascii "MZ"
    .space 0x3a, 0
    .long 0x40

    .ascii "PE\0\0"

    .short PE_MACHINE
    .short 3
    .long 0
    .long 0
    .long 0
    .short 0xF0
    .short 0x0022

    .short 0x20B
    .byte 0
    .byte 0
    .long pe_text_rawsize
    .long pe_initdata_rawsize
    .long 0
    .long pe_entry_rva
    .long pe_text_rva
    .quad 0
    .long 0x1000
    .long 0x1000
    .short 0
    .short 0
    .short 0
    .short 0
    .short 0
    .short 0
    .long 0
    .long pe_image_size
    .long 0x1000
    .long 0
    .short 10
    .short 0
    .quad 0
    .quad 0
    .quad 0
    .quad 0
    .long 0
    .long 16

    .quad 0
    .quad 0
    .quad 0
    .quad 0
    .quad 0
    .long pe_dummy_reloc_rva
    .long 12
    .quad 0
    .quad 0
    .quad 0
    .quad 0
    .quad 0
    .quad 0
    .quad 0
    .quad 0
    .quad 0
    .quad 0

    .ascii ".text\0\0\0"
    .long pe_text_rawsize
    .long pe_text_rva
    .long pe_text_rawsize
    .long pe_text_rva
    .long 0
    .long 0
    .short 0
    .short 0
    .long 0x60000020

    .ascii ".rodata\0"
    .long pe_rodata_rawsize
    .long pe_rodata_rva
    .long pe_rodata_rawsize
    .long pe_rodata_rva
    .long 0
    .long 0
    .short 0
    .short 0
    .long 0x40000040

    .ascii ".data\0\0\0"
    .long pe_data_vsize
    .long pe_data_rva
    .long pe_data_rawsize
    .long pe_data_rva
    .long 0
    .long 0
    .short 0
    .short 0
    .long 0xC0000040

    .fill 0x1000 - (. - pe_header_start), 1, 0

    .section .dummy_reloc, "a", @progbits
    .globl pe_dummy_reloc
pe_dummy_reloc:
    .long 0
    .long 12
    .short 0
    .short 0
