/* SPDX-License-Identifier: Apache-2.0 */
/* Copyright 2026 PlatypuxOS contributors */
ENTRY(_start)
SECTIONS
{
    . = 0x7c00;
    .text : { *(.text) }
    /DISCARD/ : { *(.comment) *(.note.*) *(.eh_frame) }
}
