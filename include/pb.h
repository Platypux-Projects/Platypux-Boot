/* SPDX-License-Identifier: Apache-2.0 */
/* Copyright 2026 PlatypuxOS contributors */
#ifndef PLATYPUX_PB_H
#define PLATYPUX_PB_H

#include <stdint.h>

#if defined(__x86_64__)
#define PB_HHDM_BASE 0xFFFF800000000000ULL
#elif defined(__riscv)
#define PB_HHDM_BASE 0xFFFFFFE000000000ULL
#else
#define PB_HHDM_BASE 0ULL
#endif

#define PB_BOOT_ABI_VERSION 4

#define PB_REQUESTS_START_MAGIC 0x9d6f4a2c17b85e30ULL
#define PB_REQUESTS_END_MAGIC   0x35c8f01a96d24be7ULL
#define PB_REQUEST_MAGIC        0xc4e9a1357b20df68ULL

#define PB_REQUEST_ENTRY_POINT 2
#define PB_REQUEST_MEMMAP      3
#define PB_REQUEST_HHDM        4
#define PB_REQUEST_FRAMEBUFFER 5
#define PB_REQUEST_RSDP        6
#define PB_REQUEST_SMBIOS      7
#define PB_REQUEST_MODULES     8
#define PB_REQUEST_INITRD      9
#define PB_REQUEST_CMDLINE     10
#define PB_REQUEST_DTB         11
#define PB_REQUEST_BOOT_HARTID 12
#define PB_REQUEST_KERNEL      13
#define PB_REQUEST_EFI         14
#define PB_REQUEST_KASLR_INFO  15
#define PB_REQUEST_AP_START    16

#define PB_FLAG_MEMMAP      (1ULL << 0)
#define PB_FLAG_FRAMEBUFFER (1ULL << 1)
#define PB_FLAG_RSDP        (1ULL << 2)
#define PB_FLAG_SMBIOS      (1ULL << 3)
#define PB_FLAG_INITRD      (1ULL << 4)
#define PB_FLAG_MODULES     (1ULL << 5)
#define PB_FLAG_DTB         (1ULL << 6)
#define PB_FLAG_EFI         (1ULL << 7)

struct pb_request {
    uint64_t magic;
    uint32_t type;
    uint32_t size;
    uint64_t revision;
    void *response;
};

struct pb_entry_point_request {
    struct pb_request request;
    void (*entry)(void);
};

struct pb_entry_point_response {
    uint64_t revision;
    uint64_t entry;
};

enum pb_memory_type {
    PB_MEM_USABLE = 1,
    PB_MEM_RESERVED = 2,
    PB_MEM_ACPI_RECLAIMABLE = 3,
    PB_MEM_ACPI_NVS = 4,
    PB_MEM_BAD = 5,
    PB_MEM_BOOTLOADER = 6,
    PB_MEM_KERNEL_AND_MODULES = 7,
    PB_MEM_FRAMEBUFFER = 8,
};

struct pb_memmap_entry {
    uint64_t base;
    uint64_t length;
    uint32_t type;
    uint32_t reserved;
};

struct pb_framebuffer {
    uint64_t address;
    uint32_t width;
    uint32_t height;
    uint32_t pitch;
    uint16_t bpp;
    uint8_t  memory_model;
    uint8_t  red_mask_size;
    uint8_t  red_mask_shift;
    uint8_t  green_mask_size;
    uint8_t  green_mask_shift;
    uint8_t  blue_mask_size;
    uint8_t  blue_mask_shift;
    uint8_t  reserved;
};

struct pb_module {
    uint64_t address;
    uint64_t size;
    const char *path;
    const char *cmdline;
};

struct pb_memmap_response {
    uint64_t count;
    uint64_t entry_size;
    struct pb_memmap_entry *entries;
};

struct pb_hhdm_response {
    uint64_t offset;
};

struct pb_framebuffer_response {
    struct pb_framebuffer fb;
};

struct pb_rsdp_response {
    uint64_t rsdp;
};

struct pb_smbios_response {
    uint64_t smbios;
};

struct pb_modules_response {
    uint64_t count;
    struct pb_module *modules;
};

struct pb_initrd_response {
    uint64_t phys;
    uint64_t size;
};

struct pb_cmdline_response {
    const char *cmdline;
};

struct pb_dtb_response {
    uint64_t count;
    const uint64_t *dtbs;
};

struct pb_boot_hartid_response {
    uint64_t hartid;
};

struct pb_kernel_response {
    uint64_t kernel_phys;
    uint64_t kernel_entry;
};

struct pb_efi_response {
    uint64_t system_table;
};

struct pb_kaslr_info_response {
    uint64_t offset;
    uint64_t kernel_base;
    uint64_t link_base;
    uint64_t kernel_phys;
    uint64_t size;
    uint64_t range_start;
    uint64_t range_end;
    uint64_t enabled;
};

struct pb_ap_start_request {
    struct pb_request request;
    uint64_t entry;
    uint64_t arg;
    uint64_t stack_size;
    uint64_t flags;
};

struct pb_ap_start_response {
    uint64_t cpus;
    uint64_t started;
    uint64_t failed;
    uint64_t bsp_cpu_index;
};

#endif
