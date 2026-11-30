/* SPDX-License-Identifier: Apache-2.0 */
/* Copyright 2026 PlatypuxOS contributors */
ENTRY(kmain)

PHDRS
{
    text    PT_LOAD FLAGS(5);
    rodata  PT_LOAD FLAGS(4);
    data    PT_LOAD FLAGS(6);
    dynamic PT_DYNAMIC FLAGS(6);
}

SECTIONS
{
    . = 0xFFFFFFC000000000;

    .text : {
        *(.text .text.*)
    } :text

    . = ALIGN(0x1000);
    .rodata : {
        *(.rodata .rodata.*)
    } :rodata

    . = ALIGN(0x1000);
    .data : {
        . = ALIGN(8);
        KEEP(*(.pb_requests_start))
        KEEP(*(.pb_requests))
        KEEP(*(.pb_requests_end))
        *(.data .data.*)
        *(.got .got.plt)
    } :data

    .rela.dyn : { *(.rela.dyn) *(.rela.*) } :data
    .dynamic  : { *(.dynamic) } :data :dynamic
    .dynsym   : { *(.dynsym) } :data
    .dynstr   : { *(.dynstr) } :data
    .hash     : { *(.hash) } :data
    .gnu.hash : { *(.gnu.hash) } :data

    .bss : {
        *(.bss .bss.*)
        *(COMMON)
    } :data

    /DISCARD/ : {
        *(.note .note.*)
        *(.comment)
        *(.interp)
        *(.eh_frame .eh_frame.*)
        *(.plt .plt.*)
    }
}
