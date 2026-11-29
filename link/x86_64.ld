/* SPDX-License-Identifier: Apache-2.0 */
/* Copyright 2026 PlatypuxOS contributors */
ENTRY(_start)

SECTIONS
{
    . = 0;
    pe_image_base = ABSOLUTE(.);

    .pe_header : {
        KEEP(*(.pe_header))
    }

    . = ALIGN(0x1000);
    .text : {
        pe_text_rva = ABSOLUTE(.);
        *(.text.start)
        *(.text .text.*)
    }
    pe_entry_rva = ABSOLUTE(_start);
    . = ALIGN(0x1000);
    pe_text_rawsize = ABSOLUTE(. - pe_text_rva);

    .rodata : {
        pe_rodata_rva = ABSOLUTE(.);
        pe_dummy_reloc_rva = ABSOLUTE(.);
        KEEP(*(.dummy_reloc))
        *(.rodata .rodata.*)
        *(.srodata .srodata.*)
    }
    . = ALIGN(0x1000);
    pe_rodata_rawsize = ABSOLUTE(. - pe_rodata_rva);

    .data : {
        pe_data_rva = ABSOLUTE(.);
        *(.data.rel.ro .data.rel.ro.*)
        *(.data.rel*)
        *(.data .data.*)
        *(.sdata .sdata.*)
        *(.got .got.*)
    }

    .rela.dyn : {
        _rela_start = ABSOLUTE(.);
        *(.rela.dyn)
        *(.rela.plt)
        _rela_end = ABSOLUTE(.);
    }

    .pad : {
        BYTE(0)
        . = ALIGN(0x1000);
    }
    pe_data_rawsize = ABSOLUTE(. - pe_data_rva);

    .bss : {
        _bss_start = ABSOLUTE(.);
        *(.bss .bss.*)
        *(.sbss .sbss.*)
        *(COMMON)
        _bss_end = ABSOLUTE(.);
    }

    . = ALIGN(0x1000);
    pe_image_size = ABSOLUTE(.);
    pe_data_vsize = ABSOLUTE(pe_image_size - pe_data_rva);
    pe_initdata_rawsize = ABSOLUTE(pe_rodata_rawsize + pe_data_rawsize);

    /DISCARD/ : {
        *(.eh_frame .eh_frame.*)
        *(.note .note.*)
        *(.interp)
        *(.comment)
        *(.dynamic)
        *(.dynsym .dynstr .hash .gnu.hash .gnu.version*)
        *(.relr.dyn)
        *(.plt .plt.*)
        *(.llvm_addrsig)
        *(.llvm.call-graph-profile)
        *(.riscv.attributes)
    }
}

ASSERT(SIZEOF(.text) > 0, "空 .text")
ASSERT(pe_rodata_rawsize > 0, "空 .rodata")
ASSERT(pe_data_rawsize % 0x1000 == 0, ".data 未按页对齐")
ASSERT(_start == 0x1000, "_start 必须位于 0x1000")
